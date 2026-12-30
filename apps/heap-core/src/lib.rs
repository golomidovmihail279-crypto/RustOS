#![no_std]

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::mem::{align_of, size_of};
use core::ptr::{self, null_mut};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

#[repr(align(4096))]
pub struct HeapStorage<const N: usize> {
    bytes: UnsafeCell<[u8; N]>,
    claimed: AtomicBool,
}

impl<const N: usize> HeapStorage<N> {
    pub const fn new() -> Self {
        Self {
            bytes: UnsafeCell::new([0; N]),
            claimed: AtomicBool::new(false),
        }
    }
}

// SAFETY: HeapStorage exposes no references to its backing bytes. The paired
// FreeListAllocator serializes every access with its internal lock.
unsafe impl<const N: usize> Sync for HeapStorage<N> {}

impl<const N: usize> Default for HeapStorage<N> {
    fn default() -> Self {
        Self::new()
    }
}

struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

#[derive(Clone, Copy)]
struct MemoryRange {
    start: usize,
    end: usize,
}

impl MemoryRange {
    const EMPTY: Self = Self { start: 0, end: 0 };

    fn contains(self, start: usize, end: usize) -> bool {
        start >= self.start && end <= self.end && start <= end
    }

    fn overlaps(self, start: usize, end: usize) -> bool {
        start < self.end && self.start < end
    }
}

pub const MAX_ADDITIONAL_REGIONS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeapRegionError {
    NotInitialized,
    NullAddress,
    MisalignedAddress,
    InvalidSize,
    AddressOverflow,
    OverlapsExistingRegion,
    TooManyRegions,
}

#[derive(Clone, Copy)]
struct AllocationHeader {
    block_start: usize,
    block_size: usize,
}

struct LockGuard<'a> {
    locked: &'a AtomicBool,
}

impl Drop for LockGuard<'_> {
    fn drop(&mut self) {
        self.locked.store(false, Ordering::Release);
    }
}

/// A first-fit free-list allocator that splits allocations and coalesces frees.
///
/// The backing storage must live for the entire lifetime of this allocator.
/// Interrupt handlers must not allocate: on this single-core kernel, an
/// interrupt that tried to allocate while interrupted code held the lock would
/// deadlock. Current IRQ handlers do not allocate.
pub struct FreeListAllocator<const N: usize> {
    storage: &'static HeapStorage<N>,
    head: AtomicPtr<FreeBlock>,
    initialized: AtomicBool,
    locked: AtomicBool,
    allocated_bytes: AtomicUsize,
    allocation_count: AtomicUsize,
    extra_regions: UnsafeCell<[MemoryRange; MAX_ADDITIONAL_REGIONS]>,
    extra_region_count: UnsafeCell<usize>,
    total_capacity: AtomicUsize,
}

// SAFETY: extra_regions and extra_region_count are accessed only while the
// allocator lock is held. The lock also serializes all free-list mutations.
unsafe impl<const N: usize> Sync for FreeListAllocator<N> {}

impl<const N: usize> FreeListAllocator<N> {
    pub const fn new(storage: &'static HeapStorage<N>) -> Self {
        Self {
            storage,
            head: AtomicPtr::new(null_mut()),
            initialized: AtomicBool::new(false),
            locked: AtomicBool::new(false),
            allocated_bytes: AtomicUsize::new(0),
            allocation_count: AtomicUsize::new(0),
            extra_regions: UnsafeCell::new([MemoryRange::EMPTY; MAX_ADDITIONAL_REGIONS]),
            extra_region_count: UnsafeCell::new(0),
            total_capacity: AtomicUsize::new(N),
        }
    }

    /// Capacity of the initial static heap region.
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Total capacity across the initial and additional mapped regions.
    pub fn total_capacity(&self) -> usize {
        self.total_capacity.load(Ordering::Relaxed)
    }

    /// Number of additional mapped regions owned by this allocator.
    pub fn additional_region_count(&self) -> usize {
        let _guard = self.acquire();
        // SAFETY: region metadata is protected by the allocator lock.
        unsafe { *self.extra_region_count.get() }
    }

    /// Adds a separate, writable, contiguous memory range to this heap.
    ///
    /// The range is inserted into the same first-fit free list and is eligible
    /// for allocation immediately. Memory obtained from physical frames must
    /// already be mapped into a stable, writable virtual address range.
    ///
    /// # Safety
    ///
    /// The full range must remain valid, writable, exclusively owned heap
    /// memory for the lifetime of this allocator. It must not overlap any
    /// existing heap region, kernel object, stack, or live allocation. The
    /// caller must keep the mapping active until every allocation from this
    /// region has been freed. This allocator has no region-removal operation.
    /// Interrupt handlers must not call this method.
    pub unsafe fn add_region(
        &self,
        memory: *mut u8,
        size: usize,
    ) -> Result<(), HeapRegionError> {
        let _guard = self.acquire();

        // SAFETY: initialization and region insertion are serialized by lock.
        unsafe { self.initialize_locked() };
        if !self.initialized.load(Ordering::Acquire) {
            return Err(HeapRegionError::NotInitialized);
        }
        if memory.is_null() {
            return Err(HeapRegionError::NullAddress);
        }

        let start = memory as usize;
        let alignment = align_of::<FreeBlock>();
        if start % alignment != 0 {
            return Err(HeapRegionError::MisalignedAddress);
        }
        if size < size_of::<FreeBlock>() || size % alignment != 0 {
            return Err(HeapRegionError::InvalidSize);
        }
        let end = start.checked_add(size).ok_or(HeapRegionError::AddressOverflow)?;
        let new_total_capacity = self
            .total_capacity
            .load(Ordering::Relaxed)
            .checked_add(size)
            .ok_or(HeapRegionError::AddressOverflow)?;

        let primary_start = self.storage.bytes.get() as *mut u8 as usize;
        let primary_end = primary_start
            .checked_add(N)
            .ok_or(HeapRegionError::AddressOverflow)?;
        if start < primary_end && primary_start < end {
            return Err(HeapRegionError::OverlapsExistingRegion);
        }

        // SAFETY: both metadata cells are protected by the allocator lock.
        let extra_count = unsafe { *self.extra_region_count.get() };
        let extra_regions = unsafe { &*self.extra_regions.get() };
        for region in extra_regions.iter().take(extra_count) {
            if region.overlaps(start, end) {
                return Err(HeapRegionError::OverlapsExistingRegion);
            }
        }
        if extra_count == MAX_ADDITIONAL_REGIONS {
            return Err(HeapRegionError::TooManyRegions);
        }

        let mut previous: *mut FreeBlock = null_mut();
        let mut current = self.head.load(Ordering::Relaxed);
        while !current.is_null() && (current as usize) < start {
            previous = current;
            // SAFETY: current is a valid free-list node under the allocator lock.
            current = unsafe { (*current).next };
        }

        let node = start as *mut FreeBlock;
        // SAFETY: caller guarantees the mapped range is exclusively owned,
        // sufficiently aligned, and large enough for a FreeBlock header.
        unsafe { ptr::write(node, FreeBlock { size, next: current }) };

        if previous.is_null() {
            self.head.store(node, Ordering::Relaxed);
        } else {
            // SAFETY: previous is the predecessor in the sorted free list.
            unsafe { (*previous).next = node };
        }

        if !current.is_null() && end == current as usize {
            // SAFETY: both nodes cover adjacent, non-overlapping free ranges.
            unsafe {
                (*node).size = (*node).size.saturating_add((*current).size);
                (*node).next = (*current).next;
            }
        }

        if !previous.is_null() {
            let previous_end = unsafe {
                (previous as usize).saturating_add((*previous).size)
            };
            if previous_end == start {
                // SAFETY: previous and node are adjacent free ranges.
                unsafe {
                    (*previous).size = (*previous).size.saturating_add((*node).size);
                    (*previous).next = (*node).next;
                }
            }
        }

        // SAFETY: metadata remains protected by the allocator lock.
        unsafe {
            (*self.extra_regions.get())[extra_count] = MemoryRange { start, end };
            *self.extra_region_count.get() = extra_count + 1;
        }
        self.total_capacity.store(new_total_capacity, Ordering::Relaxed);
        Ok(())
    }

    /// Total heap bytes held by live allocations, including metadata/padding.
    pub fn used(&self) -> usize {
        self.allocated_bytes.load(Ordering::Relaxed)
    }

    pub fn allocation_count(&self) -> usize {
        self.allocation_count.load(Ordering::Relaxed)
    }

    fn acquire(&self) -> LockGuard<'_> {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        LockGuard { locked: &self.locked }
    }

    unsafe fn initialize_locked(&self) {
        if self.initialized.load(Ordering::Relaxed) {
            return;
        }

        if N < size_of::<FreeBlock>() {
            return;
        }

        // A storage region can have exactly one allocator/list owner. Multiple
        // handles would otherwise maintain independent heads over the same
        // memory and could hand out overlapping allocations.
        if self.storage.claimed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        let start = self.storage.bytes.get().cast::<u8>();
        let first = start.cast::<FreeBlock>();

        // SAFETY: storage is 4096-byte aligned and N covers one FreeBlock.
        unsafe {
            ptr::write(
                first,
                FreeBlock {
                    size: N,
                    next: null_mut(),
                },
            );
        }
        self.head.store(first, Ordering::Release);
        self.initialized.store(true, Ordering::Release);
    }

    unsafe fn allocate_locked(&self, layout: Layout) -> *mut u8 {
        if !self.initialized.load(Ordering::Relaxed) {
            return null_mut();
        }

        let mut previous: *mut FreeBlock = null_mut();
        let mut current = self.head.load(Ordering::Relaxed);
        let payload_size = layout.size().max(1);
        let required_alignment = layout.align().max(align_of::<AllocationHeader>());
        let minimum_prefix = size_of::<FreeBlock>().saturating_add(size_of::<AllocationHeader>());

        while !current.is_null() {
            // SAFETY: list nodes are initialized heap blocks; the list is
            // exclusively accessed while the allocator lock is held.
            let (block_start, block_size, next) = unsafe {
                (current as usize, (*current).size, (*current).next)
            };

            let Some(block_end) = block_start.checked_add(block_size) else {
                previous = current;
                current = next;
                continue;
            };
            let Some(minimum_user_address) = block_start.checked_add(minimum_prefix) else {
                previous = current;
                current = next;
                continue;
            };
            let Some(user_address) = align_up(minimum_user_address, required_alignment) else {
                previous = current;
                current = next;
                continue;
            };
            let Some(header_address) = user_address.checked_sub(size_of::<AllocationHeader>()) else {
                previous = current;
                current = next;
                continue;
            };
            let Some(data_end) = user_address.checked_add(payload_size) else {
                previous = current;
                current = next;
                continue;
            };
            let Some(used_end) = align_up(data_end, align_of::<FreeBlock>()) else {
                previous = current;
                current = next;
                continue;
            };

            if used_end > block_end {
                previous = current;
                current = next;
                continue;
            }

            let prefix_size = header_address.saturating_sub(block_start);
            let keep_prefix = prefix_size >= size_of::<FreeBlock>();
            let allocation_start = if keep_prefix { header_address } else { block_start };

            let suffix_size = block_end - used_end;
            let keep_suffix = suffix_size >= size_of::<FreeBlock>();
            let allocation_end = if keep_suffix { used_end } else { block_end };

            let suffix = if keep_suffix {
                let suffix_ptr = used_end as *mut FreeBlock;
                // SAFETY: used_end is FreeBlock-aligned and the suffix covers
                // at least one full FreeBlock within the original free range.
                unsafe {
                    ptr::write(
                        suffix_ptr,
                        FreeBlock {
                            size: suffix_size,
                            next,
                        },
                    );
                }
                suffix_ptr
            } else {
                next
            };

            if keep_prefix {
                // SAFETY: the prefix remains a valid free node before the
                // allocation header and contains enough bytes for FreeBlock.
                unsafe {
                    (*current).size = prefix_size;
                    (*current).next = suffix;
                }
            } else if previous.is_null() {
                self.head.store(suffix, Ordering::Relaxed);
            } else {
                // SAFETY: previous is a live list node under the same lock.
                unsafe {
                    (*previous).next = suffix;
                }
            }

            let block_size = allocation_end - allocation_start;
            let header = header_address as *mut AllocationHeader;
            // SAFETY: header_address is aligned, lies inside this allocation,
            // and does not overlap a preserved prefix FreeBlock.
            unsafe {
                ptr::write(
                    header,
                    AllocationHeader {
                        block_start: allocation_start,
                        block_size,
                    },
                );
            }

            self.allocated_bytes.fetch_add(block_size, Ordering::Relaxed);
            self.allocation_count.fetch_add(1, Ordering::Relaxed);
            return user_address as *mut u8;
        }

        null_mut()
    }

    /// Must be called while the allocator lock is held.
    ///
    /// Adjacent registered regions are treated as one continuous range because
    /// free blocks may be coalesced across their boundary.
    fn is_managed_range(&self, start: usize, end: usize) -> bool {
        if start > end {
            return false;
        }
        let primary_start = self.storage.bytes.get() as *mut u8 as usize;
        let Some(primary_end) = primary_start.checked_add(N) else {
            return false;
        };

        // Walk contiguous ownership coverage from start to end. Extra regions
        // are non-overlapping but may be registered in arbitrary address order.
        let mut cursor = start;
        while cursor < end {
            let mut covered_until = 0usize;
            if cursor >= primary_start && cursor < primary_end {
                covered_until = primary_end;
            }

            // SAFETY: region metadata is protected by the allocator lock.
            unsafe {
                let count = *self.extra_region_count.get();
                for region in (&*self.extra_regions.get()).iter().take(count) {
                    if cursor >= region.start && cursor < region.end {
                        covered_until = covered_until.max(region.end);
                    }
                }
            }

            if covered_until == 0 {
                return false;
            }
            cursor = covered_until.min(end);
        }
        true
    }

    unsafe fn deallocate_locked(&self, pointer: *mut u8, layout: Layout) {
        if pointer.is_null() || !self.initialized.load(Ordering::Relaxed) {
            return;
        }

        let pointer_address = pointer as usize;
        let Some(header_address) = pointer_address.checked_sub(size_of::<AllocationHeader>()) else {
            return;
        };
        if !self.is_managed_range(header_address, pointer_address) {
            return;
        }

        // SAFETY: GlobalAlloc's caller must pass a live pointer returned by this
        // allocator and must not deallocate it twice.
        let header = unsafe { ptr::read(header_address as *const AllocationHeader) };
        let block_start = header.block_start;
        let block_size = header.block_size;

        let Some(block_end) = block_start.checked_add(block_size) else {
            return;
        };
        let Some(payload_end) = pointer_address.checked_add(layout.size().max(1)) else {
            return;
        };

        if block_start % align_of::<FreeBlock>() != 0
            || block_size < size_of::<FreeBlock>()
            || !self.is_managed_range(block_start, block_end)
            || header_address < block_start
            || payload_end > block_end
        {
            return;
        }

        let mut previous: *mut FreeBlock = null_mut();
        let mut current = self.head.load(Ordering::Relaxed);

        while !current.is_null() && (current as usize) < block_start {
            previous = current;
            // SAFETY: current is a valid free-list node under the allocator lock.
            current = unsafe { (*current).next };
        }

        if !previous.is_null() {
            // SAFETY: previous points to a valid free-list node.
            let previous_end = unsafe { (previous as usize).checked_add((*previous).size) };
            if previous_end.is_none_or(|end| end > block_start) {
                return;
            }
        }

        if !current.is_null() && block_end > current as usize {
            return;
        }

        let node = block_start as *mut FreeBlock;
        // SAFETY: this allocation is being returned; overlap checks prevent
        // reinserting a range already present in the free list.
        unsafe {
            ptr::write(
                node,
                FreeBlock {
                    size: block_size,
                    next: current,
                },
            );
        }

        if previous.is_null() {
            self.head.store(node, Ordering::Relaxed);
        } else {
            // SAFETY: previous is the predecessor in the sorted free list.
            unsafe {
                (*previous).next = node;
            }
        }

        if !current.is_null() && block_end == current as usize {
            // SAFETY: node and current are adjacent, non-overlapping free blocks.
            unsafe {
                (*node).size = (*node).size.saturating_add((*current).size);
                (*node).next = (*current).next;
            }
        }

        if !previous.is_null() {
            // SAFETY: previous remains the predecessor after insertion.
            let previous_end = unsafe {
                (previous as usize).saturating_add((*previous).size)
            };
            if previous_end == block_start {
                // SAFETY: the two free blocks are exactly adjacent.
                unsafe {
                    (*previous).size = (*previous).size.saturating_add((*node).size);
                    (*previous).next = (*node).next;
                }
            }
        }

        self.allocated_bytes.fetch_sub(block_size, Ordering::Relaxed);
        self.allocation_count.fetch_sub(1, Ordering::Relaxed);
    }
}

unsafe impl<const N: usize> GlobalAlloc for FreeListAllocator<N> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _guard = self.acquire();

        // SAFETY: initialization and list changes are protected by this lock.
        unsafe {
            self.initialize_locked();
            self.allocate_locked(layout)
        }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        let _guard = self.acquire();

        // SAFETY: GlobalAlloc requires a live allocation and matching layout.
        unsafe {
            self.deallocate_locked(pointer, layout);
        }
    }
}

fn align_up(value: usize, alignment: usize) -> Option<usize> {
    debug_assert!(alignment.is_power_of_two());
    value
        .checked_add(alignment.saturating_sub(1))
        .map(|aligned| aligned & !alignment.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::{FreeListAllocator, HeapRegionError, HeapStorage};
    use core::ptr::null_mut;
    use core::alloc::{GlobalAlloc, Layout};
    use std::vec::Vec;

    #[test]
    fn allocates_and_releases_memory() {
        static STORAGE: HeapStorage<{ 16 * 1024 }> = HeapStorage::new();
        static ALLOCATOR: FreeListAllocator<{ 16 * 1024 }> = FreeListAllocator::new(&STORAGE);

        let layout = Layout::from_size_align(128, 8).unwrap();
        let pointer = unsafe { ALLOCATOR.alloc(layout) };
        assert!(!pointer.is_null());
        assert_eq!(ALLOCATOR.allocation_count(), 1);
        assert!(ALLOCATOR.used() > layout.size());

        unsafe { ALLOCATOR.dealloc(pointer, layout) };
        assert_eq!(ALLOCATOR.allocation_count(), 0);
        assert_eq!(ALLOCATOR.used(), 0);
    }

    #[test]
    fn respects_large_alignment() {
        static STORAGE: HeapStorage<{ 16 * 1024 }> = HeapStorage::new();
        static ALLOCATOR: FreeListAllocator<{ 16 * 1024 }> = FreeListAllocator::new(&STORAGE);

        let layout = Layout::from_size_align(64, 4096).unwrap();
        let pointer = unsafe { ALLOCATOR.alloc(layout) };
        assert!(!pointer.is_null());
        assert_eq!((pointer as usize) % 4096, 0);

        unsafe { ALLOCATOR.dealloc(pointer, layout) };
        assert_eq!(ALLOCATOR.used(), 0);
    }

    #[test]
    fn coalesces_adjacent_freed_blocks() {
        static STORAGE: HeapStorage<{ 16 * 1024 }> = HeapStorage::new();
        static ALLOCATOR: FreeListAllocator<{ 16 * 1024 }> = FreeListAllocator::new(&STORAGE);

        let small = Layout::from_size_align(256, 8).unwrap();
        let first = unsafe { ALLOCATOR.alloc(small) };
        let second = unsafe { ALLOCATOR.alloc(small) };
        let third = unsafe { ALLOCATOR.alloc(small) };

        assert!(!first.is_null() && !second.is_null() && !third.is_null());

        unsafe {
            ALLOCATOR.dealloc(first, small);
            ALLOCATOR.dealloc(second, small);
        }

        let combined = Layout::from_size_align(512, 8).unwrap();
        let merged = unsafe { ALLOCATOR.alloc(combined) };
        assert!(!merged.is_null());

        unsafe {
            ALLOCATOR.dealloc(merged, combined);
            ALLOCATOR.dealloc(third, small);
        }
        assert_eq!(ALLOCATOR.allocation_count(), 0);
        assert_eq!(ALLOCATOR.used(), 0);
    }

    #[test]
    fn returns_null_when_heap_is_exhausted_and_recovers_after_free() {
        static STORAGE: HeapStorage<4096> = HeapStorage::new();
        static ALLOCATOR: FreeListAllocator<4096> = FreeListAllocator::new(&STORAGE);

        let layout = Layout::from_size_align(256, 8).unwrap();
        let mut pointers = Vec::new();

        loop {
            let pointer = unsafe { ALLOCATOR.alloc(layout) };
            if pointer.is_null() {
                break;
            }
            pointers.push(pointer);
        }

        assert!(!pointers.is_empty());
        for pointer in pointers.drain(..) {
            unsafe { ALLOCATOR.dealloc(pointer, layout) };
        }

        let recovered = unsafe { ALLOCATOR.alloc(layout) };
        assert!(!recovered.is_null());
        unsafe { ALLOCATOR.dealloc(recovered, layout) };
        assert_eq!(ALLOCATOR.allocation_count(), 0);
    }

    #[test]
    fn refuses_a_second_allocator_for_the_same_storage() {
        static STORAGE: HeapStorage<4096> = HeapStorage::new();
        static FIRST: FreeListAllocator<4096> = FreeListAllocator::new(&STORAGE);
        static SECOND: FreeListAllocator<4096> = FreeListAllocator::new(&STORAGE);

        let layout = Layout::from_size_align(64, 8).unwrap();
        let first = unsafe { FIRST.alloc(layout) };
        let second = unsafe { SECOND.alloc(layout) };

        assert!(!first.is_null());
        assert!(second.is_null());

        unsafe { FIRST.dealloc(first, layout) };
        assert_eq!(FIRST.allocation_count(), 0);
    }

    #[test]
    fn allocates_from_an_added_region_after_the_initial_heap_is_exhausted() {
        static PRIMARY: HeapStorage<4096> = HeapStorage::new();
        static EXTRA: HeapStorage<4096> = HeapStorage::new();
        static ALLOCATOR: FreeListAllocator<4096> = FreeListAllocator::new(&PRIMARY);

        let layout = Layout::from_size_align(256, 8).unwrap();
        let mut primary_allocations = Vec::new();

        loop {
            let pointer = unsafe { ALLOCATOR.alloc(layout) };
            if pointer.is_null() {
                break;
            }
            primary_allocations.push(pointer);
        }

        assert!(!primary_allocations.is_empty());
        assert_eq!(ALLOCATOR.total_capacity(), 4096);

        // SAFETY: EXTRA is a separate, aligned, permanently allocated static region.
        unsafe {
            ALLOCATOR
                .add_region(EXTRA.bytes.get().cast::<u8>(), 4096)
                .unwrap();
        }

        assert_eq!(ALLOCATOR.total_capacity(), 8192);
        assert_eq!(ALLOCATOR.additional_region_count(), 1);

        let extra_pointer = unsafe { ALLOCATOR.alloc(layout) };
        assert!(!extra_pointer.is_null());
        let extra_start = EXTRA.bytes.get() as *mut u8 as usize;
        assert!(extra_pointer as usize >= extra_start);
        assert!((extra_pointer as usize) < extra_start + 4096);

        unsafe {
            ALLOCATOR.dealloc(extra_pointer, layout);
            for pointer in primary_allocations.drain(..) {
                ALLOCATOR.dealloc(pointer, layout);
            }
        }

        assert_eq!(ALLOCATOR.allocation_count(), 0);
        assert_eq!(ALLOCATOR.used(), 0);

        let reused = unsafe { ALLOCATOR.alloc(layout) };
        assert!(!reused.is_null());
        unsafe { ALLOCATOR.dealloc(reused, layout) };
    }

    #[test]
    fn coalesces_adjacent_regions_and_can_free_a_cross_region_allocation() {
        static PRIMARY: HeapStorage<4096> = HeapStorage::new();
        static EXTRA: HeapStorage<8192> = HeapStorage::new();
        static ALLOCATOR: FreeListAllocator<4096> = FreeListAllocator::new(&PRIMARY);

        let extra_start = EXTRA.bytes.get().cast::<u8>();
        // SAFETY: both halves are disjoint, page-aligned portions of a static
        // region whose lifetime exceeds that of the allocator.
        unsafe {
            ALLOCATOR.add_region(extra_start, 4096).unwrap();
            ALLOCATOR.add_region(extra_start.add(4096), 4096).unwrap();
        }

        assert_eq!(ALLOCATOR.total_capacity(), 12 * 1024);
        assert_eq!(ALLOCATOR.additional_region_count(), 2);

        let layout = Layout::from_size_align(6000, 8).unwrap();
        let pointer = unsafe { ALLOCATOR.alloc(layout) };
        assert!(!pointer.is_null());
        assert!(pointer as usize >= extra_start as usize);
        assert!((pointer as usize) < extra_start as usize + 8192);

        unsafe { ALLOCATOR.dealloc(pointer, layout) };
        assert_eq!(ALLOCATOR.used(), 0);
        assert_eq!(ALLOCATOR.allocation_count(), 0);
    }

    #[test]
    fn rejects_null_misaligned_small_and_overlapping_regions() {
        static PRIMARY: HeapStorage<4096> = HeapStorage::new();
        static EXTRA: HeapStorage<4096> = HeapStorage::new();
        static ALLOCATOR: FreeListAllocator<4096> = FreeListAllocator::new(&PRIMARY);

        let layout = Layout::from_size_align(8, 8).unwrap();
        let probe = unsafe { ALLOCATOR.alloc(layout) };
        assert!(!probe.is_null());

        assert_eq!(
            unsafe { ALLOCATOR.add_region(null_mut(), 4096) },
            Err(HeapRegionError::NullAddress)
        );
        assert_eq!(
            unsafe {
                ALLOCATOR.add_region(
                    EXTRA.bytes.get().cast::<u8>().wrapping_add(1),
                    4096,
                )
            },
            Err(HeapRegionError::MisalignedAddress)
        );
        assert_eq!(
            unsafe { ALLOCATOR.add_region(EXTRA.bytes.get().cast::<u8>(), 1) },
            Err(HeapRegionError::InvalidSize)
        );
        assert_eq!(
            unsafe { ALLOCATOR.add_region(PRIMARY.bytes.get().cast::<u8>(), 4096) },
            Err(HeapRegionError::OverlapsExistingRegion)
        );

        unsafe {
            ALLOCATOR
                .add_region(EXTRA.bytes.get().cast::<u8>(), 4096)
                .unwrap();
        }
        assert_eq!(
            unsafe { ALLOCATOR.add_region(EXTRA.bytes.get().cast::<u8>(), 4096) },
            Err(HeapRegionError::OverlapsExistingRegion)
        );

        unsafe { ALLOCATOR.dealloc(probe, layout) };
        assert_eq!(ALLOCATOR.used(), 0);
    }

    #[test]
    fn supports_zero_sized_layouts_with_a_non_null_pointer() {
        static STORAGE: HeapStorage<4096> = HeapStorage::new();
        static ALLOCATOR: FreeListAllocator<4096> = FreeListAllocator::new(&STORAGE);

        let layout = Layout::from_size_align(0, 8).unwrap();
        let pointer = unsafe { ALLOCATOR.alloc(layout) };
        assert!(!pointer.is_null());

        unsafe { ALLOCATOR.dealloc(pointer, layout) };
        assert_eq!(ALLOCATOR.used(), 0);
    }
}
