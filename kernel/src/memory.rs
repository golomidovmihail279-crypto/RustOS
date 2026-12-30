use rustos_heap_core::{FreeListAllocator, HeapStorage};

const HEAP_SIZE: usize = 256 * 1024;

static HEAP: HeapStorage<HEAP_SIZE> = HeapStorage::new();

#[global_allocator]
pub static ALLOCATOR: FreeListAllocator<HEAP_SIZE> = FreeListAllocator::new(&HEAP);
