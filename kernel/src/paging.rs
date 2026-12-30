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
const LOWER_CANONICAL_END: u64 = 0x0000_8000_0000_0000;
const PAGE_SIZE_BYTES: u64 = 4096;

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
    InvalidVirtualRange,
    VirtualRangeAlreadyMapped,
    VirtualRangeUnmapFailed,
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
    let physical_offset = VirtAddr::new(physical_memory_offset);

    let (level_4_frame, _) = Cr3::read();
    let level_4_virtual_address =
        physical_offset + level_4_frame.start_address().as_u64();

    // SAFETY: the bootloader maps the complete physical address space at the
    // configured offset, and CR3 contains the active level-4 table frame.
    let level_4_table =
        unsafe { &mut *level_4_virtual_address.as_mut_ptr::<PageTable>() };

    // SAFETY: the pointer above names the active level-4 table and the offset
    // is the exact physical-memory offset provided by the bootloader.
    let mut mapper = unsafe { OffsetPageTable::new(level_4_table, physical_offset) };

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
    let flush = match unsafe {
        mapper.map_to(
            probe_page,
            target_frame,
            PageTableFlags::PRESENT | PageTableFlags::WRITABLE,
            &mut adapter,
        )
    } {
        Ok(flush) => flush,
        Err(_) => {
            adapter.release_frame(target_frame)?;
            return Err(PagingError::PageMappingFailed);
        }
    };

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


/// Maps a contiguous virtual range backed by individually allocated physical frames.
///
/// The virtual range must be page-aligned, unmapped, and entirely in the lower
/// canonical half. The returned range remains mapped after this function
/// returns. The caller must retain ownership of the mapping and must not unmap
/// it while any allocator or object uses the returned virtual addresses.
pub fn map_writable_region(
    physical_memory_offset: u64,
    frame_allocator: &mut RustOsFrameAllocator<'_>,
    virtual_start: u64,
    page_count: usize,
) -> Result<(), PagingError> {
    if page_count == 0 || virtual_start == 0 || virtual_start % PAGE_SIZE_BYTES != 0 {
        return Err(PagingError::InvalidVirtualRange);
    }
    let page_count_u64 = u64::try_from(page_count)
        .map_err(|_| PagingError::InvalidVirtualRange)?;
    let length = page_count_u64
        .checked_mul(PAGE_SIZE_BYTES)
        .ok_or(PagingError::InvalidVirtualRange)?;
    let virtual_end = virtual_start
        .checked_add(length)
        .ok_or(PagingError::InvalidVirtualRange)?;
    if virtual_end > LOWER_CANONICAL_END {
        return Err(PagingError::InvalidVirtualRange);
    }

    let physical_offset = VirtAddr::new(physical_memory_offset);
    let (level_4_frame, _) = Cr3::read();
    let level_4_virtual_address =
        physical_offset + level_4_frame.start_address().as_u64();

    // SAFETY: the bootloader maps the complete physical address space at the
    // configured offset, and CR3 contains the active level-4 table frame.
    let level_4_table =
        unsafe { &mut *level_4_virtual_address.as_mut_ptr::<PageTable>() };

    // SAFETY: this is the active level-4 table and the offset is bootloader-provided.
    let mut mapper = unsafe { OffsetPageTable::new(level_4_table, physical_offset) };

    for index in 0..page_count {
        let offset = u64::try_from(index)
            .map_err(|_| PagingError::InvalidVirtualRange)?
            .checked_mul(PAGE_SIZE_BYTES)
            .ok_or(PagingError::InvalidVirtualRange)?;
        let address = virtual_start
            .checked_add(offset)
            .ok_or(PagingError::InvalidVirtualRange)?;
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
        if mapper.translate_addr(page.start_address()).is_some() {
            return Err(PagingError::VirtualRangeAlreadyMapped);
        }
    }

    let mut adapter = FrameAdapter {
        inner: frame_allocator,
    };
    let mut mapped_pages = 0usize;

    for index in 0..page_count {
        let offset = u64::try_from(index)
            .map_err(|_| PagingError::InvalidVirtualRange)?
            .checked_mul(PAGE_SIZE_BYTES)
            .ok_or(PagingError::InvalidVirtualRange)?;
        let address = virtual_start
            .checked_add(offset)
            .ok_or(PagingError::InvalidVirtualRange)?;
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));

        let target_frame = match adapter.allocate_frame() {
            Some(frame) => frame,
            None => {
                rollback_region(&mut mapper, &mut adapter, virtual_start, mapped_pages)?;
                return Err(PagingError::PhysicalFrameUnavailable);
            }
        };

        // SAFETY: all pages in the requested virtual range were verified
        // unmapped, and target_frame is a unique usable physical frame.
        let flush = match unsafe {
            mapper.map_to(
                page,
                target_frame,
                PageTableFlags::PRESENT | PageTableFlags::WRITABLE,
                &mut adapter,
            )
        } {
            Ok(flush) => flush,
            Err(_) => {
                adapter.release_frame(target_frame)?;
                rollback_region(&mut mapper, &mut adapter, virtual_start, mapped_pages)?;
                return Err(PagingError::PageMappingFailed);
            }
        };

        flush.flush();
        mapped_pages += 1;
    }

    Ok(())
}

fn rollback_region(
    mapper: &mut OffsetPageTable<'_>,
    adapter: &mut FrameAdapter<'_, '_>,
    virtual_start: u64,
    mapped_pages: usize,
) -> Result<(), PagingError> {
    for index in (0..mapped_pages).rev() {
        let offset = u64::try_from(index)
            .map_err(|_| PagingError::InvalidVirtualRange)?
            .checked_mul(PAGE_SIZE_BYTES)
            .ok_or(PagingError::InvalidVirtualRange)?;
        let address = virtual_start
            .checked_add(offset)
            .ok_or(PagingError::InvalidVirtualRange)?;
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
        let (frame, flush) = mapper
            .unmap(page)
            .map_err(|_| PagingError::VirtualRangeUnmapFailed)?;
        flush.flush();
        adapter.release_frame(frame)?;
    }
    Ok(())
}
