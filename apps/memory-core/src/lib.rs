#![no_std]

/// Size of one x86_64 base page and physical frame.
pub const PAGE_SIZE: u64 = 4096;

/// Whether a physical memory region may be allocated by the kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryRegionKind {
    Usable,
    Reserved,
}

/// A half-open physical memory range [start, end).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryRegion {
    pub start: u64,
    pub end: u64,
    pub kind: MemoryRegionKind,
}

impl MemoryRegion {
    pub const fn usable(start: u64, end: u64) -> Self {
        Self { start, end, kind: MemoryRegionKind::Usable }
    }

    pub const fn reserved(start: u64, end: u64) -> Self {
        Self { start, end, kind: MemoryRegionKind::Reserved }
    }
}

/// A page-aligned physical frame returned by the allocator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicalFrame {
    start_address: u64,
}

impl PhysicalFrame {
    /// Constructs a frame handle from an aligned physical address.
    pub fn from_start_address(start_address: u64) -> Option<Self> {
        if start_address % PAGE_SIZE != 0 || start_address.checked_add(PAGE_SIZE).is_none() {
            return None;
        }
        Some(Self { start_address })
    }

    pub const fn start_address(self) -> u64 {
        self.start_address
    }

    pub const fn end_address(self) -> u64 {
        self.start_address + PAGE_SIZE
    }
}

/// Errors returned when a frame is returned to the allocator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDeallocationError {
    InvalidFrameAddress,
    FrameNotUsable,
    FrameAlreadyFree,
    RecycleListFull,
    NoOutstandingAllocations,
}

/// Errors found while validating a firmware memory map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryMapError {
    ReversedRegion,
    OverlappingRegions,
    FrameCountOverflow,
}

/// Allocator for 4-KiB frames in bootloader-approved usable regions.
///
/// It never touches physical memory or changes page tables. It returns checked
/// physical frame addresses and supports a bounded recycle list for frames that
/// have been unmapped by the kernel.
pub struct FrameAllocator<'a> {
    regions: &'a [MemoryRegion],
    region_index: usize,
    next_frame_address: Option<u64>,
    recycled_frames: [u64; MAX_RECYCLED_FRAMES],
    recycled_len: usize,
    available_frames: u64,
    allocated_frames: u64,
}

/// Maximum number of recently freed frames that can be recycled without heap use.
pub const MAX_RECYCLED_FRAMES: usize = 256;

impl<'a> FrameAllocator<'a> {
    /// Validates a memory map and prepares an allocator over its usable regions.
    ///
    /// Regions may be in any order, but non-empty regions must not overlap.
    pub fn new(regions: &'a [MemoryRegion]) -> Result<Self, MemoryMapError> {
        for region in regions {
            if region.start > region.end {
                return Err(MemoryMapError::ReversedRegion);
            }
        }

        for left in 0..regions.len() {
            let a = regions[left];
            if a.start == a.end {
                continue;
            }

            for b in regions.iter().skip(left + 1) {
                if b.start == b.end {
                    continue;
                }

                if a.start < b.end && b.start < a.end {
                    return Err(MemoryMapError::OverlappingRegions);
                }
            }
        }

        let mut available_frames = 0_u64;
        for region in regions {
            if region.kind != MemoryRegionKind::Usable {
                continue;
            }

            let Some(aligned_start) = align_up(region.start) else {
                continue;
            };
            if aligned_start >= region.end {
                continue;
            }

            let frames = (region.end - aligned_start) / PAGE_SIZE;
            available_frames = available_frames
                .checked_add(frames)
                .ok_or(MemoryMapError::FrameCountOverflow)?;
        }

        Ok(Self {
            regions,
            region_index: 0,
            next_frame_address: None,
            recycled_frames: [0; MAX_RECYCLED_FRAMES],
            recycled_len: 0,
            available_frames,
            allocated_frames: 0,
        })
    }

    /// Returns the number of unallocated complete frames in usable regions.
    pub const fn available_frame_count(&self) -> u64 {
        self.available_frames
    }

    /// Returns the number of frames currently held by callers.
    pub const fn allocated_frame_count(&self) -> u64 {
        self.allocated_frames
    }

    /// Allocates a recycled or new complete 4-KiB frame.
    pub fn allocate(&mut self) -> Option<PhysicalFrame> {
        if self.recycled_len > 0 {
            self.recycled_len -= 1;
            let address = self.recycled_frames[self.recycled_len];
            self.recycled_frames[self.recycled_len] = 0;
            self.available_frames = self.available_frames.saturating_sub(1);
            self.allocated_frames = self.allocated_frames.saturating_add(1);
            return PhysicalFrame::from_start_address(address);
        }

        while self.region_index < self.regions.len() {
            let region = self.regions[self.region_index];

            if region.kind != MemoryRegionKind::Usable || region.start == region.end {
                self.advance_region();
                continue;
            }

            let candidate = match self.next_frame_address {
                Some(address) => address,
                None => match align_up(region.start) {
                    Some(address) => address,
                    None => {
                        self.advance_region();
                        continue;
                    }
                },
            };

            let Some(frame_end) = candidate.checked_add(PAGE_SIZE) else {
                self.advance_region();
                continue;
            };

            if candidate >= region.start && frame_end <= region.end {
                self.next_frame_address = Some(frame_end);
                self.available_frames = self.available_frames.saturating_sub(1);
                self.allocated_frames = self.allocated_frames.saturating_add(1);
                return Some(PhysicalFrame { start_address: candidate });
            }

            self.advance_region();
        }

        None
    }

    /// Returns an unused frame to the bounded recycle list.
    ///
    /// # Safety
    ///
    /// The caller must guarantee that the frame was allocated by this allocator
    /// and is no longer mapped, referenced, or otherwise in use. For mapped
    /// frames, all relevant TLB entries must be invalidated before deallocation.
    pub unsafe fn deallocate(
        &mut self,
        frame: PhysicalFrame,
    ) -> Result<(), FrameDeallocationError> {
        let start = frame.start_address();
        let end = start
            .checked_add(PAGE_SIZE)
            .ok_or(FrameDeallocationError::InvalidFrameAddress)?;

        if start % PAGE_SIZE != 0 {
            return Err(FrameDeallocationError::InvalidFrameAddress);
        }

        let is_usable = self.regions.iter().any(|region| {
            region.kind == MemoryRegionKind::Usable
                && start >= region.start
                && end <= region.end
        });
        if !is_usable {
            return Err(FrameDeallocationError::FrameNotUsable);
        }

        if self.recycled_frames[..self.recycled_len].contains(&start) {
            return Err(FrameDeallocationError::FrameAlreadyFree);
        }

        if self.recycled_len == MAX_RECYCLED_FRAMES {
            return Err(FrameDeallocationError::RecycleListFull);
        }

        if self.allocated_frames == 0 {
            return Err(FrameDeallocationError::NoOutstandingAllocations);
        }

        let available = self
            .available_frames
            .checked_add(1)
            .ok_or(FrameDeallocationError::RecycleListFull)?;

        self.recycled_frames[self.recycled_len] = start;
        self.recycled_len += 1;
        self.available_frames = available;
        self.allocated_frames -= 1;
        Ok(())
    }

    fn advance_region(&mut self) {
        self.region_index += 1;
        self.next_frame_address = None;
    }
}

fn align_up(address: u64) -> Option<u64> {
    address.checked_add(PAGE_SIZE - 1).map(|value| value & !(PAGE_SIZE - 1))
}

#[cfg(test)]
mod tests {
    use super::{FrameAllocator, MemoryMapError, MemoryRegion, PAGE_SIZE};

    #[test]
    fn allocates_aligned_frames_in_order() {
        let regions = [MemoryRegion::usable(0x1000, 0x4000)];
        let mut allocator = FrameAllocator::new(&regions).unwrap();

        assert_eq!(allocator.available_frame_count(), 3);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0x1000);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0x2000);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0x3000);
        assert_eq!(allocator.allocate(), None);
        assert_eq!(allocator.available_frame_count(), 0);
        assert_eq!(allocator.allocated_frame_count(), 3);
    }

    #[test]
    fn skips_reserved_regions() {
        let regions = [
            MemoryRegion::usable(0x1000, 0x3000),
            MemoryRegion::reserved(0x3000, 0x9000),
            MemoryRegion::usable(0x9000, 0xB000),
        ];
        let mut allocator = FrameAllocator::new(&regions).unwrap();

        let frames: [u64; 4] = core::array::from_fn(|_| {
            allocator.allocate().unwrap().start_address()
        });

        assert_eq!(frames, [0x1000, 0x2000, 0x9000, 0xA000]);
    }

    #[test]
    fn aligns_unaligned_region_starts_upward() {
        let regions = [MemoryRegion::usable(0x1001, 0x3000)];
        let mut allocator = FrameAllocator::new(&regions).unwrap();

        assert_eq!(allocator.available_frame_count(), 1);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0x2000);
        assert_eq!(allocator.allocate(), None);
    }

    #[test]
    fn ignores_regions_without_a_complete_page() {
        let regions = [
            MemoryRegion::usable(0x1000, 0x2FFF),
            MemoryRegion::usable(0x4001, 0x4FFF),
        ];
        let mut allocator = FrameAllocator::new(&regions).unwrap();

        assert_eq!(allocator.available_frame_count(), 1);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0x1000);
        assert_eq!(allocator.allocate(), None);
    }

    #[test]
    fn accepts_adjacent_regions_without_overlapping_frames() {
        let regions = [
            MemoryRegion::usable(0x1000, 0x2000),
            MemoryRegion::usable(0x2000, 0x4000),
        ];
        let mut allocator = FrameAllocator::new(&regions).unwrap();

        assert_eq!(allocator.allocate().unwrap().start_address(), 0x1000);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0x2000);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0x3000);
        assert_eq!(allocator.allocate(), None);
    }

    #[test]
    fn accepts_unsorted_non_overlapping_regions() {
        let regions = [
            MemoryRegion::usable(0x9000, 0xB000),
            MemoryRegion::usable(0x1000, 0x2000),
        ];
        let mut allocator = FrameAllocator::new(&regions).unwrap();

        assert_eq!(allocator.allocate().unwrap().start_address(), 0x9000);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0xA000);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0x1000);
    }

    #[test]
    fn rejects_overlapping_usable_and_reserved_regions() {
        let regions = [
            MemoryRegion::usable(0x1000, 0x5000),
            MemoryRegion::reserved(0x3000, 0x6000),
        ];

        assert_eq!(
            FrameAllocator::new(&regions).err(),
            Some(MemoryMapError::OverlappingRegions)
        );
    }

    #[test]
    fn rejects_reversed_memory_regions() {
        let regions = [MemoryRegion::usable(0x5000, 0x1000)];

        assert_eq!(
            FrameAllocator::new(&regions).err(),
            Some(MemoryMapError::ReversedRegion)
        );
    }

    #[test]
    fn recycles_a_deallocated_frame_before_allocating_new_frames() {
        let regions = [MemoryRegion::usable(0x1000, 0x5000)];
        let mut allocator = FrameAllocator::new(&regions).unwrap();

        let first = allocator.allocate().unwrap();
        let second = allocator.allocate().unwrap();
        assert_eq!(allocator.available_frame_count(), 2);

        // SAFETY: first was allocated above and has not been mapped or reused.
        unsafe { allocator.deallocate(first).unwrap() };

        assert_eq!(allocator.available_frame_count(), 3);
        assert_eq!(allocator.allocated_frame_count(), 1);
        assert_eq!(allocator.allocate().unwrap(), first);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0x3000);
        assert_eq!(allocator.allocate().unwrap().start_address(), 0x4000);
        assert_eq!(second.start_address(), 0x2000);
    }

    #[test]
    fn rejects_a_frame_that_does_not_belong_to_a_usable_region() {
        let usable = [MemoryRegion::usable(0x1000, 0x3000)];
        let other_region = [MemoryRegion::usable(0x9000, 0xB000)];
        let mut allocator = FrameAllocator::new(&usable).unwrap();
        let mut other_allocator = FrameAllocator::new(&other_region).unwrap();
        let foreign_frame = other_allocator.allocate().unwrap();

        // SAFETY: this deliberately tests rejection of a frame from another allocator.
        assert_eq!(
            unsafe { allocator.deallocate(foreign_frame) },
            Err(super::FrameDeallocationError::FrameNotUsable)
        );
    }

    #[test]
    fn detects_a_double_free_before_a_frame_is_reused() {
        let regions = [MemoryRegion::usable(0x1000, 0x3000)];
        let mut allocator = FrameAllocator::new(&regions).unwrap();
        let frame = allocator.allocate().unwrap();

        // SAFETY: the first release is valid; the second call intentionally tests
        // the allocator's defensive duplicate-free check.
        unsafe { allocator.deallocate(frame).unwrap() };
        assert_eq!(
            unsafe { allocator.deallocate(frame) },
            Err(super::FrameDeallocationError::FrameAlreadyFree)
        );
    }

    #[test]
    fn skips_a_region_too_close_to_the_address_limit() {
        let start = u64::MAX - (PAGE_SIZE - 2);
        let regions = [MemoryRegion::usable(start, u64::MAX)];
        let mut allocator = FrameAllocator::new(&regions).unwrap();

        assert_eq!(allocator.available_frame_count(), 0);
        assert_eq!(allocator.allocate(), None);
    }
}
