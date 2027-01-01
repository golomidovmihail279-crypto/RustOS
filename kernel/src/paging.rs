use rustos_memory_core::{
    FrameAllocator as RustOsFrameAllocator,
    PhysicalFrame as RustOsPhysicalFrame,
};
use x86_64::registers::control::Cr3;
use x86_64::structures::paging::{
    FrameAllocator as PagingFrameAllocator, Mapper, OffsetPageTable, Page, PageTable,
    PageTableFlags, PhysFrame, Size4KiB, Translate,
};
use x86_64::{PhysAddr, VirtAddr};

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
