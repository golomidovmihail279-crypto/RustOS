use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use crate::vm::KernelStack;

/// A suspended x86_64 kernel execution context.
///
/// The stack pointer addresses the saved callee-saved register frame consumed
/// by rustos_context_switch. Contexts are single-CPU cooperative state only.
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
    /// The frame contains the six System V callee-saved registers, an initial
    /// entry point, and a fail-stop return address. The low stack canary is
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

        // Six saved registers, one entry address, and one return trap.
        const FRAME_BYTES: u64 = 8 * core::mem::size_of::<u64>() as u64;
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
        // r15, r14, r13, r12, rbp, rbx, then RET to the entry point.
        unsafe {
            ptr::write(words.add(0), 0);
            ptr::write(words.add(1), 0);
            ptr::write(words.add(2), 0);
            ptr::write(words.add(3), 0);
            ptr::write(words.add(4), 0);
            ptr::write(words.add(5), 0);
            ptr::write(words.add(6), entry as usize as u64);
            ptr::write(words.add(7), return_trap as usize as u64);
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
    "ret",
);

static MAIN_CONTEXT: AtomicPtr<Context> = AtomicPtr::new(ptr::null_mut());
static WORKER_CONTEXT: AtomicPtr<Context> = AtomicPtr::new(ptr::null_mut());
static WORKER_STAGE: AtomicU64 = AtomicU64::new(0);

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
