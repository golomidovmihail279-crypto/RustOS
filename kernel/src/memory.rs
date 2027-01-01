use rustos_heap_core::{FreeListAllocator, HeapStorage};

pub const HEAP_SIZE: usize = 256 * 1024;
pub const HEAP_EXTENSION_SIZE: usize = 256 * 1024;

static HEAP: HeapStorage<HEAP_SIZE> = HeapStorage::new();

/// Returns the kernel virtual address of the static backing storage for heap allocations.
pub fn heap_storage_address() -> u64 {
    core::ptr::addr_of!(HEAP) as u64
}

#[global_allocator]
pub static ALLOCATOR: FreeListAllocator<HEAP_SIZE> = FreeListAllocator::new(&HEAP);
