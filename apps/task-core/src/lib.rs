#![no_std]

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskId(u64);
impl TaskId { pub const fn get(self) -> u64 { self.0 } }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState { Ready, Running, Blocked, Exited }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchedulerError {
    CapacityFull, IdentifierExhausted, NoRunningTask,
    UnknownTask, TaskNotBlocked, TaskNotExited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskSnapshot {
    pub id: TaskId,
    pub state: TaskState,
    pub run_count: u64,
}

#[derive(Clone, Copy)]
struct TaskRecord { id: TaskId, state: TaskState, run_count: u64 }

/// Fixed-capacity round-robin scheduling policy. This crate tracks task state
/// and selects ready tasks; it does not switch CPU registers/stacks, create
/// address spaces, or execute task entry points.
pub struct Scheduler<const N: usize> {
    tasks: [Option<TaskRecord>; N],
    next_id: u64,
    next_slot: usize,
    current_slot: Option<usize>,
}

impl<const N: usize> Scheduler<N> {
    pub const fn new() -> Self {
        Self { tasks: [None; N], next_id: 1, next_slot: 0, current_slot: None }
    }

    pub const fn capacity(&self) -> usize { N }

    pub fn spawn(&mut self) -> Result<TaskId, SchedulerError> {
        let slot = self.tasks.iter().position(Option::is_none)
            .ok_or(SchedulerError::CapacityFull)?;
        let next_id = self.next_id.checked_add(1)
            .ok_or(SchedulerError::IdentifierExhausted)?;
        let id = TaskId(self.next_id);
        self.tasks[slot] = Some(TaskRecord { id, state: TaskState::Ready, run_count: 0 });
        self.next_id = next_id;
        Ok(id)
    }

    /// Returns the next ready task in circular slot order.
    /// The previous running task becomes ready before selection.
    pub fn schedule_next(&mut self) -> Option<TaskId> {
        if let Some(current) = self.current_slot.take() {
            if let Some(task) = self.tasks[current].as_mut() {
                if task.state == TaskState::Running { task.state = TaskState::Ready; }
            }
        }
        if N == 0 { self.next_slot = 0; return None; }

        for offset in 0..N {
            let slot = (self.next_slot + offset) % N;
            let Some(task) = self.tasks[slot].as_mut() else { continue };
            if task.state != TaskState::Ready { continue; }
            task.state = TaskState::Running;
            task.run_count = task.run_count.saturating_add(1);
            let id = task.id;
            self.current_slot = Some(slot);
            self.next_slot = (slot + 1) % N;
            return Some(id);
        }
        None
    }

    pub fn current(&self) -> Option<TaskId> {
        let slot = self.current_slot?;
        self.tasks[slot].map(|task| task.id)
    }

    pub fn block_current(&mut self) -> Result<TaskId, SchedulerError> {
        let slot = self.current_slot.ok_or(SchedulerError::NoRunningTask)?;
        let task = self.tasks[slot].as_mut().ok_or(SchedulerError::NoRunningTask)?;
        if task.state != TaskState::Running { return Err(SchedulerError::NoRunningTask); }
        task.state = TaskState::Blocked;
        self.current_slot = None;
        Ok(task.id)
    }

    pub fn wake(&mut self, id: TaskId) -> Result<(), SchedulerError> {
        let task = self.find_mut(id).ok_or(SchedulerError::UnknownTask)?;
        if task.state != TaskState::Blocked { return Err(SchedulerError::TaskNotBlocked); }
        task.state = TaskState::Ready;
        Ok(())
    }

    pub fn exit_current(&mut self) -> Result<TaskId, SchedulerError> {
        let slot = self.current_slot.ok_or(SchedulerError::NoRunningTask)?;
        let task = self.tasks[slot].as_mut().ok_or(SchedulerError::NoRunningTask)?;
        if task.state != TaskState::Running { return Err(SchedulerError::NoRunningTask); }
        task.state = TaskState::Exited;
        self.current_slot = None;
        Ok(task.id)
    }

    /// Frees a scheduler slot after a task has exited.
    pub fn reap(&mut self, id: TaskId) -> Result<(), SchedulerError> {
        let slot = self.tasks.iter()
            .position(|entry| entry.is_some_and(|task| task.id == id))
            .ok_or(SchedulerError::UnknownTask)?;
        let task = self.tasks[slot].ok_or(SchedulerError::UnknownTask)?;
        if task.state != TaskState::Exited { return Err(SchedulerError::TaskNotExited); }
        self.tasks[slot] = None;
        if slot < self.next_slot { self.next_slot = slot; }
        Ok(())
    }

    pub fn snapshot(&self, id: TaskId) -> Result<TaskSnapshot, SchedulerError> {
        let task = self.find(id).ok_or(SchedulerError::UnknownTask)?;
        Ok(TaskSnapshot { id: task.id, state: task.state, run_count: task.run_count })
    }

    pub fn ready_count(&self) -> usize {
        self.tasks.iter().filter(|entry| entry.is_some_and(|t| t.state == TaskState::Ready)).count()
    }

    /// Includes exited tasks that have not yet been reaped.
    pub fn occupied_count(&self) -> usize {
        self.tasks.iter().filter(|entry| entry.is_some()).count()
    }

    fn find(&self, id: TaskId) -> Option<&TaskRecord> {
        self.tasks.iter().flatten().find(|task| task.id == id)
    }
    fn find_mut(&mut self, id: TaskId) -> Option<&mut TaskRecord> {
        self.tasks.iter_mut().flatten().find(|task| task.id == id)
    }
}

impl<const N: usize> Default for Scheduler<N> {
    fn default() -> Self { Self::new() }
}

#[cfg(test)]
mod tests {
    use super::{Scheduler, SchedulerError, TaskState};

    #[test]
    fn selects_ready_tasks_in_round_robin_order() {
        let mut s = Scheduler::<3>::new();
        let a = s.spawn().unwrap(); let b = s.spawn().unwrap(); let c = s.spawn().unwrap();
        assert_eq!(s.schedule_next(), Some(a));
        assert_eq!(s.schedule_next(), Some(b));
        assert_eq!(s.schedule_next(), Some(c));
        assert_eq!(s.schedule_next(), Some(a));
        assert_eq!(s.snapshot(a).unwrap().run_count, 2);
    }

    #[test]
    fn blocked_tasks_are_skipped_until_woken() {
        let mut s = Scheduler::<2>::new();
        let a = s.spawn().unwrap(); let b = s.spawn().unwrap();
        assert_eq!(s.schedule_next(), Some(a));
        assert_eq!(s.block_current(), Ok(a));
        assert_eq!(s.schedule_next(), Some(b));
        assert_eq!(s.snapshot(a).unwrap().state, TaskState::Blocked);
        s.wake(a).unwrap();
        assert_eq!(s.schedule_next(), Some(a));
    }

    #[test]
    fn exited_tasks_can_be_reaped() {
        let mut s = Scheduler::<2>::new();
        let a = s.spawn().unwrap(); let b = s.spawn().unwrap();
        assert_eq!(s.schedule_next(), Some(a));
        assert_eq!(s.exit_current(), Ok(a));
        assert_eq!(s.schedule_next(), Some(b));
        assert_eq!(s.reap(a), Err(SchedulerError::TaskNotExited));
        assert_eq!(s.exit_current(), Ok(b));
        s.reap(a).unwrap(); s.reap(b).unwrap();
        assert_eq!(s.occupied_count(), 0);
        assert_eq!(s.schedule_next(), None);
    }

    #[test]
    fn rejects_spawning_when_capacity_is_full() {
        let mut s = Scheduler::<1>::new();
        s.spawn().unwrap();
        assert_eq!(s.spawn(), Err(SchedulerError::CapacityFull));
    }

    #[test]
    fn reclaimed_slots_get_new_ids() {
        let mut s = Scheduler::<1>::new();
        let old = s.spawn().unwrap();
        s.schedule_next(); s.exit_current().unwrap(); s.reap(old).unwrap();
        let new = s.spawn().unwrap();
        assert_ne!(old, new);
        assert_eq!(s.schedule_next(), Some(new));
    }

    #[test]
    fn returns_none_when_no_task_is_ready() {
        let mut s = Scheduler::<2>::new();
        assert_eq!(s.schedule_next(), None);
        let id = s.spawn().unwrap();
        assert_eq!(s.schedule_next(), Some(id));
        s.block_current().unwrap();
        assert_eq!(s.schedule_next(), None);
    }

    #[test]
    fn rejects_invalid_transitions_and_unknown_ids() {
        let mut s = Scheduler::<2>::new();
        let id = s.spawn().unwrap();
        assert_eq!(s.wake(id), Err(SchedulerError::TaskNotBlocked));
        assert_eq!(s.reap(id), Err(SchedulerError::TaskNotExited));
        assert_eq!(s.snapshot(super::TaskId(999)), Err(SchedulerError::UnknownTask));
    }

    #[test]
    fn supports_zero_capacity_scheduler() {
        let mut s = Scheduler::<0>::new();
        assert_eq!(s.schedule_next(), None);
        assert_eq!(s.spawn(), Err(SchedulerError::CapacityFull));
    }
}
