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
    pub const fn start_address(self) -> u64 {
        self.start_address
    }

    pub const fn end_address(self) -> u64 {
        self.start_address + PAGE_SIZE
    }
}

/// Errors found while validating a firmware memory map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryMapError {
    ReversedRegion,
    OverlappingRegions,
    FrameCountOverflow,
}

/// Monotonic allocator for 4-KiB frames in bootloader-approved usable regions.
///
/// It never touches physical memory or changes page tables. It only returns
/// checked physical frame addresses. Mapping, zeroing, reclaiming, and freeing
/// frames are separate kernel responsibilities.
pub struct FrameAllocator<'a> {
    regions: &'a [MemoryRegion],
    region_index: usize,
    next_frame_address: Option<u64>,
    available_frames: u64,
    allocated_frames: u64,
}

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
            available_frames,
            allocated_frames: 0,
        })
    }

    /// Returns the number of unallocated complete frames in usable regions.
    pub const fn available_frame_count(&self) -> u64 {
        self.available_frames
    }

    /// Returns the number of frames handed out by this allocator.
    pub const fn allocated_frame_count(&self) -> u64 {
        self.allocated_frames
    }

    /// Allocates the next complete 4-KiB frame, or returns None when exhausted.
    pub fn allocate(&mut self) -> Option<PhysicalFrame> {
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
    fn skips_a_region_too_close_to_the_address_limit() {
        let start = u64::MAX - (PAGE_SIZE - 2);
        let regions = [MemoryRegion::usable(start, u64::MAX)];
        let mut allocator = FrameAllocator::new(&regions).unwrap();

        assert_eq!(allocator.available_frame_count(), 0);
        assert_eq!(allocator.allocate(), None);
    }
}
