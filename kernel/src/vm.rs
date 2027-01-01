use rustos_memory_core::FrameAllocator;
use rustos_vm_core::{
    AddressSpace, AddressSpaceError, PagePermissions, Region, RegionKind,
};

use crate::paging::{self, PagingError};

const KERNEL_VM_START: u64 = 0x0000_5000_0000_0000;
const KERNEL_VM_END: u64 = 0x0000_5000_0004_0000;
const STACK_CANARY_SEED: u64 = 0x5255_5354_4F53_4341;

/// Errors from the kernel's first page-table-backed VM manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmError {
    Metadata(AddressSpaceError),
    Paging(PagingError),
    UserMappingUnsupported,
    GuardPageWasMapped,
    MemoryVerificationFailed,
    InvalidStackSize,
    StackCanaryCorrupted,
}


/// A kernel-owned writable/NX stack region with one unmapped guard page at
/// each end and a canary at its lowest mapped address.
///
/// This object describes a reservation; it does not switch RSP or attach the
/// stack to a running task. The scheduler/context-switch layer must verify the
/// canary before and after a task runs and must never release a live stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelStack {
    region: Region,
    top: u64,
    canary: u64,
}

impl KernelStack {
    pub const fn base(&self) -> u64 { self.region.start() }
    pub const fn top(&self) -> u64 { self.top }
    pub const fn size(&self) -> u64 { self.region.mapped_len() }
    pub const fn region_id(&self) -> u64 { self.region.id() }

    /// Checks the stack's sentinel without modifying it.
    pub fn canary_intact(&self) -> bool {
        // SAFETY: the stack region remains mapped while this handle is live.
        unsafe { (self.base() as *const u64).read_volatile() == self.canary }
    }

    /// Confirms both guard pages remain absent from the active page tables.
    pub fn guards_unmapped(&self, physical_memory_offset: u64) -> bool {
        let before = self.region.reservation_range().start();
        let after = self.region.mapped_end();
        !paging::is_mapped(physical_memory_offset, before)
            && !paging::is_mapped(physical_memory_offset, after)
    }
}

/// Kernel-only virtual-memory manager backed by the active boot page table.
///
/// The metadata allocator remains fixed-capacity and no_std. This wrapper adds
/// physical-frame allocation and actual supervisor page-table mappings. It
/// deliberately rejects user mappings until address-space isolation exists.
pub struct KernelVm<const MAX_REGIONS: usize> {
    address_space: AddressSpace<MAX_REGIONS>,
}

impl<const MAX_REGIONS: usize> KernelVm<MAX_REGIONS> {
    pub const fn new(start: u64, end: u64) -> Result<Self, VmError> {
        let address_space = match AddressSpace::new(start, end) {
            Ok(address_space) => address_space,
            Err(error) => return Err(VmError::Metadata(error)),
        };

        Ok(Self { address_space })
    }

    pub fn region_count(&self) -> usize {
        self.address_space.region_count()
    }

    pub fn allocate_kernel_region(
        &mut self,
        physical_memory_offset: u64,
        frame_allocator: &mut FrameAllocator<'_>,
        pages: u64,
        permissions: PagePermissions,
        guard_before_pages: u64,
        guard_after_pages: u64,
    ) -> Result<Region, VmError> {
        if permissions.user_accessible() {
            return Err(VmError::UserMappingUnsupported);
        }

        let region = self
            .address_space
            .allocate(
                pages,
                permissions,
                RegionKind::Kernel,
                guard_before_pages,
                guard_after_pages,
            )
            .map_err(VmError::Metadata)?;

        if let Err(error) =
            paging::map_kernel_region(physical_memory_offset, frame_allocator, region)
        {
            let _ = self.address_space.release(region.id());
            return Err(VmError::Paging(error));
        }

        Ok(region)
    }

    /// Removes every mapped page before releasing its virtual reservation.
    pub fn release_kernel_region(
        &mut self,
        physical_memory_offset: u64,
        frame_allocator: &mut FrameAllocator<'_>,
        region_id: u64,
    ) -> Result<Region, VmError> {
        let region = self
            .address_space
            .get(region_id)
            .ok_or(VmError::Metadata(AddressSpaceError::UnknownRegion))?;

        if region.kind() != RegionKind::Kernel || region.permissions().user_accessible() {
            return Err(VmError::UserMappingUnsupported);
        }

        paging::unmap_kernel_region(physical_memory_offset, frame_allocator, region)
            .map_err(VmError::Paging)?;

        self.address_space
            .release(region_id)
            .map_err(VmError::Metadata)
    }


    /// Allocates a future kernel task stack with guard pages, zeroed contents,
    /// and a low-address canary. The stack is supervisor-only and non-executable.
    ///
    /// The requested number of mapped 4-KiB data pages has one extra page on
    /// either side reserved in metadata but deliberately left unmapped.
    pub fn allocate_kernel_stack(
        &mut self,
        physical_memory_offset: u64,
        frame_allocator: &mut FrameAllocator<'_>,
        pages: u64,
    ) -> Result<KernelStack, VmError> {
        if pages == 0 || pages > rustos_memory_core::MAX_RECYCLED_FRAMES as u64 {
            return Err(VmError::InvalidStackSize);
        }

        let region = self.allocate_kernel_region(
            physical_memory_offset,
            frame_allocator,
            pages,
            PagePermissions::KERNEL_READ_WRITE,
            1,
            1,
        )?;
        let stack_size = usize::try_from(region.mapped_len())
            .map_err(|_| VmError::InvalidStackSize)?;
        if stack_size < core::mem::size_of::<u64>() {
            let _ = self.release_kernel_region(
                physical_memory_offset,
                frame_allocator,
                region.id(),
            );
            return Err(VmError::InvalidStackSize);
        }

        let stack = KernelStack {
            region,
            top: region.mapped_end(),
            canary: STACK_CANARY_SEED ^ region.start() ^ region.id(),
        };

        if !stack.guards_unmapped(physical_memory_offset) {
            let _ = self.release_kernel_region(
                physical_memory_offset,
                frame_allocator,
                region.id(),
            );
            return Err(VmError::GuardPageWasMapped);
        }

        // SAFETY: the region was just mapped writable and is exclusively owned.
        // The first word is reserved for the canary at the base of this
        // downward-growing stack.
        unsafe {
            core::ptr::write_bytes(region.start() as *mut u8, 0, stack_size);
            (region.start() as *mut u64).write_volatile(stack.canary);
        }

        if !stack.canary_intact() {
            let _ = self.release_kernel_region(
                physical_memory_offset,
                frame_allocator,
                region.id(),
            );
            return Err(VmError::StackCanaryCorrupted);
        }

        Ok(stack)
    }

    /// Releases an inactive stack only when its canary is still intact.
    pub fn release_kernel_stack(
        &mut self,
        physical_memory_offset: u64,
        frame_allocator: &mut FrameAllocator<'_>,
        stack: KernelStack,
    ) -> Result<(), VmError> {
        if !stack.canary_intact() {
            return Err(VmError::StackCanaryCorrupted);
        }

        self.release_kernel_region(
            physical_memory_offset,
            frame_allocator,
            stack.region_id(),
        )?;
        Ok(())
    }

    /// Boots a two-page kernel VM region between two unmapped guard pages.
    /// The pages are writable but NX; the guard pages are left absent from the
    /// active hardware page tables. The mapping is retained for kernel lifetime.
    pub fn initialize_probe(
        physical_memory_offset: u64,
        frame_allocator: &mut FrameAllocator<'_>,
    ) -> Result<Self, VmError> {
        let mut manager = Self::new(KERNEL_VM_START, KERNEL_VM_END)?;
        let region = manager.allocate_kernel_region(
            physical_memory_offset,
            frame_allocator,
            2,
            PagePermissions::KERNEL_READ_WRITE,
            1,
            1,
        )?;

        let before_guard = region.reservation_range().start();
        let after_guard = region.mapped_end();
        if paging::is_mapped(physical_memory_offset, before_guard)
            || paging::is_mapped(physical_memory_offset, after_guard)
        {
            let _ = manager.release_kernel_region(
                physical_memory_offset,
                frame_allocator,
                region.id(),
            );
            return Err(VmError::GuardPageWasMapped);
        }

        let first = region.start() as *mut u64;
        let last = (region.mapped_end() - core::mem::size_of::<u64>() as u64) as *mut u64;
        // SAFETY: both pointers are inside newly allocated, writable, supervisor
        // pages. NX is enabled, so this data mapping cannot be executed.
        unsafe {
            first.write_volatile(0x5255_5354_4F53_564D);
            last.write_volatile(0x4755_4152_4450_4147);
            if first.read_volatile() != 0x5255_5354_4F53_564D
                || last.read_volatile() != 0x4755_4152_4450_4147
            {
                let _ = manager.release_kernel_region(
                    physical_memory_offset,
                    frame_allocator,
                    region.id(),
                );
                return Err(VmError::MemoryVerificationFailed);
            }
        }

        Ok(manager)
    }
}
