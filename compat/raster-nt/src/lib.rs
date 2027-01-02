#![no_std]

//! Allocation-free foundations for Raster's Windows NT compatibility layer.
//!
//! This crate models process lifecycle, generation-checked object handles, and
//! user address-space regions. It deliberately does not execute code, create
//! ring-3 processes, install page tables, or claim full Windows NT semantics.

/// Page size used by the x86_64 Raster address-space policy.
pub const PAGE_SIZE: u64 = 4096;
/// Lowest user virtual address accepted by the current x86_64 policy.
pub const USER_ADDRESS_MIN: u64 = 0x0000_0000_0001_0000;
/// Exclusive upper bound of the current lower-half user address space.
pub const USER_ADDRESS_MAX: u64 = 0x0000_8000_0000_0000;

/// A Windows-style NTSTATUS value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct NtStatus(u32);

impl NtStatus {
    pub const SUCCESS: Self = Self(0x0000_0000);
    pub const PENDING: Self = Self(0x0000_0103);
    pub const INVALID_PARAMETER: Self = Self(0xC000_000D);
    pub const INVALID_DEVICE_STATE: Self = Self(0xC000_0184);
    pub const ACCESS_DENIED: Self = Self(0xC000_0022);
    pub const INSUFFICIENT_RESOURCES: Self = Self(0xC000_009A);
    pub const INVALID_HANDLE: Self = Self(0xC000_0008);
    pub const OBJECT_TYPE_MISMATCH: Self = Self(0xC000_0024);
    pub const PROCESS_IS_TERMINATING: Self = Self(0xC000_010A);
    pub const CONFLICTING_ADDRESSES: Self = Self(0xC000_0018);
    pub const INVALID_PAGE_PROTECTION: Self = Self(0xC000_0045);
    pub const NOT_FOUND: Self = Self(0xC000_0225);
    pub const NOT_IMPLEMENTED: Self = Self(0xC000_0002);
    pub const INVALID_SYSTEM_SERVICE: Self = Self(0xC000_001C);

    pub const fn from_raw(value: u32) -> Self {
        Self(value)
    }

    pub const fn raw(self) -> u32 {
        self.0
    }

    /// NT_SUCCESS semantics: success and informational values are non-negative.
    pub const fn is_success(self) -> bool {
        self.0 & 0x8000_0000 == 0
    }
}

/// A bit set of access rights granted to an NT object handle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct AccessMask(u32);

impl AccessMask {
    pub const NONE: Self = Self(0);
    pub const QUERY: Self = Self(1 << 0);
    pub const SYNCHRONIZE: Self = Self(1 << 1);
    pub const READ: Self = Self(1 << 2);
    pub const WRITE: Self = Self(1 << 3);
    pub const EXECUTE: Self = Self(1 << 4);
    pub const DUPLICATE: Self = Self(1 << 5);
    pub const ALL: Self = Self(u32::MAX);

    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn contains(self, requested: Self) -> bool {
        self.0 & requested.0 == requested.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Object categories understood by the initial Raster NT object model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ObjectType {
    Process,
    Thread,
    Event,
    File,
    Section,
    Console,
}

/// A stable reference to a kernel-owned object, not a raw memory pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NtObjectRef {
    pub object_type: ObjectType,
    pub object_id: u64,
}

impl NtObjectRef {
    pub const fn new(object_type: ObjectType, object_id: u64) -> Self {
        Self {
            object_type,
            object_id,
        }
    }
}

/// A user-visible handle. The raw value combines a slot index and generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct NtHandle(u64);

impl NtHandle {
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy)]
struct HandleSlot {
    generation: u32,
    retired: bool,
    object: Option<NtObjectRef>,
    access: AccessMask,
}

impl HandleSlot {
    const EMPTY: Self = Self {
        generation: 1,
        retired: false,
        object: None,
        access: AccessMask::NONE,
    };

    fn advance_generation(&mut self) {
        if let Some(next) = self.generation.checked_add(1) {
            self.generation = next;
        } else {
            // Never wrap a generation: stale handles must not become valid again.
            self.retired = true;
        }
    }
}

/// A bounded, allocation-free NT handle table.
///
/// The upper 32 bits of a handle are its generation; the lower 32 bits contain
/// a one-based slot index. Closing a handle changes the generation so stale
/// values cannot refer to a subsequently reused slot.
pub struct HandleTable<const N: usize> {
    slots: [HandleSlot; N],
}

impl<const N: usize> HandleTable<N> {
    pub const fn new() -> Self {
        Self {
            slots: [HandleSlot::EMPTY; N],
        }
    }

    pub fn insert(
        &mut self,
        object: NtObjectRef,
        access: AccessMask,
    ) -> Result<NtHandle, NtStatus> {
        if N == 0 || N > u32::MAX as usize || object.object_id == 0 {
            return Err(NtStatus::INVALID_PARAMETER);
        }

        let Some((index, slot)) = self
            .slots
            .iter_mut()
            .enumerate()
            .find(|(_, slot)| slot.object.is_none() && !slot.retired)
        else {
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        };

        slot.object = Some(object);
        slot.access = access;

        let one_based_index =
            u32::try_from(index + 1).map_err(|_| NtStatus::INVALID_PARAMETER)?;
        let raw = (u64::from(slot.generation) << 32) | u64::from(one_based_index);
        Ok(NtHandle(raw))
    }

    pub fn lookup(
        &self,
        handle: NtHandle,
        expected_type: Option<ObjectType>,
        requested_access: AccessMask,
    ) -> Result<NtObjectRef, NtStatus> {
        let (index, generation) = decode_handle(handle)?;
        let slot = self.slots.get(index).ok_or(NtStatus::INVALID_HANDLE)?;

        if slot.generation != generation {
            return Err(NtStatus::INVALID_HANDLE);
        }

        let object = slot.object.ok_or(NtStatus::INVALID_HANDLE)?;
        if let Some(expected) = expected_type {
            if object.object_type != expected {
                return Err(NtStatus::OBJECT_TYPE_MISMATCH);
            }
        }
        if !slot.access.contains(requested_access) {
            return Err(NtStatus::ACCESS_DENIED);
        }

        Ok(object)
    }

    pub fn close(&mut self, handle: NtHandle) -> Result<NtObjectRef, NtStatus> {
        let (index, generation) = decode_handle(handle)?;
        let slot = self
            .slots
            .get_mut(index)
            .ok_or(NtStatus::INVALID_HANDLE)?;

        if slot.generation != generation {
            return Err(NtStatus::INVALID_HANDLE);
        }

        let object = slot.object.take().ok_or(NtStatus::INVALID_HANDLE)?;
        slot.access = AccessMask::NONE;
        slot.advance_generation();
        Ok(object)
    }

    /// Invalidates every open handle and advances each affected slot generation.
    pub fn revoke_all(&mut self) -> usize {
        let mut revoked = 0;
        for slot in &mut self.slots {
            if slot.object.take().is_some() {
                slot.access = AccessMask::NONE;
                slot.advance_generation();
                revoked += 1;
            }
        }
        revoked
    }

    pub fn len(&self) -> usize {
        self.slots.iter().filter(|slot| slot.object.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<const N: usize> Default for HandleTable<N> {
    fn default() -> Self {
        Self::new()
    }
}

fn decode_handle(handle: NtHandle) -> Result<(usize, u32), NtStatus> {
    let index = (handle.0 & 0xFFFF_FFFF) as u32;
    let generation = (handle.0 >> 32) as u32;

    if index == 0 || generation == 0 {
        return Err(NtStatus::INVALID_HANDLE);
    }

    let slot_index = usize::try_from(index - 1).map_err(|_| NtStatus::INVALID_HANDLE)?;
    Ok((slot_index, generation))
}

/// State of a Raster-managed Windows process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessState {
    Created,
    Ready,
    Running,
    Suspended,
    Exited(i32),
    Failed(NtStatus),
}

impl ProcessState {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Exited(_) | Self::Failed(_))
    }
}

/// Initial process descriptor used by the future Raster process host.
///
/// It records validated image metadata and lifecycle state. It is not yet a
/// kernel process control block and does not own page tables or CPU registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessControlBlock {
    process_id: u64,
    parent_id: Option<u64>,
    image_base: u64,
    image_size: u64,
    entry_point: u64,
    state: ProcessState,
}

impl ProcessControlBlock {
    pub fn new(
        process_id: u64,
        parent_id: Option<u64>,
        image_base: u64,
        image_size: u64,
        entry_point: u64,
    ) -> Result<Self, NtStatus> {
        let image_end = image_base
            .checked_add(image_size)
            .ok_or(NtStatus::INVALID_PARAMETER)?;

        if process_id == 0
            || parent_id == Some(process_id)
            || image_size == 0
            || image_base < USER_ADDRESS_MIN
            || image_base % PAGE_SIZE != 0
            || image_size % PAGE_SIZE != 0
            || image_end > USER_ADDRESS_MAX
            || entry_point < image_base
            || entry_point >= image_end
        {
            return Err(NtStatus::INVALID_PARAMETER);
        }

        Ok(Self {
            process_id,
            parent_id,
            image_base,
            image_size,
            entry_point,
            state: ProcessState::Created,
        })
    }

    pub const fn process_id(&self) -> u64 {
        self.process_id
    }

    pub const fn parent_id(&self) -> Option<u64> {
        self.parent_id
    }

    pub const fn image_base(&self) -> u64 {
        self.image_base
    }

    pub const fn image_size(&self) -> u64 {
        self.image_size
    }

    pub const fn entry_point(&self) -> u64 {
        self.entry_point
    }

    pub const fn state(&self) -> ProcessState {
        self.state
    }

    pub fn mark_ready(&mut self) -> Result<(), NtStatus> {
        self.require_state(ProcessState::Created)?;
        self.state = ProcessState::Ready;
        Ok(())
    }

    pub fn dispatch(&mut self) -> Result<(), NtStatus> {
        self.require_state(ProcessState::Ready)?;
        self.state = ProcessState::Running;
        Ok(())
    }

    pub fn yield_to_ready(&mut self) -> Result<(), NtStatus> {
        self.require_state(ProcessState::Running)?;
        self.state = ProcessState::Ready;
        Ok(())
    }

    pub fn suspend(&mut self) -> Result<(), NtStatus> {
        match self.state {
            ProcessState::Ready | ProcessState::Running => {
                self.state = ProcessState::Suspended;
                Ok(())
            }
            _ => Err(self.invalid_transition_status()),
        }
    }

    pub fn resume(&mut self) -> Result<(), NtStatus> {
        self.require_state(ProcessState::Suspended)?;
        self.state = ProcessState::Ready;
        Ok(())
    }

    pub fn exit(&mut self, exit_code: i32) -> Result<(), NtStatus> {
        if self.state.is_terminal() {
            return Err(NtStatus::PROCESS_IS_TERMINATING);
        }
        self.state = ProcessState::Exited(exit_code);
        Ok(())
    }

    pub fn fail(&mut self, status: NtStatus) -> Result<(), NtStatus> {
        if self.state.is_terminal() {
            return Err(NtStatus::PROCESS_IS_TERMINATING);
        }
        if status.is_success() {
            return Err(NtStatus::INVALID_PARAMETER);
        }
        self.state = ProcessState::Failed(status);
        Ok(())
    }

    fn require_state(&self, expected: ProcessState) -> Result<(), NtStatus> {
        if self.state == expected {
            Ok(())
        } else {
            Err(self.invalid_transition_status())
        }
    }

    fn invalid_transition_status(&self) -> NtStatus {
        if self.state.is_terminal() {
            NtStatus::PROCESS_IS_TERMINATING
        } else {
            NtStatus::INVALID_DEVICE_STATE
        }
    }
}

/// Page permissions for a Windows user-mode virtual memory region.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct MemoryProtection(u8);

impl MemoryProtection {
    pub const NO_ACCESS: Self = Self(0);
    pub const READ: Self = Self(1 << 0);
    pub const WRITE: Self = Self(1 << 1);
    pub const EXECUTE: Self = Self(1 << 2);
    pub const READ_ONLY: Self = Self(Self::READ.0);
    pub const READ_WRITE: Self = Self(Self::READ.0 | Self::WRITE.0);
    pub const READ_EXECUTE: Self = Self(Self::READ.0 | Self::EXECUTE.0);
    pub const READ_WRITE_EXECUTE: Self =
        Self(Self::READ.0 | Self::WRITE.0 | Self::EXECUTE.0);

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn contains(self, required: Self) -> bool {
        self.0 & required.0 == required.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_write_execute(self) -> bool {
        self.contains(Self::WRITE) && self.contains(Self::EXECUTE)
    }
}

/// Purpose of a mapped or reserved user virtual-memory range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryRegionKind {
    Image,
    Stack,
    Heap,
    Shared,
    ProcessEnvironment,
    ThreadEnvironment,
    Guard,
}

/// A page-aligned user virtual-memory region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryRegion {
    pub base: u64,
    pub size: u64,
    pub protection: MemoryProtection,
    pub kind: MemoryRegionKind,
}

impl MemoryRegion {
    pub const fn end(self) -> Option<u64> {
        self.base.checked_add(self.size)
    }

    pub const fn contains(self, address: u64) -> bool {
        match self.end() {
            Some(end) => address >= self.base && address < end,
            None => false,
        }
    }

    pub const fn allows(self, access: MemoryAccess) -> bool {
        self.protection.contains(access.required_protection())
    }
}

/// An operation checked against a region's permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryAccess {
    Read,
    Write,
    Execute,
}

impl MemoryAccess {
    const fn required_protection(self) -> MemoryProtection {
        match self {
            Self::Read => MemoryProtection::READ,
            Self::Write => MemoryProtection::WRITE,
            Self::Execute => MemoryProtection::EXECUTE,
        }
    }
}

/// A bounded user address-space map.
///
/// This is metadata only. The kernel must later connect accepted ranges to
/// process-owned page tables and physical frames before it can host code.
pub struct AddressSpace<const N: usize> {
    regions: [Option<MemoryRegion>; N],
}

impl<const N: usize> AddressSpace<N> {
    pub const fn new() -> Self {
        Self { regions: [None; N] }
    }

    pub fn map(&mut self, region: MemoryRegion) -> Result<(), NtStatus> {
        let end = region
            .base
            .checked_add(region.size)
            .ok_or(NtStatus::INVALID_PARAMETER)?;

        if N == 0
            || region.size == 0
            || region.base < USER_ADDRESS_MIN
            || region.base % PAGE_SIZE != 0
            || region.size % PAGE_SIZE != 0
            || end > USER_ADDRESS_MAX
        {
            return Err(NtStatus::INVALID_PARAMETER);
        }

        if region.protection.is_write_execute()
            || (region.kind == MemoryRegionKind::Guard
                && region.protection != MemoryProtection::NO_ACCESS)
        {
            return Err(NtStatus::INVALID_PAGE_PROTECTION);
        }

        for existing in self.regions.iter().flatten() {
            let existing_end = existing
                .end()
                .ok_or(NtStatus::INVALID_PARAMETER)?;
            if region.base < existing_end && existing.base < end {
                return Err(NtStatus::CONFLICTING_ADDRESSES);
            }
        }

        let Some(slot) = self.regions.iter_mut().find(|slot| slot.is_none()) else {
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        };

        *slot = Some(region);
        Ok(())
    }

    pub fn unmap(&mut self, base: u64) -> Result<MemoryRegion, NtStatus> {
        let Some(slot) = self
            .regions
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|region| region.base == base))
        else {
            return Err(NtStatus::NOT_FOUND);
        };

        slot.take().ok_or(NtStatus::NOT_FOUND)
    }

    pub fn region_at(&self, address: u64) -> Option<MemoryRegion> {
        self.regions
            .iter()
            .flatten()
            .copied()
            .find(|region| region.contains(address))
    }

    pub fn permits(&self, address: u64, access: MemoryAccess) -> bool {
        self.region_at(address)
            .is_some_and(|region| region.allows(access))
    }

    pub fn len(&self) -> usize {
        self.regions.iter().filter(|region| region.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = &MemoryRegion> {
        self.regions.iter().filter_map(Option::as_ref)
    }
}

impl<const N: usize> Default for AddressSpace<N> {
    fn default() -> Self {
        Self::new()
    }
}


/// Stable identifier for one Windows thread inside the Raster process host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(transparent)]
pub struct ThreadId(u64);

impl ThreadId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// State of a Raster-managed Windows thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadState {
    Created,
    Ready,
    Running,
    Blocked,
    Suspended,
    Terminated(i32),
    Failed(NtStatus),
}

impl ThreadState {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Terminated(_) | Self::Failed(_))
    }
}

/// Validated user-mode bootstrap metadata for a Windows thread.
///
/// This is a description for a future architecture-specific context builder.
/// It does not contain saved CPU registers and does not switch stacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadBootstrap {
    pub process_id: u64,
    pub thread_id: ThreadId,
    pub start_address: u64,
    pub argument: u64,
    pub stack_base: u64,
    pub stack_size: u64,
    pub stack_top: u64,
    pub teb_address: u64,
}

/// Initial general-purpose and privilege-return state for an x86-64 user thread.
///
/// This is a validated register image, not a live CPU context. The kernel must
/// write the return address at RSP, install the supplied selectors, map the
/// stack and entry point in the process page tables, and enter ring 3 through
/// a controlled IRETQ path before this thread can execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct X64UserContext {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub rsp: u64,
    pub rflags: u64,
    pub cs: u16,
    pub ss: u16,
    pub return_address: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserContextError {
    InvalidSelectors,
    InvalidEntryPoint,
    InvalidReturnAddress,
    InvalidStackMapping,
    InvalidStackAlignment,
    StackTooSmall,
    AddressOverflow,
}

impl ThreadBootstrap {
    /// Builds the initial Windows x64 thread register state.
    ///
    /// The entry argument is placed in RCX per the Windows x64 ABI. RSP points
    /// at a synthetic return address and is 8 modulo 16, as at normal function
    /// entry; the caller must reserve the 32-byte shadow/home area above it.
    /// IF and IOPL are cleared so user code cannot enable interrupts or gain
    /// direct port-I/O privileges.
    pub fn initial_x64_context<const N: usize>(
        self,
        user_code_selector: u16,
        user_data_selector: u16,
        return_address: u64,
        address_space: &AddressSpace<N>,
    ) -> Result<X64UserContext, UserContextError> {
        if user_code_selector & 3 != 3
            || user_data_selector & 3 != 3
            || user_code_selector == user_data_selector
        {
            return Err(UserContextError::InvalidSelectors);
        }
        if self.start_address < USER_ADDRESS_MIN
            || self.start_address >= USER_ADDRESS_MAX
            || !address_space.permits(self.start_address, MemoryAccess::Execute)
        {
            return Err(UserContextError::InvalidEntryPoint);
        }
        if return_address < USER_ADDRESS_MIN
            || return_address >= USER_ADDRESS_MAX
            || !address_space.permits(return_address, MemoryAccess::Execute)
        {
            return Err(UserContextError::InvalidReturnAddress);
        }
        let stack_end = self.stack_base
            .checked_add(self.stack_size)
            .ok_or(UserContextError::AddressOverflow)?;
        let stack = address_space.region_at(self.stack_base)
            .ok_or(UserContextError::InvalidStackMapping)?;
        if stack.kind != MemoryRegionKind::Stack
            || stack.base != self.stack_base
            || stack.size != self.stack_size
            || stack_end != self.stack_top
            || !stack.protection.contains(MemoryProtection::READ_WRITE)
            || stack.protection.contains(MemoryProtection::EXECUTE)
        {
            return Err(UserContextError::InvalidStackMapping);
        }
        let guard_base = self.stack_base
            .checked_sub(PAGE_SIZE)
            .ok_or(UserContextError::InvalidStackMapping)?;
        let guard = address_space.region_at(guard_base)
            .ok_or(UserContextError::InvalidStackMapping)?;
        if guard.kind != MemoryRegionKind::Guard
            || guard.base != guard_base
            || guard.end() != Some(self.stack_base)
            || guard.protection != MemoryProtection::NO_ACCESS
        {
            return Err(UserContextError::InvalidStackMapping);
        }
        if self.stack_top & 0xF != 0 {
            return Err(UserContextError::InvalidStackAlignment);
        }
        let minimum_stack = self.stack_base
            .checked_add(8 + 32)
            .ok_or(UserContextError::AddressOverflow)?;
        if self.stack_size < 40 || self.stack_top < minimum_stack {
            return Err(UserContextError::StackTooSmall);
        }
        let rsp = self.stack_top
            .checked_sub(8)
            .ok_or(UserContextError::StackTooSmall)?;
        if rsp < self.stack_base || rsp & 0xF != 8 {
            return Err(UserContextError::InvalidStackAlignment);
        }

        Ok(X64UserContext {
            rax: 0,
            rbx: 0,
            rcx: self.argument,
            rdx: 0,
            rsi: 0,
            rdi: 0,
            rbp: 0,
            r8: 0,
            r9: 0,
            r10: 0,
            r11: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
            rip: self.start_address,
            rsp,
            rflags: 0x2,
            cs: user_code_selector,
            ss: user_data_selector,
            return_address,
        })
    }
}

/// Metadata for one Raster NT thread.
///
/// The scheduler must later attach an architecture-specific saved context and
/// a kernel-owned stack before this descriptor can represent an executable task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadControlBlock {
    bootstrap: ThreadBootstrap,
    state: ThreadState,
}

impl ThreadControlBlock {
    pub const fn id(&self) -> ThreadId {
        self.bootstrap.thread_id
    }

    pub const fn process_id(&self) -> u64 {
        self.bootstrap.process_id
    }

    pub const fn bootstrap(&self) -> ThreadBootstrap {
        self.bootstrap
    }

    pub const fn state(&self) -> ThreadState {
        self.state
    }

    pub fn dispatch(&mut self) -> Result<(), NtStatus> {
        self.require_state(ThreadState::Ready)?;
        self.state = ThreadState::Running;
        Ok(())
    }

    pub fn yield_to_ready(&mut self) -> Result<(), NtStatus> {
        self.require_state(ThreadState::Running)?;
        self.state = ThreadState::Ready;
        Ok(())
    }

    pub fn block(&mut self) -> Result<(), NtStatus> {
        self.require_state(ThreadState::Running)?;
        self.state = ThreadState::Blocked;
        Ok(())
    }

    pub fn wake(&mut self) -> Result<(), NtStatus> {
        self.require_state(ThreadState::Blocked)?;
        self.state = ThreadState::Ready;
        Ok(())
    }

    pub fn suspend(&mut self) -> Result<(), NtStatus> {
        match self.state {
            ThreadState::Ready | ThreadState::Running | ThreadState::Blocked => {
                self.state = ThreadState::Suspended;
                Ok(())
            }
            _ => Err(self.invalid_transition_status()),
        }
    }

    pub fn resume(&mut self) -> Result<(), NtStatus> {
        self.require_state(ThreadState::Suspended)?;
        self.state = ThreadState::Ready;
        Ok(())
    }

    pub fn terminate(&mut self, exit_code: i32) -> Result<(), NtStatus> {
        if self.state.is_terminal() {
            return Err(NtStatus::PROCESS_IS_TERMINATING);
        }
        self.state = ThreadState::Terminated(exit_code);
        Ok(())
    }

    pub fn fail(&mut self, status: NtStatus) -> Result<(), NtStatus> {
        if self.state.is_terminal() {
            return Err(NtStatus::PROCESS_IS_TERMINATING);
        }
        if status.is_success() {
            return Err(NtStatus::INVALID_PARAMETER);
        }
        self.state = ThreadState::Failed(status);
        Ok(())
    }

    fn require_state(&self, expected: ThreadState) -> Result<(), NtStatus> {
        if self.state == expected {
            Ok(())
        } else {
            Err(self.invalid_transition_status())
        }
    }

    fn invalid_transition_status(&self) -> NtStatus {
        if self.state.is_terminal() {
            NtStatus::PROCESS_IS_TERMINATING
        } else {
            NtStatus::INVALID_DEVICE_STATE
        }
    }
}

/// Fixed-capacity thread registry with monotonically allocated thread IDs.
///
/// It validates that the process is active and that the start routine, user
/// stack, and TEB address are covered by suitable regions in the process map.
pub struct ThreadTable<const N: usize> {
    threads: [Option<ThreadControlBlock>; N],
    next_id: u64,
}

impl<const N: usize> ThreadTable<N> {
    pub const fn new() -> Self {
        Self {
            threads: [None; N],
            next_id: 1,
        }
    }

    pub fn spawn<const R: usize>(
        &mut self,
        process: &ProcessControlBlock,
        start_address: u64,
        argument: u64,
        stack_base: u64,
        teb_address: u64,
        address_space: &AddressSpace<R>,
    ) -> Result<ThreadId, NtStatus> {
        if process.state().is_terminal() {
            return Err(NtStatus::PROCESS_IS_TERMINATING);
        }
        if !matches!(process.state(), ProcessState::Ready | ProcessState::Running) {
            return Err(NtStatus::INVALID_DEVICE_STATE);
        }
        if start_address < USER_ADDRESS_MIN
            || start_address >= USER_ADDRESS_MAX
            || !address_space.permits(start_address, MemoryAccess::Execute)
        {
            return Err(NtStatus::ACCESS_DENIED);
        }

        let stack = address_space
            .region_at(stack_base)
            .ok_or(NtStatus::INVALID_PARAMETER)?;
        let stack_end = stack.end().ok_or(NtStatus::INVALID_PARAMETER)?;
        if stack.kind != MemoryRegionKind::Stack
            || stack.base != stack_base
            || stack.size < PAGE_SIZE * 2
            || !stack.protection.contains(MemoryProtection::READ_WRITE)
            || stack.protection.contains(MemoryProtection::EXECUTE)
            || !address_space.permits(stack_end - 1, MemoryAccess::Write)
        {
            return Err(NtStatus::INVALID_PAGE_PROTECTION);
        }

        // Every user stack gets a dedicated no-access guard page below it.
        let guard_base = stack
            .base
            .checked_sub(PAGE_SIZE)
            .ok_or(NtStatus::INVALID_PARAMETER)?;
        let guard = address_space
            .region_at(guard_base)
            .ok_or(NtStatus::INVALID_PAGE_PROTECTION)?;
        if guard.kind != MemoryRegionKind::Guard
            || guard.base != guard_base
            || guard.end() != Some(stack.base)
            || guard.protection != MemoryProtection::NO_ACCESS
        {
            return Err(NtStatus::INVALID_PAGE_PROTECTION);
        }

        let teb = address_space
            .region_at(teb_address)
            .ok_or(NtStatus::INVALID_PARAMETER)?;
        if teb.kind != MemoryRegionKind::ThreadEnvironment
            || teb.base != teb_address
            || teb.size < PAGE_SIZE
            || !teb.protection.contains(MemoryProtection::READ_WRITE)
            || teb.protection.contains(MemoryProtection::EXECUTE)
            || !address_space.permits(teb_address, MemoryAccess::Write)
        {
            return Err(NtStatus::INVALID_PAGE_PROTECTION);
        }

        // A live thread owns its own user stack and TEB; sharing either would
        // corrupt per-thread state when the scheduler switches between threads.
        if self.threads.iter().flatten().any(|thread| {
            thread.process_id() == process.process_id()
                && (thread.bootstrap.stack_base == stack.base
                    || thread.bootstrap.teb_address == teb_address)
        }) {
            return Err(NtStatus::CONFLICTING_ADDRESSES);
        }

        let Some(slot) = self.threads.iter_mut().find(|entry| entry.is_none()) else {
            return Err(NtStatus::INSUFFICIENT_RESOURCES);
        };
        let next_id = self
            .next_id
            .checked_add(1)
            .ok_or(NtStatus::INSUFFICIENT_RESOURCES)?;
        let thread_id = ThreadId(self.next_id);

        *slot = Some(ThreadControlBlock {
            bootstrap: ThreadBootstrap {
                process_id: process.process_id(),
                thread_id,
                start_address,
                argument,
                stack_base: stack.base,
                stack_size: stack.size,
                stack_top: stack_end & !0xF,
                teb_address,
            },
            state: ThreadState::Ready,
        });
        self.next_id = next_id;
        Ok(thread_id)
    }

    pub fn get(&self, id: ThreadId) -> Option<&ThreadControlBlock> {
        self.threads
            .iter()
            .flatten()
            .find(|thread| thread.id() == id)
    }

    pub fn get_mut(&mut self, id: ThreadId) -> Option<&mut ThreadControlBlock> {
        self.threads
            .iter_mut()
            .flatten()
            .find(|thread| thread.id() == id)
    }

    /// Terminates all non-terminal threads belonging to one process.
    pub fn terminate_process(&mut self, process_id: u64, exit_code: i32) -> usize {
        let mut terminated = 0;
        for thread in self.threads.iter_mut().flatten() {
            if thread.process_id() == process_id && !thread.state().is_terminal() {
                thread.state = ThreadState::Terminated(exit_code);
                terminated += 1;
            }
        }
        terminated
    }

    /// Removes a terminal thread descriptor; its identifier is never reused.
    pub fn reap(&mut self, id: ThreadId) -> Result<ThreadControlBlock, NtStatus> {
        let Some(slot) = self
            .threads
            .iter_mut()
            .find(|entry| entry.is_some_and(|thread| thread.id() == id))
        else {
            return Err(NtStatus::NOT_FOUND);
        };
        let thread = slot.as_ref().ok_or(NtStatus::NOT_FOUND)?;
        if !thread.state().is_terminal() {
            return Err(NtStatus::INVALID_DEVICE_STATE);
        }
        slot.take().ok_or(NtStatus::NOT_FOUND)
    }

    pub fn live_count(&self, process_id: u64) -> usize {
        self.threads
            .iter()
            .flatten()
            .filter(|thread| {
                thread.process_id() == process_id && !thread.state().is_terminal()
            })
            .count()
    }

    pub fn len(&self) -> usize {
        self.threads.iter().filter(|thread| thread.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<const N: usize> Default for ThreadTable<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread_test_space() -> AddressSpace<7> {
        let mut address_space = AddressSpace::new();
        address_space
            .map(MemoryRegion {
                base: 0x400000,
                size: 0x3000,
                protection: MemoryProtection::READ_EXECUTE,
                kind: MemoryRegionKind::Image,
            })
            .unwrap();
        address_space
            .map(MemoryRegion {
                base: 0x7FF000,
                size: PAGE_SIZE,
                protection: MemoryProtection::NO_ACCESS,
                kind: MemoryRegionKind::Guard,
            })
            .unwrap();
        address_space
            .map(MemoryRegion {
                base: 0x800000,
                size: 0x4000,
                protection: MemoryProtection::READ_WRITE,
                kind: MemoryRegionKind::Stack,
            })
            .unwrap();
        address_space
            .map(MemoryRegion {
                base: 0x804000,
                size: PAGE_SIZE,
                protection: MemoryProtection::NO_ACCESS,
                kind: MemoryRegionKind::Guard,
            })
            .unwrap();
        address_space
            .map(MemoryRegion {
                base: 0x805000,
                size: 0x4000,
                protection: MemoryProtection::READ_WRITE,
                kind: MemoryRegionKind::Stack,
            })
            .unwrap();
        address_space
            .map(MemoryRegion {
                base: 0x900000,
                size: PAGE_SIZE,
                protection: MemoryProtection::READ_WRITE,
                kind: MemoryRegionKind::ThreadEnvironment,
            })
            .unwrap();
        address_space
            .map(MemoryRegion {
                base: 0x901000,
                size: PAGE_SIZE,
                protection: MemoryProtection::READ_WRITE,
                kind: MemoryRegionKind::ThreadEnvironment,
            })
            .unwrap();
        address_space
    }

    fn ready_test_process(process_id: u64) -> ProcessControlBlock {
        let mut process =
            ProcessControlBlock::new(process_id, None, 0x400000, 0x3000, 0x401000)
                .unwrap();
        process.mark_ready().unwrap();
        process
    }

    #[test]
    fn thread_spawn_validates_executable_entry_stack_and_teb() {
        let address_space = thread_test_space();
        let process = ready_test_process(7);
        let mut threads = ThreadTable::<2>::new();

        let id = threads
            .spawn(
                &process,
                0x401000,
                0x1234,
                0x800000,
                0x900000,
                &address_space,
            )
            .unwrap();
        let thread = threads.get(id).unwrap();
        assert_eq!(thread.state(), ThreadState::Ready);
        assert_eq!(thread.process_id(), 7);
        assert_eq!(
            thread.bootstrap(),
            ThreadBootstrap {
                process_id: 7,
                thread_id: id,
                start_address: 0x401000,
                argument: 0x1234,
                stack_base: 0x800000,
                stack_size: 0x4000,
                stack_top: 0x804000,
                teb_address: 0x900000,
            }
        );

        assert_eq!(
            threads.spawn(
                &process,
                0x800000,
                0,
                0x800000,
                0x900000,
                &address_space,
            ),
            Err(NtStatus::ACCESS_DENIED)
        );
        assert_eq!(
            threads.spawn(
                &process,
                0x401000,
                0,
                0x10000,
                0x900000,
                &address_space,
            ),
            Err(NtStatus::INVALID_PARAMETER)
        );
        assert_eq!(
            threads.spawn(
                &process,
                0x401000,
                0,
                0x800000,
                0x800000,
                &address_space,
            ),
            Err(NtStatus::INVALID_PAGE_PROTECTION)
        );
        assert_eq!(
            threads.spawn(
                &process,
                0x401000,
                0,
                0x800000,
                0x901000,
                &address_space,
            ),
            Err(NtStatus::CONFLICTING_ADDRESSES)
        );
        assert_eq!(
            threads.spawn(
                &process,
                0x401000,
                0,
                0x805000,
                0x900000,
                &address_space,
            ),
            Err(NtStatus::CONFLICTING_ADDRESSES)
        );
    }

    #[test]
    fn builds_windows_x64_initial_thread_context() {
        let address_space = thread_test_space();
        let process = ready_test_process(8);
        let mut threads = ThreadTable::<1>::new();
        let id = threads.spawn(
            &process,
            0x401000,
            0x1122_3344_5566_7788,
            0x800000,
            0x900000,
            &address_space,
        ).unwrap();
        let bootstrap = threads.get(id).unwrap().bootstrap();
        let context = bootstrap.initial_x64_context(0x1B, 0x23, 0x401800, &address_space).unwrap();

        assert_eq!(context.rip, 0x401000);
        assert_eq!(context.rcx, 0x1122_3344_5566_7788);
        assert_eq!(context.rsp, 0x803FF8);
        assert_eq!(context.rsp & 0xF, 8);
        assert_eq!(context.return_address, 0x401800);
        assert_eq!(context.cs, 0x1B);
        assert_eq!(context.ss, 0x23);
        assert_eq!(context.rflags, 0x2);
        assert_eq!(context.rflags & ((1 << 9) | (3 << 12)), 0);
    }

    #[test]
    fn rejects_invalid_user_context_selectors_and_return_address() {
        let address_space = thread_test_space();
        let process = ready_test_process(10);
        let mut threads = ThreadTable::<1>::new();
        let id = threads.spawn(
            &process, 0x401000, 0, 0x800000, 0x900000, &address_space,
        ).unwrap();
        let bootstrap = threads.get(id).unwrap().bootstrap();

        assert_eq!(
            bootstrap.initial_x64_context(0x18, 0x23, 0x401800, &address_space),
            Err(UserContextError::InvalidSelectors)
        );
        assert_eq!(
            bootstrap.initial_x64_context(0x1B, 0x23, 0x80, &address_space),
            Err(UserContextError::InvalidReturnAddress)
        );
        assert_eq!(
            bootstrap.initial_x64_context(0x1B, 0x23, 0x700000, &address_space),
            Err(UserContextError::InvalidReturnAddress)
        );
    }

    #[test]
    fn thread_spawn_requires_a_guard_page_below_each_user_stack() {
        let mut address_space = thread_test_space();
        address_space.unmap(0x7FF000).unwrap();
        let process = ready_test_process(9);
        let mut threads = ThreadTable::<1>::new();

        assert_eq!(
            threads.spawn(
                &process,
                0x401000,
                0,
                0x800000,
                0x900000,
                &address_space,
            ),
            Err(NtStatus::INVALID_PAGE_PROTECTION)
        );
    }

    #[test]
    fn thread_lifecycle_and_process_termination_are_enforced() {
        let address_space = thread_test_space();
        let process = ready_test_process(11);
        let mut threads = ThreadTable::<4>::new();
        let worker = threads
            .spawn(
                &process,
                0x401000,
                0,
                0x800000,
                0x900000,
                &address_space,
            )
            .unwrap();
        let second = threads
            .spawn(
                &process,
                0x402000,
                0x55,
                0x805000,
                0x901000,
                &address_space,
            )
            .unwrap();

        let worker_thread = threads.get_mut(worker).unwrap();
        worker_thread.dispatch().unwrap();
        worker_thread.block().unwrap();
        worker_thread.wake().unwrap();
        worker_thread.suspend().unwrap();
        worker_thread.resume().unwrap();
        worker_thread.dispatch().unwrap();
        assert_eq!(worker_thread.terminate(5), Ok(()));
        assert_eq!(
            worker_thread.dispatch(),
            Err(NtStatus::PROCESS_IS_TERMINATING)
        );

        assert_eq!(threads.live_count(11), 1);
        assert_eq!(threads.terminate_process(11, 0), 1);
        assert_eq!(threads.live_count(11), 0);
        assert_eq!(
            threads.get(second).unwrap().state(),
            ThreadState::Terminated(0)
        );
        assert_eq!(threads.reap(worker).unwrap().state(), ThreadState::Terminated(5));
        assert_eq!(
            threads.reap(second).unwrap().state(),
            ThreadState::Terminated(0)
        );
        assert!(threads.is_empty());
    }

    #[test]
    fn thread_ids_are_monotonic_and_process_termination_is_scoped() {
        let first_address_space = thread_test_space();
        let second_address_space = thread_test_space();
        let first_process = ready_test_process(21);
        let second_process = ready_test_process(22);
        let mut threads = ThreadTable::<2>::new();

        let first = threads
            .spawn(
                &first_process,
                0x401000,
                0,
                0x800000,
                0x900000,
                &first_address_space,
            )
            .unwrap();
        let second = threads
            .spawn(
                &second_process,
                0x401000,
                0,
                0x800000,
                0x900000,
                &second_address_space,
            )
            .unwrap();

        assert!(second.get() > first.get());
        assert_eq!(threads.terminate_process(21, 0), 1);
        assert_eq!(threads.live_count(21), 0);
        assert_eq!(threads.live_count(22), 1);
        assert_eq!(
            threads.get(second).unwrap().state(),
            ThreadState::Ready
        );
        assert_eq!(
            threads.reap(first).unwrap().state(),
            ThreadState::Terminated(0)
        );
        assert_eq!(threads.get(first), None);
        assert!(threads.get(second).is_some());
    }

    #[test]
    fn thread_spawn_rejects_processes_that_are_not_ready_or_are_terminated() {
        let address_space = thread_test_space();
        let created =
            ProcessControlBlock::new(31, None, 0x400000, 0x3000, 0x401000).unwrap();
        let mut threads = ThreadTable::<2>::new();
        assert_eq!(
            threads.spawn(
                &created,
                0x401000,
                0,
                0x800000,
                0x900000,
                &address_space,
            ),
            Err(NtStatus::INVALID_DEVICE_STATE)
        );

        let mut terminated =
            ProcessControlBlock::new(32, None, 0x400000, 0x3000, 0x401000).unwrap();
        terminated.exit(0).unwrap();
        assert_eq!(
            threads.spawn(
                &terminated,
                0x401000,
                0,
                0x800000,
                0x900000,
                &address_space,
            ),
            Err(NtStatus::PROCESS_IS_TERMINATING)
        );
    }

    #[test]
    fn handle_table_checks_type_rights_and_generation() {
        let mut handles = HandleTable::<2>::new();
        let object = NtObjectRef::new(ObjectType::File, 7);
        let old_handle = handles
            .insert(object, AccessMask::READ.union(AccessMask::QUERY))
            .unwrap();

        assert_eq!(
            handles.lookup(old_handle, Some(ObjectType::File), AccessMask::READ),
            Ok(object)
        );
        assert_eq!(
            handles.lookup(old_handle, Some(ObjectType::Process), AccessMask::READ),
            Err(NtStatus::OBJECT_TYPE_MISMATCH)
        );
        assert_eq!(
            handles.lookup(old_handle, None, AccessMask::WRITE),
            Err(NtStatus::ACCESS_DENIED)
        );

        assert_eq!(handles.close(old_handle), Ok(object));
        let replacement = NtObjectRef::new(ObjectType::Process, 8);
        let new_handle = handles
            .insert(replacement, AccessMask::ALL)
            .unwrap();

        assert_ne!(old_handle, new_handle);
        assert_eq!(
            handles.lookup(old_handle, None, AccessMask::NONE),
            Err(NtStatus::INVALID_HANDLE)
        );
        assert_eq!(
            handles.lookup(new_handle, Some(ObjectType::Process), AccessMask::QUERY),
            Ok(replacement)
        );
    }

    #[test]
    fn handle_table_rejects_exhaustion_and_revoke_all_invalidates_handles() {
        let mut handles = HandleTable::<1>::new();
        let handle = handles
            .insert(
                NtObjectRef::new(ObjectType::Event, 1),
                AccessMask::SYNCHRONIZE,
            )
            .unwrap();

        assert_eq!(
            handles.insert(
                NtObjectRef::new(ObjectType::Event, 2),
                AccessMask::SYNCHRONIZE
            ),
            Err(NtStatus::INSUFFICIENT_RESOURCES)
        );
        assert_eq!(handles.revoke_all(), 1);
        assert!(handles.is_empty());
        assert_eq!(
            handles.lookup(handle, None, AccessMask::NONE),
            Err(NtStatus::INVALID_HANDLE)
        );
    }

    #[test]
    fn handle_generation_exhaustion_retires_the_slot_without_wrapping() {
        let mut handles = HandleTable::<1>::new();
        handles.slots[0].generation = u32::MAX;
        let handle = handles
            .insert(
                NtObjectRef::new(ObjectType::Event, 99),
                AccessMask::SYNCHRONIZE,
            )
            .unwrap();

        handles.close(handle).unwrap();
        assert_eq!(
            handles.insert(
                NtObjectRef::new(ObjectType::Event, 100),
                AccessMask::SYNCHRONIZE,
            ),
            Err(NtStatus::INSUFFICIENT_RESOURCES)
        );
        assert_eq!(
            handles.lookup(handle, None, AccessMask::NONE),
            Err(NtStatus::INVALID_HANDLE)
        );
    }

    #[test]
    fn process_lifecycle_enforces_valid_transitions_and_terminal_exit() {
        let mut process =
            ProcessControlBlock::new(1, None, 0x400000, 0x3000, 0x401000).unwrap();

        assert_eq!(process.state(), ProcessState::Created);
        process.mark_ready().unwrap();
        process.dispatch().unwrap();
        process.yield_to_ready().unwrap();
        process.suspend().unwrap();
        process.resume().unwrap();
        process.exit(23).unwrap();

        assert_eq!(process.state(), ProcessState::Exited(23));
        assert_eq!(
            process.dispatch(),
            Err(NtStatus::PROCESS_IS_TERMINATING)
        );
        assert_eq!(
            process.exit(0),
            Err(NtStatus::PROCESS_IS_TERMINATING)
        );
    }

    #[test]
    fn process_descriptor_rejects_invalid_image_ranges() {
        assert_eq!(
            ProcessControlBlock::new(0, None, 0x400000, 0x1000, 0x400000),
            Err(NtStatus::INVALID_PARAMETER)
        );
        assert_eq!(
            ProcessControlBlock::new(1, None, 0x400001, 0x1000, 0x400100),
            Err(NtStatus::INVALID_PARAMETER)
        );
        assert_eq!(
            ProcessControlBlock::new(1, None, 0x400000, 0x1000, 0x500000),
            Err(NtStatus::INVALID_PARAMETER)
        );
        assert_eq!(
            ProcessControlBlock::new(1, Some(1), 0x400000, 0x1000, 0x400100),
            Err(NtStatus::INVALID_PARAMETER)
        );
    }

    #[test]
    fn address_space_rejects_writable_executable_and_overlapping_regions() {
        let mut address_space = AddressSpace::<4>::new();
        let writable_executable = MemoryRegion {
            base: 0x10000,
            size: PAGE_SIZE,
            protection: MemoryProtection::READ_WRITE_EXECUTE,
            kind: MemoryRegionKind::Image,
        };
        assert_eq!(
            address_space.map(writable_executable),
            Err(NtStatus::INVALID_PAGE_PROTECTION)
        );

        let image = MemoryRegion {
            base: 0x10000,
            size: 0x2000,
            protection: MemoryProtection::READ_EXECUTE,
            kind: MemoryRegionKind::Image,
        };
        address_space.map(image).unwrap();

        let overlapping = MemoryRegion {
            base: 0x11000,
            size: PAGE_SIZE,
            protection: MemoryProtection::READ_WRITE,
            kind: MemoryRegionKind::Heap,
        };
        assert_eq!(
            address_space.map(overlapping),
            Err(NtStatus::CONFLICTING_ADDRESSES)
        );
    }

    #[test]
    fn address_space_checks_access_and_reserves_inaccessible_guard_pages() {
        let mut address_space = AddressSpace::<4>::new();
        address_space
            .map(MemoryRegion {
                base: 0x20000,
                size: 0x2000,
                protection: MemoryProtection::READ_WRITE,
                kind: MemoryRegionKind::Stack,
            })
            .unwrap();
        address_space
            .map(MemoryRegion {
                base: 0x1F000,
                size: PAGE_SIZE,
                protection: MemoryProtection::NO_ACCESS,
                kind: MemoryRegionKind::Guard,
            })
            .unwrap();

        assert!(address_space.permits(0x20010, MemoryAccess::Read));
        assert!(address_space.permits(0x20010, MemoryAccess::Write));
        assert!(!address_space.permits(0x20010, MemoryAccess::Execute));
        assert!(!address_space.permits(0x1F100, MemoryAccess::Read));
        assert_eq!(address_space.len(), 2);

        let removed = address_space.unmap(0x1F000).unwrap();
        assert_eq!(removed.kind, MemoryRegionKind::Guard);
        assert_eq!(address_space.unmap(0x1F000), Err(NtStatus::NOT_FOUND));
    }

    #[test]
    fn address_space_rejects_ranges_outside_user_space_and_bad_guards() {
        let mut address_space = AddressSpace::<2>::new();
        let beyond_user_space = MemoryRegion {
            base: USER_ADDRESS_MAX - PAGE_SIZE,
            size: PAGE_SIZE * 2,
            protection: MemoryProtection::READ,
            kind: MemoryRegionKind::Shared,
        };
        assert_eq!(
            address_space.map(beyond_user_space),
            Err(NtStatus::INVALID_PARAMETER)
        );

        let accessible_guard = MemoryRegion {
            base: 0x30000,
            size: PAGE_SIZE,
            protection: MemoryProtection::READ,
            kind: MemoryRegionKind::Guard,
        };
        assert_eq!(
            address_space.map(accessible_guard),
            Err(NtStatus::INVALID_PAGE_PROTECTION)
        );
    }
}


/// Major/minor version of Raster's private kernel syscall ABI (major in high 16 bits).
pub const RASTER_SYSCALL_ABI_VERSION: u64 = 0x0001_0000;
/// Required x86 RFLAGS bit that must be set in an interrupt-return frame.
const RFLAGS_RESERVED_ONE: u64 = 1 << 1;
const RFLAGS_IOPL_MASK: u64 = 3 << 12;

/// Stable Raster-internal syscall identifiers.
///
/// These are not Windows NT syscall numbers. The Rust-native ntdll compatibility
/// layer will translate supported Nt*/Rtl* requests into this private ABI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum RasterSyscallNumber {
    QueryAbiVersion = 0x0001,
    CloseObject = 0x0002,
    YieldExecution = 0x0003,
    ExitCurrentThread = 0x0004,
    QueryCurrentProcessId = 0x0005,
}

impl RasterSyscallNumber {
    pub const fn from_raw(value: u64) -> Option<Self> {
        match value {
            0x0001 => Some(Self::QueryAbiVersion),
            0x0002 => Some(Self::CloseObject),
            0x0003 => Some(Self::YieldExecution),
            0x0004 => Some(Self::ExitCurrentThread),
            0x0005 => Some(Self::QueryCurrentProcessId),
            _ => None,
        }
    }

    pub const fn raw(self) -> u64 {
        self as u64
    }
}

/// Register-independent snapshot used at the boundary between the x86_64
/// interrupt entry stub and the safe Rust syscall dispatcher.
///
/// The future entry stub must capture these values from user registers and
/// the hardware interrupt frame before calling the dispatcher. It must not
/// pass user pointers as Rust references.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct RasterSyscallFrame {
    pub number: u64,
    /// Internal ABI arguments in order: RDI, RSI, RDX, R10, R8, R9.
    pub arguments: [u64; 6],
    pub user_instruction_pointer: u64,
    pub user_stack_pointer: u64,
    pub user_flags: u64,
    pub user_code_selector: u16,
    pub user_stack_selector: u16,
    /// Reserved for ABI evolution; callers must set it to zero.
    pub reserved: u32,
}

impl RasterSyscallFrame {
    pub const fn new(
        number: u64,
        arguments: [u64; 6],
        user_instruction_pointer: u64,
        user_stack_pointer: u64,
        user_flags: u64,
        user_code_selector: u16,
        user_stack_selector: u16,
    ) -> Self {
        Self {
            number,
            arguments,
            user_instruction_pointer,
            user_stack_pointer,
            user_flags,
            user_code_selector,
            user_stack_selector,
            reserved: 0,
        }
    }

    /// Rejects frames that did not originate from a bounded CPL3 context.
    ///
    /// The stack pointer may be one-past-the-end because x86 stacks grow down
    /// and a fresh stack begins at its upper edge. Actual mappings and
    /// permissions must still be checked before copying user data or return.
    pub fn validate(&self) -> Result<(), NtStatus> {
        if self.user_code_selector & 3 != 3 || self.user_stack_selector & 3 != 3 {
            return Err(NtStatus::ACCESS_DENIED);
        }
        if self.user_instruction_pointer < USER_ADDRESS_MIN
            || self.user_instruction_pointer >= USER_ADDRESS_MAX
            || self.user_stack_pointer < USER_ADDRESS_MIN
            || self.user_stack_pointer >= USER_ADDRESS_MAX
        {
            return Err(NtStatus::INVALID_PARAMETER);
        }
        if self.user_flags & RFLAGS_RESERVED_ONE == 0
            || self.user_flags & RFLAGS_IOPL_MASK != 0
            || self.reserved != 0
        {
            return Err(NtStatus::INVALID_PARAMETER);
        }
        Ok(())
    }
}

/// Result returned by the Raster-internal syscall dispatcher.
///
/// The future entry stub places status in RAX and value in RDX after restoring
/// the user register frame. Windows-compatible NTSTATUS values are preserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct RasterSyscallReturn {
    pub status: NtStatus,
    /// Reserved for ABI evolution; always zero in version 1.0.
    pub reserved: u32,
    pub value: u64,
}

impl RasterSyscallReturn {
    pub const fn new(status: NtStatus, value: u64) -> Self {
        Self {
            status,
            reserved: 0,
            value,
        }
    }

    pub const fn failure(status: NtStatus) -> Self {
        Self::new(status, 0)
    }
}

/// A dispatcher result that tells the architecture entry stub whether it may
/// return to the interrupted user context or must switch away from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RasterSyscallDisposition {
    Return(RasterSyscallReturn),
    /// The current thread has been terminated successfully. The kernel must
    /// never IRETQ back into the terminated thread's saved user context.
    ThreadExited { exit_code: i32 },
}

/// Operations that the kernel object/process layer must provide to Raster.
///
/// Defaults deliberately return STATUS_NOT_IMPLEMENTED: registering a syscall
/// number does not pretend that its underlying kernel service already exists.
pub trait RasterSyscallServices {
    fn close_object(&mut self, _handle: NtHandle) -> NtStatus {
        NtStatus::NOT_IMPLEMENTED
    }

    fn yield_execution(&mut self) -> NtStatus {
        NtStatus::NOT_IMPLEMENTED
    }

    fn exit_current_thread(&mut self, _exit_code: i32) -> Result<(), NtStatus> {
        Err(NtStatus::NOT_IMPLEMENTED)
    }

    fn query_current_process_id(&mut self) -> Result<u64, NtStatus> {
        Err(NtStatus::NOT_IMPLEMENTED)
    }
}

/// Dispatches one validated Raster-internal syscall.
///
/// This is a safe, allocation-free router only. It does not enter ring 3,
/// capture CPU registers, switch stacks, validate user pointers, or perform
/// object operations itself; the architecture entry stub and kernel service
/// implementation must provide those functions.
pub fn dispatch_raster_syscall<S: RasterSyscallServices>(
    frame: &RasterSyscallFrame,
    services: &mut S,
) -> RasterSyscallDisposition {
    if let Err(status) = frame.validate() {
        return RasterSyscallDisposition::Return(RasterSyscallReturn::failure(status));
    }

    let Some(number) = RasterSyscallNumber::from_raw(frame.number) else {
        return RasterSyscallDisposition::Return(RasterSyscallReturn::failure(
            NtStatus::INVALID_SYSTEM_SERVICE,
        ));
    };

    match number {
        RasterSyscallNumber::QueryAbiVersion => RasterSyscallDisposition::Return(
            RasterSyscallReturn::new(NtStatus::SUCCESS, RASTER_SYSCALL_ABI_VERSION),
        ),
        RasterSyscallNumber::CloseObject => {
            let raw_handle = frame.arguments[0];
            if raw_handle == 0 {
                return RasterSyscallDisposition::Return(
                    RasterSyscallReturn::failure(NtStatus::INVALID_HANDLE),
                );
            }
            RasterSyscallDisposition::Return(RasterSyscallReturn::new(
                services.close_object(NtHandle::from_raw(raw_handle)),
                0,
            ))
        }
        RasterSyscallNumber::YieldExecution => {
            RasterSyscallDisposition::Return(RasterSyscallReturn::new(
                services.yield_execution(),
                0,
            ))
        }
        RasterSyscallNumber::ExitCurrentThread => {
            // A successful exit is explicitly non-returning: the entry stub
            // must switch away instead of restoring this user's RIP/RSP.
            let exit_code = frame.arguments[0] as u32 as i32;
            match services.exit_current_thread(exit_code) {
                Ok(()) => RasterSyscallDisposition::ThreadExited { exit_code },
                Err(status) => RasterSyscallDisposition::Return(
                    RasterSyscallReturn::failure(status),
                ),
            }
        }
        RasterSyscallNumber::QueryCurrentProcessId => {
            match services.query_current_process_id() {
                Ok(process_id) => RasterSyscallDisposition::Return(
                    RasterSyscallReturn::new(NtStatus::SUCCESS, process_id),
                ),
                Err(status) => RasterSyscallDisposition::Return(
                    RasterSyscallReturn::failure(status),
                ),
            }
        }
    }
}

#[cfg(test)]
mod syscall_abi_tests {
    use super::*;

    #[derive(Default)]
    struct MockServices {
        closed_handle: Option<NtHandle>,
        yielded: bool,
        exit_code: Option<i32>,
        process_id: u64,
        close_status: Option<NtStatus>,
        yield_status: Option<NtStatus>,
        exit_status: Option<NtStatus>,
        process_error: Option<NtStatus>,
    }

    impl RasterSyscallServices for MockServices {
        fn close_object(&mut self, handle: NtHandle) -> NtStatus {
            self.closed_handle = Some(handle);
            self.close_status.unwrap_or(NtStatus::NOT_IMPLEMENTED)
        }

        fn yield_execution(&mut self) -> NtStatus {
            self.yielded = true;
            self.yield_status.unwrap_or(NtStatus::NOT_IMPLEMENTED)
        }

        fn exit_current_thread(&mut self, exit_code: i32) -> Result<(), NtStatus> {
            self.exit_code = Some(exit_code);
            match self.exit_status {
                Some(status) if status.is_success() => Ok(()),
                Some(status) => Err(status),
                None => Err(NtStatus::NOT_IMPLEMENTED),
            }
        }

        fn query_current_process_id(&mut self) -> Result<u64, NtStatus> {
            match self.process_error {
                Some(status) => Err(status),
                None => Ok(self.process_id),
            }
        }
    }

    fn valid_frame(number: u64, arguments: [u64; 6]) -> RasterSyscallFrame {
        RasterSyscallFrame::new(
            number,
            arguments,
            0x0000_2000_0000_1000,
            0x0000_2000_0000_3000,
            RFLAGS_RESERVED_ONE,
            0x1B,
            0x23,
        )
    }

    #[test]
    fn syscall_frames_and_returns_have_stable_c_layouts() {
        assert_eq!(core::mem::size_of::<RasterSyscallFrame>(), 88);
        assert_eq!(core::mem::offset_of!(RasterSyscallFrame, number), 0);
        assert_eq!(core::mem::offset_of!(RasterSyscallFrame, arguments), 8);
        assert_eq!(core::mem::offset_of!(RasterSyscallFrame, user_instruction_pointer), 56);
        assert_eq!(core::mem::offset_of!(RasterSyscallFrame, user_stack_pointer), 64);
        assert_eq!(core::mem::offset_of!(RasterSyscallFrame, user_flags), 72);
        assert_eq!(core::mem::offset_of!(RasterSyscallFrame, user_code_selector), 80);
        assert_eq!(core::mem::offset_of!(RasterSyscallFrame, user_stack_selector), 82);
        assert_eq!(core::mem::offset_of!(RasterSyscallFrame, reserved), 84);
        assert_eq!(core::mem::size_of::<RasterSyscallReturn>(), 16);
        assert_eq!(core::mem::offset_of!(RasterSyscallReturn, value), 8);
    }

    #[test]
    fn reports_the_private_abi_version_without_a_kernel_service() {
        let mut services = MockServices::default();
        let result = dispatch_raster_syscall(
            &valid_frame(RasterSyscallNumber::QueryAbiVersion.raw(), [0; 6]),
            &mut services,
        );
        assert_eq!(
            result,
            RasterSyscallDisposition::Return(RasterSyscallReturn::new(
                NtStatus::SUCCESS,
                RASTER_SYSCALL_ABI_VERSION,
            ))
        );
    }

    #[test]
    fn closes_a_non_null_handle_through_the_kernel_service() {
        let mut services = MockServices {
            close_status: Some(NtStatus::SUCCESS),
            ..MockServices::default()
        };
        let raw_handle = 0x0001_0001_u64;
        let result = dispatch_raster_syscall(
            &valid_frame(RasterSyscallNumber::CloseObject.raw(), [raw_handle, 0, 0, 0, 0, 0]),
            &mut services,
        );
        assert_eq!(result, RasterSyscallDisposition::Return(RasterSyscallReturn::new(NtStatus::SUCCESS, 0)));
        assert_eq!(services.closed_handle, Some(NtHandle::from_raw(raw_handle)));
    }

    #[test]
    fn rejects_null_handles_before_calling_the_service() {
        let mut services = MockServices::default();
        let result = dispatch_raster_syscall(
            &valid_frame(RasterSyscallNumber::CloseObject.raw(), [0; 6]),
            &mut services,
        );
        assert_eq!(
            result,
            RasterSyscallDisposition::Return(RasterSyscallReturn::failure(NtStatus::INVALID_HANDLE))
        );
        assert_eq!(services.closed_handle, None);
    }

    #[test]
    fn dispatches_yield_and_thread_exit_with_signed_low_word() {
        let mut services = MockServices {
            yield_status: Some(NtStatus::SUCCESS),
            exit_status: Some(NtStatus::SUCCESS),
            ..MockServices::default()
        };
        let yielded = dispatch_raster_syscall(
            &valid_frame(RasterSyscallNumber::YieldExecution.raw(), [0; 6]),
            &mut services,
        );
        assert_eq!(
            yielded,
            RasterSyscallDisposition::Return(RasterSyscallReturn::new(NtStatus::SUCCESS, 0))
        );
        assert!(services.yielded);

        let exited = dispatch_raster_syscall(
            &valid_frame(
                RasterSyscallNumber::ExitCurrentThread.raw(),
                [u64::from(u32::MAX), 0, 0, 0, 0, 0],
            ),
            &mut services,
        );
        assert_eq!(
            exited,
            RasterSyscallDisposition::ThreadExited { exit_code: -1 }
        );
        assert_eq!(services.exit_code, Some(-1));
    }

    #[test]
    fn failed_thread_exit_returns_status_instead_of_suppressing_user_context() {
        let mut services = MockServices {
            exit_status: Some(NtStatus::ACCESS_DENIED),
            ..MockServices::default()
        };
        let result = dispatch_raster_syscall(
            &valid_frame(
                RasterSyscallNumber::ExitCurrentThread.raw(),
                [7, 0, 0, 0, 0, 0],
            ),
            &mut services,
        );
        assert_eq!(
            result,
            RasterSyscallDisposition::Return(RasterSyscallReturn::failure(
                NtStatus::ACCESS_DENIED
            ))
        );
        assert_eq!(services.exit_code, Some(7));
    }

    #[test]
    fn queries_process_id_and_preserves_service_failure() {
        let mut services = MockServices {
            process_id: 0x1234,
            ..MockServices::default()
        };
        let result = dispatch_raster_syscall(
            &valid_frame(RasterSyscallNumber::QueryCurrentProcessId.raw(), [0; 6]),
            &mut services,
        );
        assert_eq!(result, RasterSyscallDisposition::Return(RasterSyscallReturn::new(NtStatus::SUCCESS, 0x1234)));

        services.process_error = Some(NtStatus::ACCESS_DENIED);
        let denied = dispatch_raster_syscall(
            &valid_frame(RasterSyscallNumber::QueryCurrentProcessId.raw(), [0; 6]),
            &mut services,
        );
        assert_eq!(denied, RasterSyscallDisposition::Return(RasterSyscallReturn::failure(NtStatus::ACCESS_DENIED)));
    }

    #[test]
    fn rejects_unknown_syscall_numbers_and_missing_services() {
        let mut services = MockServices::default();
        let unknown =
            dispatch_raster_syscall(&valid_frame(u64::MAX, [0; 6]), &mut services);
        assert_eq!(
            unknown,
            RasterSyscallDisposition::Return(RasterSyscallReturn::failure(NtStatus::INVALID_SYSTEM_SERVICE))
        );

        let missing_service = dispatch_raster_syscall(
            &valid_frame(RasterSyscallNumber::YieldExecution.raw(), [0; 6]),
            &mut services,
        );
        assert_eq!(
            missing_service,
            RasterSyscallDisposition::Return(RasterSyscallReturn::failure(NtStatus::NOT_IMPLEMENTED))
        );
    }

    #[test]
    fn rejects_nonzero_reserved_fields_and_user_iopl() {
        let mut services = MockServices::default();
        let mut frame =
            valid_frame(RasterSyscallNumber::QueryAbiVersion.raw(), [0; 6]);
        frame.reserved = 1;
        assert_eq!(
            dispatch_raster_syscall(&frame, &mut services),
            RasterSyscallDisposition::Return(RasterSyscallReturn::failure(NtStatus::INVALID_PARAMETER))
        );

        let mut frame =
            valid_frame(RasterSyscallNumber::QueryAbiVersion.raw(), [0; 6]);
        frame.user_flags |= 1 << 12;
        assert_eq!(
            dispatch_raster_syscall(&frame, &mut services),
            RasterSyscallDisposition::Return(RasterSyscallReturn::failure(NtStatus::INVALID_PARAMETER))
        );
    }

    #[test]
    fn rejects_malformed_user_frames_before_dispatch() {
        let mut services = MockServices::default();
        let invalid_selector = RasterSyscallFrame::new(
            RasterSyscallNumber::QueryAbiVersion.raw(),
            [0; 6],
            0x0000_2000_0000_1000,
            0x0000_2000_0000_3000,
            RFLAGS_RESERVED_ONE,
            0x08,
            0x10,
        );
        assert_eq!(
            dispatch_raster_syscall(&invalid_selector, &mut services),
            RasterSyscallDisposition::Return(RasterSyscallReturn::failure(NtStatus::ACCESS_DENIED))
        );

        let invalid_ip = RasterSyscallFrame::new(
            RasterSyscallNumber::QueryAbiVersion.raw(),
            [0; 6],
            0xFFFF_8000_0000_0000,
            0x0000_2000_0000_3000,
            RFLAGS_RESERVED_ONE,
            0x1B,
            0x23,
        );
        assert_eq!(
            dispatch_raster_syscall(&invalid_ip, &mut services),
            RasterSyscallDisposition::Return(RasterSyscallReturn::failure(NtStatus::INVALID_PARAMETER))
        );

        let invalid_stack_top = RasterSyscallFrame::new(
            RasterSyscallNumber::QueryAbiVersion.raw(),
            [0; 6],
            0x0000_2000_0000_1000,
            USER_ADDRESS_MAX,
            RFLAGS_RESERVED_ONE,
            0x1B,
            0x23,
        );
        assert_eq!(
            dispatch_raster_syscall(&invalid_stack_top, &mut services),
            RasterSyscallDisposition::Return(RasterSyscallReturn::failure(
                NtStatus::INVALID_PARAMETER
            ))
        );

        let invalid_flags = RasterSyscallFrame::new(
            RasterSyscallNumber::QueryAbiVersion.raw(),
            [0; 6],
            0x0000_2000_0000_1000,
            0x0000_2000_0000_3000,
            0,
            0x1B,
            0x23,
        );
        assert_eq!(
            dispatch_raster_syscall(&invalid_flags, &mut services),
            RasterSyscallDisposition::Return(RasterSyscallReturn::failure(NtStatus::INVALID_PARAMETER))
        );
    }
}
