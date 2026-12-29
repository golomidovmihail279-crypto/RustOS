use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicUsize, Ordering};

const HEAP_SIZE: usize = 256 * 1024;

#[repr(align(4096))]
struct Heap(UnsafeCell<[u8; HEAP_SIZE]>);

// Access is synchronized by the atomic bump pointer.
unsafe impl Sync for Heap {}

static HEAP: Heap = Heap(UnsafeCell::new([0; HEAP_SIZE]));

pub struct BumpAllocator {
    next: AtomicUsize,
}

impl BumpAllocator {
    pub const fn new() -> Self {
        Self {
            next: AtomicUsize::new(0),
        }
    }

    pub fn used(&self) -> usize {
        self.next.load(Ordering::Relaxed).min(HEAP_SIZE)
    }
}

unsafe impl GlobalAlloc for BumpAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let heap_start = HEAP.0.get() as *mut u8 as usize;
        let alignment = layout.align();
        let size = layout.size();

        loop {
            let current = self.next.load(Ordering::Relaxed);
            let Some(current_address) = heap_start.checked_add(current) else {
                return null_mut();
            };
            let Some(aligned_address) = current_address
                .checked_add(alignment.saturating_sub(1))
                .map(|address| address & !alignment.saturating_sub(1))
            else {
                return null_mut();
            };
            let Some(end_address) = aligned_address.checked_add(size) else {
                return null_mut();
            };
            let Some(next_offset) = end_address.checked_sub(heap_start) else {
                return null_mut();
            };

            if next_offset > HEAP_SIZE {
                return null_mut();
            }

            match self.next.compare_exchange_weak(
                current,
                next_offset,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return aligned_address as *mut u8,
                Err(_) => continue,
            }
        }
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {
        // Bootstrap allocator: memory is reclaimed only after a future heap
        // manager replaces this allocator.
    }
}

#[global_allocator]
pub static ALLOCATOR: BumpAllocator = BumpAllocator::new();
