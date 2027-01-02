use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use rustos_task_core::{Scheduler, TaskId, TaskState};

use crate::vm::KernelStack;

/// A suspended x86_64 kernel execution context.
///
/// The stack pointer addresses the saved callee-saved register and RFLAGS frame
/// consumed by rustos_context_switch. Contexts are single-CPU; the same primitive
/// is used for cooperative yields and timer-interrupt preemption.
#[repr(C)]
pub struct Context {
    stack_pointer: u64,
}

impl Context {
    /// Creates an empty context for the currently executing stack.
    pub const fn empty() -> Self {
        Self { stack_pointer: 0 }
    }

    /// Builds the initial register frame at the top of a mapped kernel stack.
    ///
    /// The frame contains the six System V callee-saved registers, initial RFLAGS
    /// (reserved bit 1 and IF enabled), an entry point, and a fail-stop return address. The low stack canary is
    /// preserved by requiring the frame to remain above stack_start + 8.
    ///
    /// # Safety
    /// The caller must pass a writable supervisor stack mapping that remains
    /// alive and exclusively owned by this context until it is no longer used.
    pub unsafe fn on_stack(
        stack_start: u64,
        stack_top: u64,
        entry: extern "C" fn() -> !,
        return_trap: extern "C" fn() -> !,
    ) -> Result<Self, ContextError> {
        if stack_start == 0 || stack_top <= stack_start {
            return Err(ContextError::InvalidStackRange);
        }
        if stack_top & 0xF != 0 {
            return Err(ContextError::StackTopUnaligned);
        }

        // Six saved registers, initial RFLAGS, entry address, and return trap.
        const FRAME_WORDS: u64 = 9;
        const FRAME_BYTES: u64 = FRAME_WORDS * core::mem::size_of::<u64>() as u64;
        let frame_start = stack_top
            .checked_sub(FRAME_BYTES)
            .ok_or(ContextError::StackTooSmall)?;
        let canary_end = stack_start
            .checked_add(core::mem::size_of::<u64>() as u64)
            .ok_or(ContextError::InvalidStackRange)?;
        if frame_start < canary_end {
            return Err(ContextError::StackTooSmall);
        }

        let words = frame_start as *mut u64;
        // The switch routine restores registers in this exact order:
        // r15, r14, r13, r12, rbp, rbx, RFLAGS, then RET to the entry point.
        unsafe {
            ptr::write(words.add(0), 0);
            ptr::write(words.add(1), 0);
            ptr::write(words.add(2), 0);
            ptr::write(words.add(3), 0);
            ptr::write(words.add(4), 0);
            ptr::write(words.add(5), 0);
            // Start a new kernel task with the reserved RFLAGS bit and IF set.
            // Restored preempted contexts instead carry the flags saved by pushfq.
            ptr::write(words.add(6), 0x202);
            ptr::write(words.add(7), entry as usize as u64);
            ptr::write(words.add(8), return_trap as usize as u64);
        }

        Ok(Self {
            stack_pointer: frame_start,
        })
    }

    pub const fn is_initialized(&self) -> bool {
        self.stack_pointer != 0
    }
}

/// Errors reported by the initial kernel context implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextError {
    InvalidStackRange,
    StackTopUnaligned,
    StackTooSmall,
    ContextNotInitialized,
    ContextSwitchProbeFailed(u64),
    StackCanaryDamaged,
    StackGuardMapped,
    SchedulerFailed,
}

/// Saves the current callee-saved registers/RSP and restores another context.
///
/// Raw pointers are intentional here: ordinary Rust references must not stay
/// live on a suspended stack while another context mutates the saved RSP.
///
/// # Safety
/// Both pointers must identify distinct, live Context objects whose stacks
/// remain mapped and writable. The incoming stack must have been initialized
/// by Context::on_stack or saved previously by this function. Do not hold
/// spinlocks or Rust references to stack-local data owned by the suspended
/// context across a switch. RustOS is single-CPU; this is not an interrupt-driven
/// scheduler or an SMP synchronization primitive.
unsafe fn switch_raw(
    from: *mut Context,
    to: *const Context,
) -> Result<(), ContextError> {
    if from.is_null() || to.is_null() || ptr::eq(from.cast_const(), to) {
        return Err(ContextError::ContextNotInitialized);
    }

    let incoming = unsafe { ptr::addr_of!((*to).stack_pointer).read() };
    if incoming == 0 {
        return Err(ContextError::ContextNotInitialized);
    }

    // SAFETY: upheld by the caller contract; assembly saves the outgoing RSP
    // through from and restores the incoming RSP read from to.
    unsafe {
        rustos_context_switch(
            ptr::addr_of_mut!((*from).stack_pointer),
            incoming,
        );
    }
    Ok(())
}

unsafe extern "C" {
    fn rustos_context_switch(outgoing_stack_pointer: *mut u64, incoming_stack_pointer: u64);
}

core::arch::global_asm!(
    ".global rustos_context_switch",
    "rustos_context_switch:",
    // Save EFLAGS as well as the callee-saved registers. Timer interrupts
    // switch away with IF clear; a new task starts with IF set in its frame.
    "pushfq",
    "push rbx",
    "push rbp",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov [rdi], rsp",
    "mov rsp, rsi",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbp",
    "pop rbx",
    "popfq",
    "ret",
);

static MAIN_CONTEXT: AtomicPtr<Context> = AtomicPtr::new(ptr::null_mut());
static WORKER_CONTEXT: AtomicPtr<Context> = AtomicPtr::new(ptr::null_mut());
static WORKER_STAGE: AtomicU64 = AtomicU64::new(0);

const COOPERATIVE_TASKS: usize = 2;
const COOPERATIVE_TASK_STEPS: u64 = 3;

static SCHEDULER_MAIN_CONTEXT: AtomicPtr<Context> = AtomicPtr::new(ptr::null_mut());
static SCHEDULER_TASK_CONTEXTS: [AtomicPtr<Context>; COOPERATIVE_TASKS] = [
    AtomicPtr::new(ptr::null_mut()),
    AtomicPtr::new(ptr::null_mut()),
];
static SCHEDULER_TASK_STEPS: [AtomicU64; COOPERATIVE_TASKS] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
];
static SCHEDULER_TASK_DONE: [AtomicBool; COOPERATIVE_TASKS] = [
    AtomicBool::new(false),
    AtomicBool::new(false),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedulerReport {
    pub dispatches: u64,
    pub tasks_completed: u64,
    pub first_task_runs: u64,
    pub second_task_runs: u64,
    pub first_task_steps: u64,
    pub second_task_steps: u64,
}

const TIMER_PREEMPTION_TASKS: usize = 2;
const TIMER_PREEMPTION_DURATION_TICKS: u64 = 12;

/// Results from the real PIT-driven kernel-task preemption probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerPreemptionReport {
    pub elapsed_ticks: u64,
    pub task_switches: u64,
    pub tasks_completed: u64,
    pub first_task_runs: u64,
    pub second_task_runs: u64,
    pub first_task_progress: u64,
    pub second_task_progress: u64,
    pub stack_checks: u64,
}

struct TimerPreemptionState {
    scheduler: Scheduler<TIMER_PREEMPTION_TASKS>,
    main: Context,
    workers: [Context; TIMER_PREEMPTION_TASKS],
    task_ids: [TaskId; TIMER_PREEMPTION_TASKS],
    task_stacks: [*const KernelStack; TIMER_PREEMPTION_TASKS],
    physical_memory_offset: u64,
    done: [AtomicBool; TIMER_PREEMPTION_TASKS],
    progress: [AtomicU64; TIMER_PREEMPTION_TASKS],
    task_switches: AtomicU64,
    stack_checks: AtomicU64,
    tasks_completed: u64,
    start_tick: u64,
    finished: bool,
    failed: bool,
}

static TIMER_PREEMPTION_STATE: AtomicPtr<TimerPreemptionState> =
    AtomicPtr::new(ptr::null_mut());

/// Runs a three-yield QEMU probe on an independently allocated guarded stack.
///
/// This exercises actual RSP switching and callee-saved register restoration
/// in both directions. It does not yet pre-empt tasks, switch address spaces,
/// or make user-mode threads schedulable.
pub fn run_smoke(stack: &KernelStack, physical_memory_offset: u64) -> Result<u64, ContextError> {
    if !stack.canary_intact() {
        return Err(ContextError::StackCanaryDamaged);
    }
    if !stack.guards_unmapped(physical_memory_offset) {
        return Err(ContextError::StackGuardMapped);
    }

    let mut main = Context::empty();
    // SAFETY: KernelStack is a live, supervisor-writable mapping owned by the
    // kernel VM manager, and the worker is kept suspended until this returns.
    let mut worker = unsafe {
        Context::on_stack(
            stack.base(),
            stack.top(),
            smoke_worker,
            context_return_trap,
        )?
    };

    let main_pointer = ptr::addr_of_mut!(main);
    let worker_pointer = ptr::addr_of!(worker);
    MAIN_CONTEXT.store(main_pointer, Ordering::Release);
    WORKER_CONTEXT.store(worker_pointer.cast_mut(), Ordering::Release);
    WORKER_STAGE.store(0, Ordering::Release);

    // SAFETY: raw pointers refer to distinct live contexts; no Rust references
    // remain live while the assembly saves and changes the active stack.
    unsafe { switch_raw(main_pointer, worker_pointer)? };
    let first = WORKER_STAGE.load(Ordering::Acquire);
    if first != 1 {
        clear_context_pointers();
        return Err(ContextError::ContextSwitchProbeFailed(first));
    }

    // Resume the same worker context at the instruction after its first yield.
    unsafe { switch_raw(main_pointer, worker_pointer)? };
    let second = WORKER_STAGE.load(Ordering::Acquire);
    if second != 2 {
        clear_context_pointers();
        return Err(ContextError::ContextSwitchProbeFailed(second));
    }

    unsafe { switch_raw(main_pointer, worker_pointer)? };
    let third = WORKER_STAGE.load(Ordering::Acquire);
    clear_context_pointers();

    if third != 3 {
        return Err(ContextError::ContextSwitchProbeFailed(third));
    }
    if !stack.canary_intact() {
        return Err(ContextError::StackCanaryDamaged);
    }
    if !stack.guards_unmapped(physical_memory_offset) {
        return Err(ContextError::StackGuardMapped);
    }

    Ok(third)
}

/// Runs two real kernel execution contexts under the fixed-capacity round-robin policy.
///
/// Each worker executes three bounded steps and cooperatively yields to the
/// scheduler after every step. The scheduler saves/restores RSP through the
/// architecture context-switch primitive, updates task states, and reaps each
/// completed task. This is a cooperative kernel scheduler probe, not preemption.
pub fn run_cooperative_scheduler(
    first_stack: &KernelStack,
    second_stack: &KernelStack,
    physical_memory_offset: u64,
) -> Result<SchedulerReport, ContextError> {
    let stacks = [first_stack, second_stack];
    for stack in stacks {
        if !stack.canary_intact() {
            return Err(ContextError::StackCanaryDamaged);
        }
        if !stack.guards_unmapped(physical_memory_offset) {
            return Err(ContextError::StackGuardMapped);
        }
    }

    let mut scheduler = Scheduler::<COOPERATIVE_TASKS>::new();
    let first_id = scheduler
        .spawn()
        .map_err(|_| ContextError::SchedulerFailed)?;
    let second_id = scheduler
        .spawn()
        .map_err(|_| ContextError::SchedulerFailed)?;

    let mut main = Context::empty();
    // SAFETY: both stack mappings are live, supervisor-writable regions owned
    // by the VM manager and remain allocated for the entire probe.
    let mut workers = unsafe {
        [
            Context::on_stack(
                first_stack.base(),
                first_stack.top(),
                cooperative_worker_zero,
                context_return_trap,
            )?,
            Context::on_stack(
                second_stack.base(),
                second_stack.top(),
                cooperative_worker_one,
                context_return_trap,
            )?,
        ]
    };

    let main_pointer = ptr::addr_of_mut!(main);
    let worker_pointers = workers.as_mut_ptr();
    SCHEDULER_MAIN_CONTEXT.store(main_pointer, Ordering::Release);
    for index in 0..COOPERATIVE_TASKS {
        // SAFETY: worker_pointers addresses the two live elements in workers.
        let pointer = unsafe { worker_pointers.add(index) };
        SCHEDULER_TASK_CONTEXTS[index].store(pointer, Ordering::Release);
        SCHEDULER_TASK_STEPS[index].store(0, Ordering::Release);
        SCHEDULER_TASK_DONE[index].store(false, Ordering::Release);
    }

    let run_result = (|| {
        let mut dispatches = 0_u64;
        let mut tasks_completed = 0_u64;

        while let Some(task_id) = scheduler.schedule_next() {
            let index = if task_id == first_id {
                0
            } else if task_id == second_id {
                1
            } else {
                return Err(ContextError::SchedulerFailed);
            };

            let worker = SCHEDULER_TASK_CONTEXTS[index].load(Ordering::Acquire);
            if worker.is_null() {
                return Err(ContextError::ContextNotInitialized);
            }

            // SAFETY: main and worker contexts are distinct live objects. The
            // worker stack is owned by the caller and remains mapped.
            unsafe { switch_raw(main_pointer, worker)? };
            dispatches = dispatches.saturating_add(1);

            if !stacks[index].canary_intact() {
                return Err(ContextError::StackCanaryDamaged);
            }
            if !stacks[index].guards_unmapped(physical_memory_offset) {
                return Err(ContextError::StackGuardMapped);
            }

            if SCHEDULER_TASK_DONE[index].load(Ordering::Acquire) {
                scheduler
                    .exit_current()
                    .map_err(|_| ContextError::SchedulerFailed)?;
                tasks_completed = tasks_completed.saturating_add(1);
            }
        }

        let first = scheduler
            .snapshot(first_id)
            .map_err(|_| ContextError::SchedulerFailed)?;
        let second = scheduler
            .snapshot(second_id)
            .map_err(|_| ContextError::SchedulerFailed)?;
        let first_steps = SCHEDULER_TASK_STEPS[0].load(Ordering::Acquire);
        let second_steps = SCHEDULER_TASK_STEPS[1].load(Ordering::Acquire);

        if tasks_completed != COOPERATIVE_TASKS as u64
            || first.state != rustos_task_core::TaskState::Exited
            || second.state != rustos_task_core::TaskState::Exited
            || first_steps != COOPERATIVE_TASK_STEPS
            || second_steps != COOPERATIVE_TASK_STEPS
        {
            return Err(ContextError::SchedulerFailed);
        }

        let report = SchedulerReport {
            dispatches,
            tasks_completed,
            first_task_runs: first.run_count,
            second_task_runs: second.run_count,
            first_task_steps: first_steps,
            second_task_steps: second_steps,
        };

        scheduler
            .reap(first_id)
            .map_err(|_| ContextError::SchedulerFailed)?;
        scheduler
            .reap(second_id)
            .map_err(|_| ContextError::SchedulerFailed)?;
        if scheduler.occupied_count() != 0 || scheduler.current().is_some() {
            return Err(ContextError::SchedulerFailed);
        }

        Ok(report)
    })();

    SCHEDULER_MAIN_CONTEXT.store(ptr::null_mut(), Ordering::Release);
    for index in 0..COOPERATIVE_TASKS {
        SCHEDULER_TASK_CONTEXTS[index].store(ptr::null_mut(), Ordering::Release);
        SCHEDULER_TASK_STEPS[index].store(0, Ordering::Release);
        SCHEDULER_TASK_DONE[index].store(false, Ordering::Release);
    }

    run_result
}

fn cooperative_yield(index: usize) {
    let main = SCHEDULER_MAIN_CONTEXT.load(Ordering::Acquire);
    let worker = SCHEDULER_TASK_CONTEXTS[index].load(Ordering::Acquire);
    if main.is_null() || worker.is_null() {
        context_return_trap();
    }

    // SAFETY: the scheduler owns both contexts for the lifetime of the probe;
    // this worker is the only code that saves its own execution context.
    if unsafe { switch_raw(worker, main) }.is_err() {
        context_return_trap();
    }
}

fn cooperative_worker(index: usize) -> ! {
    for _ in 0..COOPERATIVE_TASK_STEPS {
        SCHEDULER_TASK_STEPS[index].fetch_add(1, Ordering::Relaxed);
        cooperative_yield(index);
    }

    SCHEDULER_TASK_DONE[index].store(true, Ordering::Release);
    cooperative_yield(index);

    // An exited task must never be scheduled again.
    context_return_trap()
}

extern "C" fn cooperative_worker_zero() -> ! {
    cooperative_worker(0)
}

extern "C" fn cooperative_worker_one() -> ! {
    cooperative_worker(1)
}

/// Runs two busy kernel tasks and lets the PIT timer pre-empt them.
///
/// The caller must have initialized the legacy PIT and PIC and must enter with
/// interrupts enabled. The function temporarily disables interrupts while it
/// publishes its state, then starts the first task with IF set in its initial
/// RFLAGS frame. The final timer interrupt switches back to the suspended boot
/// context with IF clear; this function restores interrupts before returning.
pub fn run_timer_preemption_test(
    first_stack: &KernelStack,
    second_stack: &KernelStack,
    physical_memory_offset: u64,
) -> Result<TimerPreemptionReport, ContextError> {
    if !TIMER_PREEMPTION_STATE.load(Ordering::Acquire).is_null() {
        return Err(ContextError::SchedulerFailed);
    }

    for stack in [first_stack, second_stack] {
        if !stack.canary_intact() {
            return Err(ContextError::StackCanaryDamaged);
        }
        if !stack.guards_unmapped(physical_memory_offset) {
            return Err(ContextError::StackGuardMapped);
        }
    }

    x86_64::instructions::interrupts::disable();

    let run_result = (|| {
        let mut scheduler = Scheduler::<TIMER_PREEMPTION_TASKS>::new();
        let first_id = scheduler
            .spawn()
            .map_err(|_| ContextError::SchedulerFailed)?;
        let second_id = scheduler
            .spawn()
            .map_err(|_| ContextError::SchedulerFailed)?;

        // SAFETY: both stacks are mapped supervisor-writable regions owned by
        // the VM manager; they remain live until this function has returned.
        let workers = unsafe {
            [
                Context::on_stack(
                    first_stack.base(),
                    first_stack.top(),
                    timer_preemption_worker_zero,
                    context_return_trap,
                )?,
                Context::on_stack(
                    second_stack.base(),
                    second_stack.top(),
                    timer_preemption_worker_one,
                    context_return_trap,
                )?,
            ]
        };

        let mut state = TimerPreemptionState {
            scheduler,
            main: Context::empty(),
            workers,
            task_ids: [first_id, second_id],
            task_stacks: [first_stack as *const KernelStack, second_stack as *const KernelStack],
            physical_memory_offset,
            done: [AtomicBool::new(false), AtomicBool::new(false)],
            progress: [AtomicU64::new(0), AtomicU64::new(0)],
            task_switches: AtomicU64::new(0),
            stack_checks: AtomicU64::new(0),
            tasks_completed: 0,
            start_tick: crate::interrupts::ticks(),
            finished: false,
            failed: false,
        };

        let first_selected = state
            .scheduler
            .schedule_next()
            .ok_or(ContextError::SchedulerFailed)?;
        if first_selected != first_id {
            return Err(ContextError::SchedulerFailed);
        }

        let state_pointer = ptr::addr_of_mut!(state);
        TIMER_PREEMPTION_STATE.store(state_pointer, Ordering::Release);

        // SAFETY: state_pointer points to the live local state created above;
        // the object stays in this suspended stack frame until both tasks exit.
        let (main_pointer, first_worker_pointer) = unsafe {
            (
                ptr::addr_of_mut!((*state_pointer).main),
                ptr::addr_of!((*state_pointer).workers[0]),
            )
        };

        // SAFETY: the state and both contexts remain on this suspended boot
        // stack; the timer handler is the only code that mutates the scheduler.
        unsafe { switch_raw(main_pointer, first_worker_pointer)? };

        // This line executes only after the PIT handler has marked both tasks
        // exited and switched back to the saved boot context.
        if !state.finished
            || state.failed
            || state.tasks_completed != TIMER_PREEMPTION_TASKS as u64
        {
            return Err(ContextError::SchedulerFailed);
        }

        let first = state
            .scheduler
            .snapshot(first_id)
            .map_err(|_| ContextError::SchedulerFailed)?;
        let second = state
            .scheduler
            .snapshot(second_id)
            .map_err(|_| ContextError::SchedulerFailed)?;
        let first_progress = state.progress[0].load(Ordering::Acquire);
        let second_progress = state.progress[1].load(Ordering::Acquire);
        let switches = state.task_switches.load(Ordering::Acquire);
        let stack_checks = state.stack_checks.load(Ordering::Acquire);
        let elapsed = crate::interrupts::ticks().saturating_sub(state.start_tick);

        if first.state != TaskState::Exited
            || second.state != TaskState::Exited
            || !state.done[0].load(Ordering::Acquire)
            || !state.done[1].load(Ordering::Acquire)
            || first_progress == 0
            || second_progress == 0
            || switches < 8
            || stack_checks < TIMER_PREEMPTION_DURATION_TICKS
            || elapsed < TIMER_PREEMPTION_DURATION_TICKS
        {
            return Err(ContextError::SchedulerFailed);
        }

        let report = TimerPreemptionReport {
            elapsed_ticks: elapsed,
            task_switches: switches,
            tasks_completed: state.tasks_completed,
            first_task_runs: first.run_count,
            second_task_runs: second.run_count,
            first_task_progress: first_progress,
            second_task_progress: second_progress,
            stack_checks,
        };

        state.scheduler
            .reap(first_id)
            .map_err(|_| ContextError::SchedulerFailed)?;
        state.scheduler
            .reap(second_id)
            .map_err(|_| ContextError::SchedulerFailed)?;
        if state.scheduler.occupied_count() != 0 || state.scheduler.current().is_some() {
            return Err(ContextError::SchedulerFailed);
        }

        if !first_stack.canary_intact()
            || !second_stack.canary_intact()
            || !first_stack.guards_unmapped(physical_memory_offset)
            || !second_stack.guards_unmapped(physical_memory_offset)
        {
            return Err(ContextError::StackCanaryDamaged);
        }

        Ok(report)
    })();

    TIMER_PREEMPTION_STATE.store(ptr::null_mut(), Ordering::Release);
    x86_64::instructions::interrupts::enable();
    run_result
}

/// Called by the PIT handler after acknowledging IRQ0.
///
/// A task's saved RSP points into its interrupted timer-handler stack. When
/// selected again, it resumes after the switch call and eventually returns
/// through the original IRETQ frame to the instruction it was running.
pub fn on_timer_interrupt() {
    let state_pointer = TIMER_PREEMPTION_STATE.load(Ordering::Acquire);
    if state_pointer.is_null() {
        return;
    }

    // Work out the next switch using a short-lived exclusive borrow. The borrow
    // ends before the stack switch; another task's timer handler may then use
    // the same scheduler state on this single-CPU kernel.
    let decision = unsafe {
        let state = &mut *state_pointer;
        if state.finished {
            return;
        }

        let Some(current_id) = state.scheduler.current() else {
            state.failed = true;
            return;
        };
        let Some(current_index) = state.task_ids.iter().position(|id| *id == current_id) else {
            state.failed = true;
            return;
        };

        // Validate every task stack at each timer scheduling point, not just
        // once after the test. This catches canary damage and mapped guard pages
        // before any task context is resumed.
        let mut stacks_valid = true;
        for stack_pointer in state.task_stacks {
            if stack_pointer.is_null()
                || !(*stack_pointer).canary_intact()
                || !(*stack_pointer).guards_unmapped(state.physical_memory_offset)
            {
                stacks_valid = false;
                break;
            }
        }
        state.stack_checks.fetch_add(1, Ordering::Relaxed);

        if !stacks_valid {
            state.failed = true;
            state.finished = true;
            Some((
                ptr::addr_of_mut!(state.workers[current_index]),
                ptr::addr_of!(state.main),
                true,
            ))
        } else {
            if state.done[current_index].load(Ordering::Acquire) {
                if state.scheduler.exit_current().is_err() {
                    state.failed = true;
                    return;
                }
                state.tasks_completed = state.tasks_completed.saturating_add(1);
            }

            match state.scheduler.schedule_next() {
                Some(next_id) => {
                    let Some(next_index) = state.task_ids.iter().position(|id| *id == next_id) else {
                        state.failed = true;
                        return;
                    };
                    if current_index == next_index {
                        None
                    } else {
                        state.task_switches.fetch_add(1, Ordering::Relaxed);
                        Some((
                            ptr::addr_of_mut!(state.workers[current_index]),
                            ptr::addr_of!(state.workers[next_index]),
                            false,
                        ))
                    }
                }
                None => {
                    if state.tasks_completed != TIMER_PREEMPTION_TASKS as u64 {
                        state.failed = true;
                        return;
                    }
                    state.finished = true;
                    Some((
                        ptr::addr_of_mut!(state.workers[current_index]),
                        ptr::addr_of!(state.main),
                        true,
                    ))
                }
            }
        }
    };

    let Some((from, to, returning_to_main)) = decision else {
        return;
    };

    if returning_to_main {
        // Disable further scheduler callbacks before restoring the boot stack.
        TIMER_PREEMPTION_STATE.store(ptr::null_mut(), Ordering::Release);
    }

    // SAFETY: both context pointers refer to live fields in the suspended state
    // object. The state object remains alive until the main context resumes.
    if unsafe { switch_raw(from, to) }.is_err() {
        if !returning_to_main {
            unsafe { (*state_pointer).failed = true; }
        } else {
            context_return_trap();
        }
    }
}

fn timer_preemption_worker(index: usize) -> ! {
    let state_pointer = TIMER_PREEMPTION_STATE.load(Ordering::Acquire);
    if state_pointer.is_null() {
        context_return_trap();
    }

    let deadline = unsafe {
        (*state_pointer)
            .start_tick
            .saturating_add(TIMER_PREEMPTION_DURATION_TICKS)
    };

    loop {
        if crate::interrupts::ticks() >= deadline {
            // The task stops doing work but remains on its guarded stack until
            // the next PIT interrupt retires it and selects another task.
            unsafe {
                (*state_pointer).done[index].store(true, Ordering::Release);
            }
            loop {
                x86_64::instructions::hlt();
            }
        }

        unsafe {
            (*state_pointer).progress[index].fetch_add(1, Ordering::Relaxed);
        }
        core::hint::spin_loop();
    }
}

extern "C" fn timer_preemption_worker_zero() -> ! {
    timer_preemption_worker(0)
}

extern "C" fn timer_preemption_worker_one() -> ! {
    timer_preemption_worker(1)
}

fn clear_context_pointers() {
    MAIN_CONTEXT.store(ptr::null_mut(), Ordering::Release);
    WORKER_CONTEXT.store(ptr::null_mut(), Ordering::Release);
}

extern "C" fn smoke_worker() -> ! {
    let main = MAIN_CONTEXT.load(Ordering::Acquire);
    let worker = WORKER_CONTEXT.load(Ordering::Acquire);
    if main.is_null() || worker.is_null() {
        context_return_trap();
    }

    WORKER_STAGE.store(1, Ordering::Release);
    // SAFETY: pointers are published by run_smoke and remain live while the
    // main context is suspended. No Rust references to either context are made.
    if unsafe { switch_raw(worker, main) }.is_err() {
        context_return_trap();
    }

    WORKER_STAGE.store(2, Ordering::Release);
    if unsafe { switch_raw(worker, main) }.is_err() {
        context_return_trap();
    }

    WORKER_STAGE.store(3, Ordering::Release);
    if unsafe { switch_raw(worker, main) }.is_err() {
        context_return_trap();
    }

    context_return_trap()
}

extern "C" fn context_return_trap() -> ! {
    loop {
        x86_64::instructions::hlt();
    }
}
