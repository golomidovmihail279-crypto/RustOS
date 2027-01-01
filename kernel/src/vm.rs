use rustos_memory_core::FrameAllocator;
use rustos_vm_core::{
    AddressSpace, AddressSpaceError, PagePermissions, Region, RegionKind,
};

use crate::paging::{self, PagingError};

const KERNEL_VM_START: u64 = 0x0000_5000_0000_0000;
const KERNEL_VM_END: u64 = 0x0000_5000_0001_0000;

/// Errors from the kernel's first page-table-backed VM manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmError {
    Metadata(AddressSpaceError),
    Paging(PagingError),
    UserMappingUnsupported,
    GuardPageWasMapped,
    MemoryVerificationFailed,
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
