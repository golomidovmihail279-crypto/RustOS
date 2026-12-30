use rustos_heap_core::{FreeListAllocator, HeapStorage};

pub const INITIAL_HEAP_SIZE: usize = 256 * 1024;
pub const HEAP_EXTENSION_START: u64 = 0x0000_5000_0000_0000;
pub const HEAP_EXTENSION_SIZE: usize = 256 * 1024;

static HEAP: HeapStorage<INITIAL_HEAP_SIZE> = HeapStorage::new();

#[global_allocator]
pub static ALLOCATOR: FreeListAllocator<INITIAL_HEAP_SIZE> =
    FreeListAllocator::new(&HEAP);
