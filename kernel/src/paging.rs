use rustos_memory_core::{
    FrameAllocator as RustOsFrameAllocator,
    PhysicalFrame as RustOsPhysicalFrame,
};
use x86_64::registers::control::{Cr3, Cr3Flags};
use core::marker::PhantomData;
use x86_64::structures::paging::{
    FrameAllocator as PagingFrameAllocator, Mapper, OffsetPageTable, Page, PageTable,
    PageTableFlags, PhysFrame, Size4KiB, Translate,
};
use x86_64::{PhysAddr, VirtAddr};
use rustos_user_access_core::{
    UserAccess, UserAccessError, UserAddressSpaceBounds, UserPagePermissions, UserPageTable,
    UserRange, UserRangeError,
};

const PROBE_VIRTUAL_ADDRESS: u64 = 0x0000_4000_0000_0000;
const PROBE_VALUE: u64 = 0x5255_5354_4F53_5047;

/// Failures reported by the early paging self-test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PagingError {
    PhysicalMemoryMapUnavailable,
    ProbeAddressAlreadyMapped,
    PhysicalFrameUnavailable,
    InvalidPhysicalFrame,
    PageMappingFailed,
    PageTranslationFailed,
    PageReadWriteFailed,
    PageUnmappingFailed,
    FrameRecycleFailed,
    FrameReuseFailed,
    InvalidVirtualAddress,
    AddressOverflow,
    PageAlreadyMapped,
    RollbackFailed,
    NoExecuteUnsupported,
    InvalidPagePermissions,
    UserMappingUnsupported,
    RegionTooLargeToReclaim,
    AddressSpaceRootAllocationFailed,
    AddressSpaceRootMappingFailed,
    UserProbeAlreadyMapped,
    UserProbeMappingFailed,
    UserPageAddressUnaligned,
    UserPageAlreadyMapped,
    UserPageContentsTooLarge,
    UserPageMappingFailed,
    UserPagePhysicalAddressOverflow,
    UserProbeUnmappingFailed,
    AddressSpaceKernelMappingMissing,
    InvalidUserAddressRange,
}

/// Adapts the validated RustOS physical-frame source to x86_64's mapper API.
struct FrameAdapter<'a, 'b> {
    inner: &'a mut RustOsFrameAllocator<'b>,
}

// SAFETY: RustOS returns unique frames while they are allocated. A frame
// can re-enter the pool only after the caller has unmapped it, flushed the TLB,
// and satisfied the allocator's deallocation safety contract.
unsafe impl PagingFrameAllocator<Size4KiB> for FrameAdapter<'_, '_> {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        let frame = self.inner.allocate()?;
        PhysFrame::from_start_address(PhysAddr::new(frame.start_address())).ok()
    }
}

impl FrameAdapter<'_, '_> {
    /// Returns an unmapped physical frame to the RustOS recycle list.
    fn release_frame(
        &mut self,
        frame: PhysFrame<Size4KiB>,
    ) -> Result<(), PagingError> {
        let frame = RustOsPhysicalFrame::from_start_address(frame.start_address().as_u64())
            .ok_or(PagingError::InvalidPhysicalFrame)?;

        // SAFETY: callers invoke this only after removing the mapping and
        // flushing its TLB entry; the frame is no longer referenced by the mapper.
        unsafe { self.inner.deallocate(frame) }.map_err(|_| PagingError::FrameRecycleFailed)
    }
}

/// Creates the active page-table mapper and tests one dedicated kernel mapping.
///
/// The bootloader must have configured a complete physical-memory mapping.
/// The probe virtual address is deliberately fixed in the lower canonical
/// half and checked for an existing mapping before it is changed. Its frame
/// comes from the bootloader's usable-memory map and is never handed out twice.
pub fn initialize(
    physical_memory_offset: u64,
    frame_allocator: &mut RustOsFrameAllocator<'_>,
) -> Result<(), PagingError> {
    enable_no_execute()?;
    let mut mapper = active_mapper(physical_memory_offset);

    let probe_page = Page::<Size4KiB>::containing_address(VirtAddr::new(
        PROBE_VIRTUAL_ADDRESS,
    ));
    if mapper.translate_addr(probe_page.start_address()).is_some() {
        return Err(PagingError::ProbeAddressAlreadyMapped);
    }

    let target_frame = frame_allocator
        .allocate()
        .ok_or(PagingError::PhysicalFrameUnavailable)?;
    let target_frame = PhysFrame::<Size4KiB>::from_start_address(PhysAddr::new(
        target_frame.start_address(),
    ))
    .map_err(|_| PagingError::InvalidPhysicalFrame)?;

    let mut adapter = FrameAdapter {
        inner: frame_allocator,
    };

    // SAFETY: the probe virtual page was verified as unmapped, and both the
    // target frame and any intermediate table frames are unique usable frames.
    let flush = unsafe {
        mapper.map_to(
            probe_page,
            target_frame,
            PageTableFlags::PRESENT
                | PageTableFlags::WRITABLE
                | PageTableFlags::NO_EXECUTE,
            &mut adapter,
        )
    }
    .map_err(|_| PagingError::PageMappingFailed)?;

    flush.flush();

    let mapped_physical_address = mapper
        .translate_addr(probe_page.start_address())
        .ok_or(PagingError::PageTranslationFailed)?;
    if mapped_physical_address != target_frame.start_address() {
        return Err(PagingError::PageTranslationFailed);
    }

    // SAFETY: the page was newly mapped to an unused, uniquely allocated frame
    // with PRESENT | WRITABLE permissions. Volatile access verifies the mapping.
    unsafe {
        let probe_pointer = probe_page.start_address().as_mut_ptr::<u64>();
        probe_pointer.write_volatile(PROBE_VALUE);
        if probe_pointer.read_volatile() != PROBE_VALUE {
            return Err(PagingError::PageReadWriteFailed);
        }
    }

    // Remove the test mapping and flush it before making the physical frame
    // available for another allocation.
    let (unmapped_frame, flush) = mapper
        .unmap(probe_page)
        .map_err(|_| PagingError::PageUnmappingFailed)?;
    flush.flush();

    adapter.release_frame(unmapped_frame)?;

    if mapper.translate_addr(probe_page.start_address()).is_some() {
        return Err(PagingError::PageUnmappingFailed);
    }

    // The just-released frame is pushed onto the recycle list, so the next
    // allocation must return the same physical address.
    let recycled_frame = adapter
        .allocate_frame()
        .ok_or(PagingError::FrameReuseFailed)?;
    if recycled_frame.start_address() != target_frame.start_address() {
        return Err(PagingError::FrameReuseFailed);
    }

    // The verification allocation was never mapped, so it can be returned
    // immediately without any additional TLB invalidation.
    adapter.release_frame(recycled_frame)?;

    Ok(())
}




/// Read-only page-table view that reports effective x86_64 permissions.
///
/// Permission bits are accumulated from every level because a restrictive
/// PML4/PDPT/PD entry also limits access even when the leaf PTE is permissive.
struct ProcessPageTableView<'a> {
    root: &'a PageTable,
    physical_memory_offset: u64,
}

impl ProcessPageTableView<'_> {
    fn next_table(&self, physical_address: u64) -> Option<&PageTable> {
        let virtual_address = self
            .physical_memory_offset
            .checked_add(physical_address)?;
        let pointer = VirtAddr::new(virtual_address).as_ptr::<PageTable>();

        // SAFETY: every child address comes from a present entry in a page
        // table owned by this process address space. The bootloader's physical
        // memory window maps these page-table frames for the kernel lifetime.
        Some(unsafe { &*pointer })
    }
}

impl UserPageTable for ProcessPageTableView<'_> {
    fn permissions_for_page(&self, page_address: u64) -> Option<UserPagePermissions> {
        let mut user_accessible = true;
        let mut writable = true;
        let mut executable = true;

        let pml4_entry = &self.root[pml4_index(page_address)];
        let flags = pml4_entry.flags();
        if !flags.contains(PageTableFlags::PRESENT)
            || flags.contains(PageTableFlags::HUGE_PAGE)
        {
            return None;
        }
        user_accessible &= flags.contains(PageTableFlags::USER_ACCESSIBLE);
        writable &= flags.contains(PageTableFlags::WRITABLE);
        executable &= !flags.contains(PageTableFlags::NO_EXECUTE);

        let pdpt = self.next_table(pml4_entry.addr().as_u64())?;
        let pdpt_entry = &pdpt[((page_address >> 30) & 0x1FF) as usize];
        let flags = pdpt_entry.flags();
        if !flags.contains(PageTableFlags::PRESENT) {
            return None;
        }
        user_accessible &= flags.contains(PageTableFlags::USER_ACCESSIBLE);
        writable &= flags.contains(PageTableFlags::WRITABLE);
        executable &= !flags.contains(PageTableFlags::NO_EXECUTE);
        if flags.contains(PageTableFlags::HUGE_PAGE) {
            return Some(UserPagePermissions::new(
                user_accessible,
                writable,
                executable,
            ));
        }

        let pd = self.next_table(pdpt_entry.addr().as_u64())?;
        let pd_entry = &pd[((page_address >> 21) & 0x1FF) as usize];
        let flags = pd_entry.flags();
        if !flags.contains(PageTableFlags::PRESENT) {
            return None;
        }
        user_accessible &= flags.contains(PageTableFlags::USER_ACCESSIBLE);
        writable &= flags.contains(PageTableFlags::WRITABLE);
        executable &= !flags.contains(PageTableFlags::NO_EXECUTE);
        if flags.contains(PageTableFlags::HUGE_PAGE) {
            return Some(UserPagePermissions::new(
                user_accessible,
                writable,
                executable,
            ));
        }

        let pt = self.next_table(pd_entry.addr().as_u64())?;
        let pt_entry = &pt[((page_address >> 12) & 0x1FF) as usize];
        let flags = pt_entry.flags();
        if !flags.contains(PageTableFlags::PRESENT) {
            return None;
        }
        user_accessible &= flags.contains(PageTableFlags::USER_ACCESSIBLE);
        writable &= flags.contains(PageTableFlags::WRITABLE);
        executable &= !flags.contains(PageTableFlags::NO_EXECUTE);

        Some(UserPagePermissions::new(
            user_accessible,
            writable,
            executable,
        ))
    }
}

/// A separate PML4 root that shares only the supervisor kernel mappings needed
/// by the current kernel image, stack, heap, physical-memory window, and VM
/// reservations. User space occupies a different lower-half PML4 slot.
pub struct ProcessAddressSpace {
    root_frame: PhysFrame<Size4KiB>,
    user_bounds: UserAddressSpaceBounds,
    kernel_stack_address: u64,
    kernel_code_address: u64,
    kernel_heap_address: u64,
}

pub const USER_PROBE_VIRTUAL_ADDRESS: u64 = 0x0000_2000_0000_0000;
pub const RING3_PROBE_CODE_ADDRESS: u64 = USER_PROBE_VIRTUAL_ADDRESS;
pub const RING3_PROBE_GUARD_ADDRESS: u64 = USER_PROBE_VIRTUAL_ADDRESS + PAGE_SIZE;
pub const RING3_PROBE_STACK_ADDRESS: u64 = USER_PROBE_VIRTUAL_ADDRESS + PAGE_SIZE * 2;
pub const RING3_PROBE_STACK_TOP: u64 = USER_PROBE_VIRTUAL_ADDRESS + PAGE_SIZE * 3;
const KERNEL_VM_SHARED_VIRTUAL_ADDRESS: u64 = 0x0000_5000_0000_0000;

/// Keeps the previous CR3 active-state and interrupt state for restoration.
pub struct AddressSpaceActivation<'a> {
    _address_space: PhantomData<&'a ProcessAddressSpace>,
    previous_frame: PhysFrame<Size4KiB>,
    previous_flags: Cr3Flags,
    interrupts_were_enabled: bool,
}

impl Drop for AddressSpaceActivation<'_> {
    fn drop(&mut self) {
        // SAFETY: the previous root was active on entry and has not been freed.
        unsafe { Cr3::write(self.previous_frame, self.previous_flags) };
        if self.interrupts_were_enabled {
            x86_64::instructions::interrupts::enable();
        }
    }
}

impl ProcessAddressSpace {
    fn mapper(&self, physical_memory_offset: u64) -> OffsetPageTable<'static> {
        let physical_offset = VirtAddr::new(physical_memory_offset);
        let root_virtual = physical_offset + self.root_frame.start_address().as_u64();

        // SAFETY: the root frame is owned by this address space and the bootloader
        // physical-memory window is shared in every cloned kernel address space.
        let root_table = unsafe { &mut *root_virtual.as_mut_ptr::<PageTable>() };

        // SAFETY: the root table and physical-memory window live for the kernel lifetime.
        unsafe { OffsetPageTable::new(root_table, physical_offset) }
    }

    pub const fn user_probe_address(&self) -> u64 {
        USER_PROBE_VIRTUAL_ADDRESS
    }

    /// Validates an untrusted user buffer against this process's virtual bounds.
    /// This does not dereference the address or prove that its pages are mapped.
    pub fn validate_user_buffer(
        &self,
        address: u64,
        length: u64,
    ) -> Result<UserRange, UserRangeError> {
        self.user_bounds.validate_buffer(address, length)
    }

    /// Checks that the new root retains the current kernel code, stack, and heap.
    pub fn kernel_mappings_ready(&self, physical_memory_offset: u64) -> bool {
        let mut mapper = self.mapper(physical_memory_offset);
        mapper.translate_addr(VirtAddr::new(self.kernel_stack_address)).is_some()
            && mapper.translate_addr(VirtAddr::new(self.kernel_code_address)).is_some()
            && mapper.translate_addr(VirtAddr::new(self.kernel_heap_address)).is_some()
    }

    /// Validates a user buffer against every effective page-table permission.
    ///
    /// The walk checks USER, WRITABLE, and NX bits at all paging levels,
    /// including huge-page entries. It never dereferences the supplied buffer.
    /// Page-table mutation must remain serialized until any later copy finishes.
    pub fn validate_user_buffer_access(
        &self,
        physical_memory_offset: u64,
        address: u64,
        length: u64,
        access: UserAccess,
    ) -> Result<UserRange, UserAccessError> {
        let physical_offset = VirtAddr::new(physical_memory_offset);
        let root_virtual = physical_offset + self.root_frame.start_address().as_u64();

        // SAFETY: this root frame is owned by the address space and remains
        // mapped through the bootloader's physical-memory window.
        let root = unsafe { &*root_virtual.as_ptr::<PageTable>() };
        let page_table = ProcessPageTableView {
            root,
            physical_memory_offset,
        };

        rustos_user_access_core::validate_user_buffer_access(
            self.user_bounds,
            address,
            length,
            access,
            &page_table,
        )
    }

    /// Copies bytes from a mapped user buffer into a kernel-owned slice.
    ///
    /// Interrupts are disabled and this address space is active for the whole
    /// validation-and-copy sequence. This is safe only while RustOS remains
    /// single-CPU and all page-table mutations are serialized through the
    /// kernel; SMP requires address-space locks and TLB shootdown coordination.
    /// The caller must pass the actual SMAP state enabled by the kernel.
    pub fn copy_from_user(
        &self,
        physical_memory_offset: u64,
        address: u64,
        destination: &mut [u8],
        smap_enabled: bool,
    ) -> Result<(), UserAccessError> {
        if destination.is_empty() {
            return Ok(());
        }

        let length = u64::try_from(destination.len())
            .map_err(|_| UserAccessError::AddressOverflow)?;
        let _activation = self.activate();
        self.validate_user_buffer_access(
            physical_memory_offset,
            address,
            length,
            UserAccess::Read,
        )?;

        if smap_enabled {
            // SAFETY: the CPU advertised SMAP and kernel initialization enabled it.
            unsafe { core::arch::asm!("stac", options(nostack)) };
        }

        let source = address as *const u8;
        for (index, output) in destination.iter_mut().enumerate() {
            // SAFETY: every source page was validated as present, user-readable,
            // and non-W+X; interrupts are disabled so the uniprocessor kernel
            // cannot change the mapping before this bounded copy finishes.
            *output = unsafe { source.add(index).read_volatile() };
        }

        if smap_enabled {
            // SAFETY: paired with STAC above; restore supervisor access policy.
            unsafe { core::arch::asm!("clac", options(nostack)) };
        }

        Ok(())
    }

    /// Copies bytes from a kernel-owned slice into a mapped user buffer.
    ///
    /// The same single-CPU and page-table serialization constraints as
    /// copy_from_user apply. The source slice is a normal Rust reference;
    /// the destination is validated before any user page is written.
    pub fn copy_to_user(
        &self,
        physical_memory_offset: u64,
        address: u64,
        source: &[u8],
        smap_enabled: bool,
    ) -> Result<(), UserAccessError> {
        if source.is_empty() {
            return Ok(());
        }

        let length = u64::try_from(source.len())
            .map_err(|_| UserAccessError::AddressOverflow)?;
        let _activation = self.activate();
        self.validate_user_buffer_access(
            physical_memory_offset,
            address,
            length,
            UserAccess::Write,
        )?;

        if smap_enabled {
            // SAFETY: the CPU advertised SMAP and kernel initialization enabled it.
            unsafe { core::arch::asm!("stac", options(nostack)) };
        }

        let destination = address as *mut u8;
        for (index, input) in source.iter().enumerate() {
            // SAFETY: every destination page was validated as present,
            // user-writable, and non-W+X; interrupts remain disabled for the copy.
            unsafe { destination.add(index).write_volatile(*input) };
        }

        if smap_enabled {
            // SAFETY: paired with STAC above; restore supervisor access policy.
            unsafe { core::arch::asm!("clac", options(nostack)) };
        }

        Ok(())
    }

    /// Confirms shared kernel PML4 entries are supervisor-only. Lower-level
    /// entries still enforce their own permissions if a user region is added
    /// beneath a PML4 entry that also contains kernel mappings.
    pub fn kernel_mappings_supervisor_only(&self, physical_memory_offset: u64) -> bool {
        let physical_offset = VirtAddr::new(physical_memory_offset);
        let root_virtual = physical_offset + self.root_frame.start_address().as_u64();

        // SAFETY: this root frame is owned by the address space and remains mapped.
        let root = unsafe { &*root_virtual.as_ptr::<PageTable>() };
        let shared_addresses = [
            self.kernel_stack_address,
            self.kernel_code_address,
            self.kernel_heap_address,
            PROBE_VIRTUAL_ADDRESS,
            HEAP_EXTENSION_VIRTUAL_ADDRESS,
            KERNEL_VM_SHARED_VIRTUAL_ADDRESS,
        ];

        shared_addresses.iter().all(|address| {
            let entry = &root[pml4_index(*address)];
            !entry.is_unused()
                && !entry.flags().contains(PageTableFlags::USER_ACCESSIBLE)
        })
    }

    /// Confirms that this root is distinct from the currently active root.
    pub fn is_separate_from_active_root(&self) -> bool {
        Cr3::read().0 != self.root_frame
    }

    /// Maps a user-readable, executable, non-writable page and fills it with code.
    ///
    /// Bytes are copied through the kernel's physical-memory window before the
    /// user mapping is installed. The page is never simultaneously writable
    /// and executable, preserving W^X.
    pub fn map_user_executable_page(
        &self,
        physical_memory_offset: u64,
        frame_allocator: &mut RustOsFrameAllocator<'_>,
        virtual_address: u64,
        code: &[u8],
    ) -> Result<(), PagingError> {
        self.map_user_page(
            physical_memory_offset,
            frame_allocator,
            virtual_address,
            false,
            true,
            code,
        )
    }

    /// Maps a zeroed user-readable/writable, non-executable page for a stack.
    pub fn map_user_stack_page(
        &self,
        physical_memory_offset: u64,
        frame_allocator: &mut RustOsFrameAllocator<'_>,
        virtual_address: u64,
    ) -> Result<(), PagingError> {
        self.map_user_page(
            physical_memory_offset,
            frame_allocator,
            virtual_address,
            true,
            false,
            &[],
        )
    }

    fn map_user_page(
        &self,
        physical_memory_offset: u64,
        frame_allocator: &mut RustOsFrameAllocator<'_>,
        virtual_address: u64,
        writable: bool,
        executable: bool,
        contents: &[u8],
    ) -> Result<(), PagingError> {
        if virtual_address % PAGE_SIZE != 0 {
            return Err(PagingError::UserPageAddressUnaligned);
        }
        if writable && executable {
            return Err(PagingError::InvalidPagePermissions);
        }
        if contents.len() > PAGE_SIZE as usize {
            return Err(PagingError::UserPageContentsTooLarge);
        }
        self.validate_user_buffer(virtual_address, PAGE_SIZE)
            .map_err(|_| PagingError::InvalidUserAddressRange)?;

        let mut mapper = self.mapper(physical_memory_offset);
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(virtual_address));
        if mapper.translate_addr(page.start_address()).is_some() {
            return Err(PagingError::UserPageAlreadyMapped);
        }

        let frame = frame_allocator
            .allocate()
            .ok_or(PagingError::PhysicalFrameUnavailable)?;
        let target_frame =
            match PhysFrame::<Size4KiB>::from_start_address(PhysAddr::new(frame.start_address())) {
                Ok(target) => target,
                Err(_) => {
                    // SAFETY: this just-allocated frame was not mapped.
                    unsafe { frame_allocator.deallocate(frame) }
                        .map_err(|_| PagingError::FrameRecycleFailed)?;
                    return Err(PagingError::InvalidPhysicalFrame);
                }
            };

        let Some(physical_virtual_address) =
            physical_memory_offset.checked_add(target_frame.start_address().as_u64())
        else {
            // SAFETY: the target frame is not mapped yet and is still uniquely owned.
            unsafe { frame_allocator.deallocate(frame) }
                .map_err(|_| PagingError::FrameRecycleFailed)?;
            return Err(PagingError::UserPagePhysicalAddressOverflow);
        };

        // SAFETY: this frame is exclusively allocated and reachable through
        // the bootloader's complete physical-memory window.
        unsafe {
            let destination = VirtAddr::new(physical_virtual_address).as_mut_ptr::<u8>();
            core::ptr::write_bytes(destination, 0, PAGE_SIZE as usize);
            if !contents.is_empty() {
                core::ptr::copy_nonoverlapping(
                    contents.as_ptr(),
                    destination,
                    contents.len(),
                );
            }
        }

        let mut flags = PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE;
        if writable {
            flags |= PageTableFlags::WRITABLE | PageTableFlags::NO_EXECUTE;
        } else if !executable {
            flags |= PageTableFlags::NO_EXECUTE;
        }

        let mapping_result = {
            let mut adapter = FrameAdapter {
                inner: frame_allocator,
            };

            // SAFETY: the page was verified unmapped in this private address
            // space and the target frame is uniquely allocated. The flags
            // enforce either RX or RW+NX, never RWX.
            unsafe { mapper.map_to(page, target_frame, flags, &mut adapter) }
        };

        match mapping_result {
            Ok(flush) => {
                // The next CR3 load flushes non-global translations for this root.
                flush.flush();
                Ok(())
            }
            Err(_) => {
                // SAFETY: the mapping operation failed and did not install the data page.
                unsafe { frame_allocator.deallocate(frame) }
                    .map_err(|_| PagingError::FrameRecycleFailed)?;
                Err(PagingError::UserPageMappingFailed)
            }
        }
    }

    /// Maps one user-accessible, writable, NX test page in the private lower half.
    pub fn map_user_probe_page(
        &self,
        physical_memory_offset: u64,
        frame_allocator: &mut RustOsFrameAllocator<'_>,
    ) -> Result<(), PagingError> {
        self.validate_user_buffer(USER_PROBE_VIRTUAL_ADDRESS, PAGE_SIZE)
            .map_err(|_| PagingError::InvalidUserAddressRange)?;
        let mut mapper = self.mapper(physical_memory_offset);
        let page = Page::<Size4KiB>::containing_address(
            VirtAddr::new(USER_PROBE_VIRTUAL_ADDRESS),
        );
        if mapper.translate_addr(page.start_address()).is_some() {
            return Err(PagingError::UserProbeAlreadyMapped);
        }

        let frame = frame_allocator
            .allocate()
            .ok_or(PagingError::PhysicalFrameUnavailable)?;
        let target_frame =
            match PhysFrame::<Size4KiB>::from_start_address(PhysAddr::new(frame.start_address())) {
                Ok(target) => target,
                Err(_) => {
                    // SAFETY: this just-allocated frame was not mapped.
                    unsafe { frame_allocator.deallocate(frame) }
                        .map_err(|_| PagingError::FrameRecycleFailed)?;
                    return Err(PagingError::InvalidPhysicalFrame);
                }
            };

        let mapping_result = {
            let mut adapter = FrameAdapter {
                inner: frame_allocator,
            };

            // SAFETY: this address-space root is private, the target page was
            // verified unmapped, and data/table frames are exclusively allocated.
            unsafe {
                mapper.map_to(
                    page,
                    target_frame,
                    PageTableFlags::PRESENT
                        | PageTableFlags::WRITABLE
                        | PageTableFlags::USER_ACCESSIBLE
                        | PageTableFlags::NO_EXECUTE,
                    &mut adapter,
                )
            }
        };

        match mapping_result {
            Ok(flush) => {
                // The new CR3 load will flush non-global translations for this root.
                flush.flush();
                Ok(())
            }
            Err(_) => {
                // SAFETY: map_to returned an error; the data frame was not mapped.
                unsafe { frame_allocator.deallocate(frame) }
                    .map_err(|_| PagingError::FrameRecycleFailed)?;
                Err(PagingError::UserProbeMappingFailed)
            }
        }
    }

    /// Unmaps the test page and returns its data frame after a TLB flush.
    pub fn unmap_user_probe_page(
        &self,
        physical_memory_offset: u64,
        frame_allocator: &mut RustOsFrameAllocator<'_>,
    ) -> Result<(), PagingError> {
        let mut mapper = self.mapper(physical_memory_offset);
        let page = Page::<Size4KiB>::containing_address(
            VirtAddr::new(USER_PROBE_VIRTUAL_ADDRESS),
        );
        let (frame, flush) = mapper
            .unmap(page)
            .map_err(|_| PagingError::UserProbeUnmappingFailed)?;
        flush.flush();

        let mut adapter = FrameAdapter {
            inner: frame_allocator,
        };
        adapter.release_frame(frame)
    }

    /// Activates this root while interrupts are disabled and returns a guard
    /// that restores the prior CR3 and interrupt state when dropped.
    ///
    /// The kernel image, current stack, heap, and required VM ranges are shared
    /// as supervisor-only mappings. This is a single-CPU bootstrap primitive;
    /// SMP shootdowns and per-CPU address-space ownership are not implemented.
    pub fn activate(&self) -> AddressSpaceActivation<'_> {
        let interrupts_were_enabled = x86_64::instructions::interrupts::are_enabled();
        x86_64::instructions::interrupts::disable();

        let (previous_frame, previous_flags) = Cr3::read();
        // SAFETY: create_process_address_space cloned the kernel mappings needed
        // by the current execution context into this new root.
        unsafe { Cr3::write(self.root_frame, previous_flags) };

        AddressSpaceActivation {
            _address_space: PhantomData,
            previous_frame,
            previous_flags,
            interrupts_were_enabled,
        }
    }
}

/// Creates an isolated PML4 root while retaining the current kernel mappings.
///
/// All upper-half entries are shared as supervisor-only. A small explicit set
/// of lower-half PML4 entries is shared for the boot stack, kernel heap, heap
/// extension, paging probe, and kernel VM region. Other lower-half entries start
/// empty and are available for private user mappings.
pub fn create_process_address_space(
    physical_memory_offset: u64,
    frame_allocator: &mut RustOsFrameAllocator<'_>,
    kernel_heap_address: u64,
) -> Result<ProcessAddressSpace, PagingError> {
    let user_bounds = UserAddressSpaceBounds::new(
        rustos_user_access_core::MIN_USER_ADDRESS,
        rustos_user_access_core::MAX_USER_ADDRESS_EXCLUSIVE,
    )
    .map_err(|_| PagingError::InvalidUserAddressRange)?;

    let root = frame_allocator
        .allocate()
        .ok_or(PagingError::AddressSpaceRootAllocationFailed)?;
    let root_frame = match PhysFrame::<Size4KiB>::from_start_address(PhysAddr::new(root.start_address())) {
        Ok(frame) => frame,
        Err(_) => {
            // SAFETY: the newly allocated root frame was not installed in CR3.
            unsafe { frame_allocator.deallocate(root) }
                .map_err(|_| PagingError::FrameRecycleFailed)?;
            return Err(PagingError::InvalidPhysicalFrame);
        }
    };

    let stack_pointer: u64;
    // SAFETY: reading RSP has no side effects and is valid at kernel privilege level.
    unsafe {
        core::arch::asm!(
            "mov {}, rsp",
            out(reg) stack_pointer,
            options(nomem, nostack, preserves_flags),
        );
    }

    let kernel_code_address = create_process_address_space as *const () as u64;
    let shared_addresses = [
        stack_pointer,
        kernel_code_address,
        physical_memory_offset,
        kernel_heap_address,
        PROBE_VIRTUAL_ADDRESS,
        HEAP_EXTENSION_VIRTUAL_ADDRESS,
        KERNEL_VM_SHARED_VIRTUAL_ADDRESS,
    ];
    let shared_indices = shared_addresses.map(pml4_index);
    if shared_indices.contains(&pml4_index(USER_PROBE_VIRTUAL_ADDRESS)) {
        // SAFETY: the root frame is still exclusively allocated and was never
        // installed in CR3; return it to the allocator on this validation failure.
        let allocated_root = RustOsPhysicalFrame::from_start_address(
            root_frame.start_address().as_u64(),
        )
        .ok_or(PagingError::InvalidPhysicalFrame)?;
        unsafe { frame_allocator.deallocate(allocated_root) }
            .map_err(|_| PagingError::FrameRecycleFailed)?;
        return Err(PagingError::UserProbeAlreadyMapped);
    }

    let physical_offset = VirtAddr::new(physical_memory_offset);
    let root_virtual = physical_offset + root_frame.start_address().as_u64();

    let new_root_pointer = root_virtual.as_mut_ptr::<PageTable>();
    // SAFETY: the new root frame is uniquely allocated, not active, and is
    // reachable through the bootloader's complete physical-memory mapping.
    unsafe {
        core::ptr::write_bytes(
            new_root_pointer.cast::<u8>(),
            0,
            core::mem::size_of::<PageTable>(),
        );
    }
    // SAFETY: the root page was initialized above and remains exclusively owned.
    let new_root = unsafe { &mut *new_root_pointer };

    let (active_root_frame, _) = Cr3::read();
    let active_root_virtual = physical_offset + active_root_frame.start_address().as_u64();
    // SAFETY: CR3 names the active PML4 and the physical-memory mapping is active.
    let active_root = unsafe { &*active_root_virtual.as_ptr::<PageTable>() };

    for (index, (source, destination)) in
        active_root.iter().zip(new_root.iter_mut()).enumerate()
    {
        let is_shared = index >= 256 || shared_indices.contains(&index);
        if is_shared && !source.is_unused() {
            *destination = source.clone();
            destination.set_flags(
                destination.flags() & !PageTableFlags::USER_ACCESSIBLE,
            );
        }
    }

    Ok(ProcessAddressSpace {
        root_frame,
        user_bounds,
        kernel_stack_address: stack_pointer,
        kernel_code_address,
        kernel_heap_address,
    })
}

const fn pml4_index(address: u64) -> usize {
    ((address >> 39) & 0x1FF) as usize
}


/// Enables the architectural NX bit before any non-executable mappings are installed.
fn enable_no_execute() -> Result<(), PagingError> {
    use core::arch::x86_64::__cpuid;

    let max_extended_leaf = unsafe { __cpuid(0x8000_0000) }.eax;
    if max_extended_leaf < 0x8000_0001 {
        return Err(PagingError::NoExecuteUnsupported);
    }

    let features = unsafe { __cpuid(0x8000_0001) };
    if features.edx & (1 << 20) == 0 {
        return Err(PagingError::NoExecuteUnsupported);
    }

    let low: u32;
    let high: u32;
    // SAFETY: EFER is a documented x86_64 model-specific register. The feature
    // bit was checked above, and this runs during single-core early boot.
    unsafe {
        core::arch::asm!(
            "rdmsr",
            in("ecx") 0xC000_0080_u32,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        );
    }

    let efer = ((high as u64) << 32) | low as u64;
    let updated_efer = efer | (1 << 11);
    if updated_efer != efer {
        // SAFETY: only EFER.NXE is changed; all other EFER bits are preserved.
        unsafe {
            core::arch::asm!(
                "wrmsr",
                in("ecx") 0xC000_0080_u32,
                in("eax") updated_efer as u32,
                in("edx") (updated_efer >> 32) as u32,
                options(nomem, nostack, preserves_flags),
            );
        }
    }

    Ok(())
}

/// Returns whether an address is currently backed by a page-table mapping.
pub fn is_mapped(physical_memory_offset: u64, virtual_address: u64) -> bool {
    active_mapper(physical_memory_offset)
        .translate_addr(VirtAddr::new(virtual_address))
        .is_some()
}

/// Maps a kernel-owned VM region using its declared permissions.
/// User-accessible mappings are deliberately rejected until RustOS has
/// private address spaces and a safe CR3-switching implementation.
pub fn map_kernel_region(
    physical_memory_offset: u64,
    frame_allocator: &mut RustOsFrameAllocator<'_>,
    region: rustos_vm_core::Region,
) -> Result<(), PagingError> {
    let permissions = region.permissions();
    if permissions.user_accessible() {
        return Err(PagingError::UserMappingUnsupported);
    }

    let page_count = usize::try_from(region.pages())
        .map_err(|_| PagingError::RegionTooLargeToReclaim)?;
    if page_count > rustos_memory_core::MAX_RECYCLED_FRAMES {
        return Err(PagingError::RegionTooLargeToReclaim);
    }

    let mut flags = PageTableFlags::PRESENT;
    if permissions.writable() {
        flags |= PageTableFlags::WRITABLE;
    }
    if !permissions.executable() {
        flags |= PageTableFlags::NO_EXECUTE;
    }

    let mut mapper = active_mapper(physical_memory_offset);
    map_owned_pages(
        &mut mapper,
        frame_allocator,
        region.start(),
        page_count,
        flags,
    )
}

/// Unmaps a kernel-owned VM region and returns its data frames to the allocator.
pub fn unmap_kernel_region(
    physical_memory_offset: u64,
    frame_allocator: &mut RustOsFrameAllocator<'_>,
    region: rustos_vm_core::Region,
) -> Result<(), PagingError> {
    if region.permissions().user_accessible() {
        return Err(PagingError::UserMappingUnsupported);
    }

    let page_count = usize::try_from(region.pages())
        .map_err(|_| PagingError::RegionTooLargeToReclaim)?;
    if page_count > rustos_memory_core::MAX_RECYCLED_FRAMES {
        return Err(PagingError::RegionTooLargeToReclaim);
    }

    let mut mapper = active_mapper(physical_memory_offset);
    // Preflight the entire range before removing any page.
    for index in 0..page_count {
        let address = region.start() + index as u64 * PAGE_SIZE;
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
        if mapper.translate_addr(page.start_address()).is_none() {
            return Err(PagingError::PageUnmappingFailed);
        }
    }

    unmap_owned_pages(
        &mut mapper,
        frame_allocator,
        region.start(),
        page_count,
    )
}

/// Dedicated lower-half virtual range used for the boot-time heap extension.
pub const HEAP_EXTENSION_VIRTUAL_ADDRESS: u64 = 0x0000_4000_1000_0000;

const PAGE_SIZE: u64 = 4096;
const LOWER_CANONICAL_END: u64 = 0x0000_8000_0000_0000;
const HEAP_EXTENSION_PAGES: usize = crate::memory::HEAP_EXTENSION_SIZE / PAGE_SIZE as usize;

/// Constructs a mapper for the active level-4 table.
///
/// The active boot page table and the physical-memory mapping live for the
/// entire kernel lifetime. The returned mapper is short-lived and must not be
/// used concurrently with another mapper for the same table.
fn active_mapper(physical_memory_offset: u64) -> OffsetPageTable<'static> {
    let physical_offset = VirtAddr::new(physical_memory_offset);
    let (level_4_frame, _) = Cr3::read();
    let level_4_virtual_address = physical_offset + level_4_frame.start_address().as_u64();

    // SAFETY: the bootloader maps the complete physical address space at this
    // offset, and CR3 names the active level-4 page table.
    let level_4_table =
        unsafe { &mut *level_4_virtual_address.as_mut_ptr::<PageTable>() };

    // SAFETY: the active page table and its bootloader mapping outlive the kernel.
    unsafe { OffsetPageTable::new(level_4_table, physical_offset) }
}

/// Maps a 256-KiB kernel heap extension using 64 owned 4-KiB frames.
///
/// The mapping is supervisor-only and writable. Existing mappings are checked
/// before any frame is allocated. If a later mapping fails, completed pages are
/// unmapped and their data frames are returned to the physical allocator.
pub fn map_heap_extension(
    physical_memory_offset: u64,
    frame_allocator: &mut RustOsFrameAllocator<'_>,
) -> Result<u64, PagingError> {
    let mut mapper = active_mapper(physical_memory_offset);
    map_owned_pages(
        &mut mapper,
        frame_allocator,
        HEAP_EXTENSION_VIRTUAL_ADDRESS,
        HEAP_EXTENSION_PAGES,
        PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::NO_EXECUTE,
    )?;
    Ok(HEAP_EXTENSION_VIRTUAL_ADDRESS)
}

/// Removes the boot-time heap extension after it has been mapped but before
/// the heap allocator has accepted allocations from it.
pub fn unmap_heap_extension(
    physical_memory_offset: u64,
    frame_allocator: &mut RustOsFrameAllocator<'_>,
) -> Result<(), PagingError> {
    let mut mapper = active_mapper(physical_memory_offset);
    unmap_owned_pages(
        &mut mapper,
        frame_allocator,
        HEAP_EXTENSION_VIRTUAL_ADDRESS,
        HEAP_EXTENSION_PAGES,
    )
}

fn map_owned_pages(
    mapper: &mut OffsetPageTable<'_>,
    frame_allocator: &mut RustOsFrameAllocator<'_>,
    virtual_start: u64,
    page_count: usize,
    flags: PageTableFlags,
) -> Result<(), PagingError> {
    validate_virtual_range(virtual_start, page_count)?;
    if !flags.contains(PageTableFlags::PRESENT)
        || (flags.contains(PageTableFlags::WRITABLE)
            && !flags.contains(PageTableFlags::NO_EXECUTE))
    {
        return Err(PagingError::InvalidPagePermissions);
    }

    // Check the entire range first. This avoids partial changes when the
    // requested virtual range is already occupied.
    for index in 0..page_count {
        let address = virtual_start + index as u64 * PAGE_SIZE;
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
        if mapper.translate_addr(page.start_address()).is_some() {
            return Err(PagingError::PageAlreadyMapped);
        }
    }

    let mut mapped_pages = 0_usize;
    for index in 0..page_count {
        let address = virtual_start + index as u64 * PAGE_SIZE;
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));

        let Some(frame) = frame_allocator.allocate() else {
            rollback_mapped_pages(mapper, frame_allocator, virtual_start, mapped_pages)?;
            return Err(PagingError::PhysicalFrameUnavailable);
        };

        let target_frame =
            match PhysFrame::<Size4KiB>::from_start_address(PhysAddr::new(frame.start_address())) {
                Ok(target_frame) => target_frame,
                Err(_) => {
                    // SAFETY: this frame was just allocated and has not been mapped.
                    unsafe { frame_allocator.deallocate(frame) }
                        .map_err(|_| PagingError::FrameRecycleFailed)?;
                    rollback_mapped_pages(mapper, frame_allocator, virtual_start, mapped_pages)?;
                    return Err(PagingError::InvalidPhysicalFrame);
                }
            };

        let mapping_result = {
            let mut adapter = FrameAdapter {
                inner: frame_allocator,
            };

            // SAFETY: the range was checked as unmapped, the target frame is
            // uniquely allocated, and intermediate table frames come from the
            // same validated physical allocator.
            unsafe {
                mapper.map_to(
                    page,
                    target_frame,
                    flags,
                    &mut adapter,
                )
            }
        };

        match mapping_result {
            Ok(flush) => {
                flush.flush();
                mapped_pages += 1;
            }
            Err(_) => {
                // SAFETY: map_to returned an error, so the data frame was not
                // installed as a mapping and is still exclusively allocated here.
                unsafe { frame_allocator.deallocate(frame) }
                    .map_err(|_| PagingError::FrameRecycleFailed)?;
                rollback_mapped_pages(mapper, frame_allocator, virtual_start, mapped_pages)?;
                return Err(PagingError::PageMappingFailed);
            }
        }
    }

    Ok(())
}

fn rollback_mapped_pages(
    mapper: &mut OffsetPageTable<'_>,
    frame_allocator: &mut RustOsFrameAllocator<'_>,
    virtual_start: u64,
    mapped_pages: usize,
) -> Result<(), PagingError> {
    if mapped_pages == 0 {
        return Ok(());
    }

    unmap_owned_pages(mapper, frame_allocator, virtual_start, mapped_pages)
        .map_err(|_| PagingError::RollbackFailed)
}

fn unmap_owned_pages(
    mapper: &mut OffsetPageTable<'_>,
    frame_allocator: &mut RustOsFrameAllocator<'_>,
    virtual_start: u64,
    page_count: usize,
) -> Result<(), PagingError> {
    validate_virtual_range(virtual_start, page_count)?;

    for index in (0..page_count).rev() {
        let address = virtual_start + index as u64 * PAGE_SIZE;
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
        let (frame, flush) = mapper
            .unmap(page)
            .map_err(|_| PagingError::PageUnmappingFailed)?;
        flush.flush();

        let mut adapter = FrameAdapter {
            inner: frame_allocator,
        };
        adapter.release_frame(frame)?;
    }

    Ok(())
}

fn validate_virtual_range(
    virtual_start: u64,
    page_count: usize,
) -> Result<(), PagingError> {
    if page_count == 0 || virtual_start == 0 || virtual_start % PAGE_SIZE != 0 {
        return Err(PagingError::InvalidVirtualAddress);
    }

    let byte_length = (page_count as u64)
        .checked_mul(PAGE_SIZE)
        .ok_or(PagingError::AddressOverflow)?;
    let end = virtual_start
        .checked_add(byte_length)
        .ok_or(PagingError::AddressOverflow)?;

    if virtual_start >= LOWER_CANONICAL_END || end > LOWER_CANONICAL_END {
        return Err(PagingError::InvalidVirtualAddress);
    }

    Ok(())
}
