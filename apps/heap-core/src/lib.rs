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
}

impl<const N: usize> FreeListAllocator<N> {
    pub const fn new(storage: &'static HeapStorage<N>) -> Self {
        Self {
            storage,
            head: AtomicPtr::new(null_mut()),
            initialized: AtomicBool::new(false),
            locked: AtomicBool::new(false),
            allocated_bytes: AtomicUsize::new(0),
            allocation_count: AtomicUsize::new(0),
        }
    }

    pub const fn capacity(&self) -> usize {
        N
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

    unsafe fn deallocate_locked(&self, pointer: *mut u8, layout: Layout) {
        if pointer.is_null() || !self.initialized.load(Ordering::Relaxed) {
            return;
        }

        let heap_start = self.storage.bytes.get() as *mut u8 as usize;
        let Some(heap_end) = heap_start.checked_add(N) else {
            return;
        };
        let pointer_address = pointer as usize;
        let Some(header_address) = pointer_address.checked_sub(size_of::<AllocationHeader>()) else {
            return;
        };

        if header_address < heap_start || pointer_address > heap_end {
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

        if block_start < heap_start
            || block_start % align_of::<FreeBlock>() != 0
            || block_size < size_of::<FreeBlock>()
            || block_end > heap_end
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

    use super::{FreeListAllocator, HeapStorage};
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
