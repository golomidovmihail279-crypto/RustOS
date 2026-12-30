#![no_std]

//! Fixed-capacity virtual address-space region management.
//!
//! This crate reserves virtual ranges and tracks their permissions. It does not
//! allocate physical frames or modify hardware page tables; those operations
//! belong to the kernel paging layer.

pub const PAGE_SIZE: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressSpaceError {
    InvalidAddressRange,
    UnalignedAddress,
    ZeroPages,
    InvalidPermissions,
    AddressOverflow,
    OutOfBounds,
    RegionOverlap,
    OutOfSpace,
    CapacityExceeded,
    UnknownRegion,
    IdentifierExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionKind {
    Kernel,
    User,
    Shared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagePermissions {
    writable: bool,
    executable: bool,
    user_accessible: bool,
}

impl PagePermissions {
    pub const KERNEL_READ_ONLY: Self = Self {
        writable: false,
        executable: false,
        user_accessible: false,
    };

    pub const KERNEL_READ_WRITE: Self = Self {
        writable: true,
        executable: false,
        user_accessible: false,
    };

    pub const USER_READ_ONLY: Self = Self {
        writable: false,
        executable: false,
        user_accessible: true,
    };

    pub const USER_READ_WRITE: Self = Self {
        writable: true,
        executable: false,
        user_accessible: true,
    };

    pub const USER_CODE: Self = Self {
        writable: false,
        executable: true,
        user_accessible: true,
    };

    pub const fn new(
        writable: bool,
        executable: bool,
        user_accessible: bool,
    ) -> Result<Self, AddressSpaceError> {
        if writable && executable {
            return Err(AddressSpaceError::InvalidPermissions);
        }

        Ok(Self {
            writable,
            executable,
            user_accessible,
        })
    }

    pub const fn writable(self) -> bool {
        self.writable
    }

    pub const fn executable(self) -> bool {
        self.executable
    }

    pub const fn user_accessible(self) -> bool {
        self.user_accessible
    }

    pub const fn is_valid(self) -> bool {
        !(self.writable && self.executable)
    }

    const fn matches_kind(self, kind: RegionKind) -> bool {
        match kind {
            RegionKind::Kernel => !self.user_accessible,
            RegionKind::User => self.user_accessible,
            RegionKind::Shared => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressRange {
    start: u64,
    end: u64,
}

impl AddressRange {
    pub const fn new(start: u64, end: u64) -> Result<Self, AddressSpaceError> {
        if start >= end {
            return Err(AddressSpaceError::InvalidAddressRange);
        }
        if start % PAGE_SIZE != 0 || end % PAGE_SIZE != 0 {
            return Err(AddressSpaceError::UnalignedAddress);
        }

        Ok(Self { start, end })
    }

    pub const fn start(self) -> u64 {
        self.start
    }

    pub const fn end(self) -> u64 {
        self.end
    }

    pub const fn len(self) -> u64 {
        self.end - self.start
    }

    pub const fn contains(self, address: u64) -> bool {
        address >= self.start && address < self.end
    }

    pub const fn contains_range(self, other: Self) -> bool {
        other.start >= self.start && other.end <= self.end && other.start < other.end
    }

    pub const fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    id: u64,
    start: u64,
    pages: u64,
    guard_before_pages: u64,
    guard_after_pages: u64,
    permissions: PagePermissions,
    kind: RegionKind,
    reservation: AddressRange,
}

impl Region {
    pub const fn id(self) -> u64 {
        self.id
    }

    pub const fn start(self) -> u64 {
        self.start
    }

    pub const fn pages(self) -> u64 {
        self.pages
    }

    pub const fn guard_before_pages(self) -> u64 {
        self.guard_before_pages
    }

    pub const fn guard_after_pages(self) -> u64 {
        self.guard_after_pages
    }

    pub const fn permissions(self) -> PagePermissions {
        self.permissions
    }

    pub const fn kind(self) -> RegionKind {
        self.kind
    }

    pub const fn mapped_len(self) -> u64 {
        self.pages * PAGE_SIZE
    }

    pub const fn mapped_end(self) -> u64 {
        self.start + self.mapped_len()
    }

    pub const fn mapped_range(self) -> AddressRange {
        AddressRange {
            start: self.start,
            end: self.mapped_end(),
        }
    }

    pub const fn reservation_range(self) -> AddressRange {
        self.reservation
    }

    pub const fn contains_mapped_address(self, address: u64) -> bool {
        self.mapped_range().contains(address)
    }

    pub const fn contains_reserved_address(self, address: u64) -> bool {
        self.reservation.contains(address)
    }
}

/// A bounded address space with deterministic first-fit region allocation.
///
/// The metadata uses a fixed-size array and never allocates from the heap.
/// Regions include optional guard pages in their reservation range. Guard
/// pages are reserved in metadata but are not mapped by this crate.
pub struct AddressSpace<const MAX_REGIONS: usize> {
    bounds: AddressRange,
    regions: [Option<Region>; MAX_REGIONS],
    next_id: u64,
}

impl<const MAX_REGIONS: usize> AddressSpace<MAX_REGIONS> {
    pub const fn new(
        start: u64,
        end: u64,
    ) -> Result<Self, AddressSpaceError> {
        let bounds = match AddressRange::new(start, end) {
            Ok(bounds) => bounds,
            Err(error) => return Err(error),
        };

        Ok(Self {
            bounds,
            regions: [None; MAX_REGIONS],
            next_id: 1,
        })
    }

    pub const fn bounds(&self) -> AddressRange {
        self.bounds
    }

    pub fn region_count(&self) -> usize {
        self.regions.iter().filter(|region| region.is_some()).count()
    }

    pub fn regions(&self) -> impl Iterator<Item = Region> + '_ {
        self.regions.iter().flatten().copied()
    }

    pub fn get(&self, id: u64) -> Option<Region> {
        self.regions
            .iter()
            .flatten()
            .find(|region| region.id == id)
            .copied()
    }

    /// Returns the mapped region containing an address.
    ///
    /// Addresses inside a guard page deliberately return no mapped region.
    pub fn find_mapped(&self, address: u64) -> Option<Region> {
        self.regions
            .iter()
            .flatten()
            .find(|region| region.contains_mapped_address(address))
            .copied()
    }

    /// Returns a region whose full reservation, including guards, contains an
    /// address. Use this to distinguish an unmapped guard from an unused gap.
    pub fn find_reserved(&self, address: u64) -> Option<Region> {
        self.regions
            .iter()
            .flatten()
            .find(|region| region.contains_reserved_address(address))
            .copied()
    }

    /// Reserves a fixed mapped range and optional guard pages around it.
    pub fn reserve_fixed(
        &mut self,
        start: u64,
        pages: u64,
        permissions: PagePermissions,
        kind: RegionKind,
        guard_before_pages: u64,
        guard_after_pages: u64,
    ) -> Result<Region, AddressSpaceError> {
        self.validate_request(start, pages, permissions, kind)?;

        let mapped_bytes = pages
            .checked_mul(PAGE_SIZE)
            .ok_or(AddressSpaceError::AddressOverflow)?;
        let guard_before_bytes = guard_before_pages
            .checked_mul(PAGE_SIZE)
            .ok_or(AddressSpaceError::AddressOverflow)?;
        let guard_after_bytes = guard_after_pages
            .checked_mul(PAGE_SIZE)
            .ok_or(AddressSpaceError::AddressOverflow)?;

        let reservation_start = start
            .checked_sub(guard_before_bytes)
            .ok_or(AddressSpaceError::AddressOverflow)?;
        let mapped_end = start
            .checked_add(mapped_bytes)
            .ok_or(AddressSpaceError::AddressOverflow)?;
        let reservation_end = mapped_end
            .checked_add(guard_after_bytes)
            .ok_or(AddressSpaceError::AddressOverflow)?;

        let reservation = AddressRange {
            start: reservation_start,
            end: reservation_end,
        };

        if !self.bounds.contains_range(reservation) {
            return Err(AddressSpaceError::OutOfBounds);
        }

        if self.has_overlap(reservation) {
            return Err(AddressSpaceError::RegionOverlap);
        }

        self.insert_region(
            start,
            pages,
            permissions,
            kind,
            guard_before_pages,
            guard_after_pages,
            reservation,
        )
    }

    /// Finds and reserves the first suitable range in this address space.
    ///
    /// Guard pages are included in the reserved size and remain unmapped.
    pub fn allocate(
        &mut self,
        pages: u64,
        permissions: PagePermissions,
        kind: RegionKind,
        guard_before_pages: u64,
        guard_after_pages: u64,
    ) -> Result<Region, AddressSpaceError> {
        if pages == 0 {
            return Err(AddressSpaceError::ZeroPages);
        }
        self.validate_permissions(permissions, kind)?;
        if self.free_slot().is_none() {
            return Err(AddressSpaceError::CapacityExceeded);
        }

        let guard_before_bytes = guard_before_pages
            .checked_mul(PAGE_SIZE)
            .ok_or(AddressSpaceError::AddressOverflow)?;
        let mapped_bytes = pages
            .checked_mul(PAGE_SIZE)
            .ok_or(AddressSpaceError::AddressOverflow)?;
        let guard_after_bytes = guard_after_pages
            .checked_mul(PAGE_SIZE)
            .ok_or(AddressSpaceError::AddressOverflow)?;

        let mut candidate_reservation_start = self.bounds.start;

        // Every retry moves the candidate beyond at least one existing
        // reservation. MAX_REGIONS + 1 therefore bounds the search.
        for _ in 0..=MAX_REGIONS {
            let start = candidate_reservation_start
                .checked_add(guard_before_bytes)
                .ok_or(AddressSpaceError::AddressOverflow)?;
            let mapped_end = start
                .checked_add(mapped_bytes)
                .ok_or(AddressSpaceError::AddressOverflow)?;
            let reservation_end = mapped_end
                .checked_add(guard_after_bytes)
                .ok_or(AddressSpaceError::AddressOverflow)?;

            let reservation = AddressRange {
                start: candidate_reservation_start,
                end: reservation_end,
            };

            if reservation.end > self.bounds.end {
                return Err(AddressSpaceError::OutOfSpace);
            }

            let collision = self
                .regions
                .iter()
                .flatten()
                .filter(|region| region.reservation.overlaps(reservation))
                .min_by_key(|region| region.reservation.end)
                .copied();

            if let Some(region) = collision {
                candidate_reservation_start = region.reservation.end;
                continue;
            }

            return self.insert_region(
                start,
                pages,
                permissions,
                kind,
                guard_before_pages,
                guard_after_pages,
                reservation,
            );
        }

        Err(AddressSpaceError::OutOfSpace)
    }

    /// Releases the metadata reservation. This does not unmap hardware pages.
    pub fn release(&mut self, id: u64) -> Result<Region, AddressSpaceError> {
        let Some(index) = self
            .regions
            .iter()
            .position(|region| region.map(|entry| entry.id) == Some(id))
        else {
            return Err(AddressSpaceError::UnknownRegion);
        };

        self.regions[index]
            .take()
            .ok_or(AddressSpaceError::UnknownRegion)
    }

    fn validate_request(
        &self,
        start: u64,
        pages: u64,
        permissions: PagePermissions,
        kind: RegionKind,
    ) -> Result<(), AddressSpaceError> {
        if pages == 0 {
            return Err(AddressSpaceError::ZeroPages);
        }
        if start % PAGE_SIZE != 0 {
            return Err(AddressSpaceError::UnalignedAddress);
        }
        self.validate_permissions(permissions, kind)?;

        let bytes = pages
            .checked_mul(PAGE_SIZE)
            .ok_or(AddressSpaceError::AddressOverflow)?;
        let end = start
            .checked_add(bytes)
            .ok_or(AddressSpaceError::AddressOverflow)?;

        if start < self.bounds.start || end > self.bounds.end {
            return Err(AddressSpaceError::OutOfBounds);
        }

        Ok(())
    }

    fn validate_permissions(
        &self,
        permissions: PagePermissions,
        kind: RegionKind,
    ) -> Result<(), AddressSpaceError> {
        if !permissions.is_valid() || !permissions.matches_kind(kind) {
            return Err(AddressSpaceError::InvalidPermissions);
        }
        Ok(())
    }

    fn has_overlap(&self, reservation: AddressRange) -> bool {
        self.regions
            .iter()
            .flatten()
            .any(|region| region.reservation.overlaps(reservation))
    }

    fn free_slot(&self) -> Option<usize> {
        self.regions.iter().position(Option::is_none)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_region(
        &mut self,
        start: u64,
        pages: u64,
        permissions: PagePermissions,
        kind: RegionKind,
        guard_before_pages: u64,
        guard_after_pages: u64,
        reservation: AddressRange,
    ) -> Result<Region, AddressSpaceError> {
        let slot = self
            .free_slot()
            .ok_or(AddressSpaceError::CapacityExceeded)?;

        let next_id = self
            .next_id
            .checked_add(1)
            .ok_or(AddressSpaceError::IdentifierExhausted)?;
        let region = Region {
            id: self.next_id,
            start,
            pages,
            guard_before_pages,
            guard_after_pages,
            permissions,
            kind,
            reservation,
        };

        self.regions[slot] = Some(region);
        self.next_id = next_id;
        Ok(region)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AddressRange, AddressSpace, AddressSpaceError, PagePermissions, RegionKind, PAGE_SIZE,
    };

    fn space<const N: usize>() -> AddressSpace<N> {
        AddressSpace::new(0x1000, 0x20_000).unwrap()
    }

    #[test]
    fn validates_page_aligned_address_ranges() {
        assert_eq!(
            AddressRange::new(0x1001, 0x4000),
            Err(AddressSpaceError::UnalignedAddress)
        );
        assert_eq!(
            AddressRange::new(0x4000, 0x4000),
            Err(AddressSpaceError::InvalidAddressRange)
        );
        assert_eq!(
            AddressRange::new(0x5000, 0x4000),
            Err(AddressSpaceError::InvalidAddressRange)
        );
    }

    #[test]
    fn allocates_first_fit_regions_in_page_units() {
        let mut address_space = space::<4>();
        let first = address_space
            .allocate(2, PagePermissions::KERNEL_READ_WRITE, RegionKind::Kernel, 0, 0)
            .unwrap();
        let second = address_space
            .allocate(3, PagePermissions::USER_READ_WRITE, RegionKind::User, 0, 0)
            .unwrap();

        assert_eq!(first.start(), 0x1000);
        assert_eq!(first.mapped_end(), 0x3000);
        assert_eq!(second.start(), 0x3000);
        assert_eq!(second.mapped_end(), 0x6000);
        assert_eq!(address_space.region_count(), 2);
    }

    #[test]
    fn guard_pages_are_reserved_but_not_mapped() {
        let mut address_space = space::<4>();
        let region = address_space
            .allocate(2, PagePermissions::KERNEL_READ_WRITE, RegionKind::Kernel, 1, 1)
            .unwrap();

        assert_eq!(
            (region.reservation_range().start(), region.reservation_range().end()),
            (0x1000, 0x5000)
        );
        assert_eq!(
            (region.mapped_range().start(), region.mapped_range().end()),
            (0x2000, 0x4000)
        );
        assert!(address_space.find_mapped(0x2000).is_some());
        assert!(address_space.find_mapped(0x3FFF).is_some());
        assert!(address_space.find_mapped(0x1000).is_none());
        assert!(address_space.find_mapped(0x4000).is_none());
        assert_eq!(address_space.find_reserved(0x1000), Some(region));
        assert_eq!(address_space.find_reserved(0x4000), Some(region));
        assert!(address_space.find_reserved(0x5000).is_none());
    }

    #[test]
    fn allocator_skips_the_complete_guarded_reservation() {
        let mut address_space = space::<4>();
        let first = address_space
            .allocate(2, PagePermissions::KERNEL_READ_WRITE, RegionKind::Kernel, 1, 1)
            .unwrap();
        let second = address_space
            .allocate(1, PagePermissions::KERNEL_READ_WRITE, RegionKind::Kernel, 0, 0)
            .unwrap();

        assert_eq!(first.reservation_range().end(), 0x5000);
        assert_eq!(second.start(), 0x5000);
    }

    #[test]
    fn fixed_reservations_reject_overlap_including_guard_pages() {
        let mut address_space = space::<4>();
        address_space
            .reserve_fixed(0x3000, 2, PagePermissions::KERNEL_READ_WRITE, RegionKind::Kernel, 1, 1)
            .unwrap();

        assert_eq!(
            address_space.reserve_fixed(
                0x5000,
                1,
                PagePermissions::KERNEL_READ_ONLY,
                RegionKind::Kernel,
                0,
                0,
            ),
            Err(AddressSpaceError::RegionOverlap)
        );
    }

    #[test]
    fn fixed_reservations_reject_ranges_outside_the_address_space() {
        let mut address_space = space::<4>();
        assert_eq!(
            address_space.reserve_fixed(
                0x1F000,
                2,
                PagePermissions::KERNEL_READ_ONLY,
                RegionKind::Kernel,
                0,
                0,
            ),
            Err(AddressSpaceError::OutOfBounds)
        );
    }

    #[test]
    fn rejects_zero_pages_and_unaligned_addresses() {
        let mut address_space = space::<4>();
        assert_eq!(
            address_space.allocate(0, PagePermissions::KERNEL_READ_ONLY, RegionKind::Kernel, 0, 0),
            Err(AddressSpaceError::ZeroPages)
        );
        assert_eq!(
            address_space.reserve_fixed(
                0x1001,
                1,
                PagePermissions::KERNEL_READ_ONLY,
                RegionKind::Kernel,
                0,
                0,
            ),
            Err(AddressSpaceError::UnalignedAddress)
        );
    }

    #[test]
    fn rejects_writable_executable_regions() {
        let mut address_space = space::<4>();
        let invalid = PagePermissions::new(true, true, false).unwrap_err();

        assert_eq!(invalid, AddressSpaceError::InvalidPermissions);
        assert_eq!(
            address_space.allocate(
                1,
                PagePermissions { writable: true, executable: true, user_accessible: false },
                RegionKind::Kernel,
                0,
                0,
            ),
            Err(AddressSpaceError::InvalidPermissions)
        );
    }

    #[test]
    fn rejects_kernel_user_permission_mismatch() {
        let mut address_space = space::<2>();
        assert_eq!(
            address_space.allocate(1, PagePermissions::USER_READ_WRITE, RegionKind::Kernel, 0, 0),
            Err(AddressSpaceError::InvalidPermissions)
        );
        assert_eq!(
            address_space.allocate(1, PagePermissions::KERNEL_READ_WRITE, RegionKind::User, 0, 0),
            Err(AddressSpaceError::InvalidPermissions)
        );
    }

    #[test]
    fn release_makes_a_range_available_for_reuse() {
        let mut address_space = space::<2>();
        let first = address_space
            .allocate(2, PagePermissions::KERNEL_READ_WRITE, RegionKind::Kernel, 0, 0)
            .unwrap();
        let released = address_space.release(first.id()).unwrap();

        assert_eq!(released, first);
        assert_eq!(address_space.region_count(), 0);

        let next = address_space
            .allocate(2, PagePermissions::KERNEL_READ_WRITE, RegionKind::Kernel, 0, 0)
            .unwrap();

        assert_eq!(next.start(), first.start());
        assert_ne!(next.id(), first.id());
    }

    #[test]
    fn fixed_capacity_is_enforced() {
        let mut address_space = space::<1>();
        address_space
            .allocate(1, PagePermissions::KERNEL_READ_ONLY, RegionKind::Kernel, 0, 0)
            .unwrap();

        assert_eq!(
            address_space.allocate(
                1,
                PagePermissions::KERNEL_READ_ONLY,
                RegionKind::Kernel,
                0,
                0,
            ),
            Err(AddressSpaceError::CapacityExceeded)
        );
    }

    #[test]
    fn reports_out_of_space_without_changing_existing_regions() {
        let mut address_space = AddressSpace::<4>::new(0x1000, 0x5000).unwrap();
        let first = address_space
            .allocate(4, PagePermissions::KERNEL_READ_WRITE, RegionKind::Kernel, 0, 0)
            .unwrap();

        assert_eq!(
            address_space.allocate(1, PagePermissions::KERNEL_READ_ONLY, RegionKind::Kernel, 0, 0),
            Err(AddressSpaceError::OutOfSpace)
        );
        assert_eq!(address_space.region_count(), 1);
        assert_eq!(address_space.get(first.id()), Some(first));
    }

    #[test]
    fn region_lookup_does_not_expose_guard_pages_as_mapped() {
        let mut address_space = space::<2>();
        let region = address_space
            .reserve_fixed(0x4000, 2, PagePermissions::USER_READ_WRITE, RegionKind::User, 1, 1)
            .unwrap();

        assert_eq!(address_space.find_mapped(0x4000), Some(region));
        assert_eq!(address_space.find_mapped(0x3000), None);
        assert_eq!(address_space.find_reserved(0x3000), Some(region));
    }

    #[test]
    fn detects_missing_region_ids() {
        let mut address_space = space::<1>();
        assert_eq!(address_space.release(42), Err(AddressSpaceError::UnknownRegion));
    }

    #[test]
    fn detects_integer_overflow_in_page_counts() {
        let mut address_space = space::<1>();
        assert_eq!(
            address_space.allocate(
                u64::MAX / PAGE_SIZE + 1,
                PagePermissions::KERNEL_READ_WRITE,
                RegionKind::Kernel,
                0,
                0,
            ),
            Err(AddressSpaceError::AddressOverflow)
        );
    }

    #[test]
    fn allocates_to_the_end_of_the_address_space() {
        let mut address_space = AddressSpace::<2>::new(0x1000, 0x5000).unwrap();
        let region = address_space
            .allocate(4, PagePermissions::KERNEL_READ_ONLY, RegionKind::Kernel, 0, 0)
            .unwrap();

        assert_eq!(region.mapped_end(), 0x5000);
        assert_eq!(region.reservation_range().end(), 0x5000);
    }

    #[test]
    fn returns_regions_in_stable_slot_order() {
        let mut address_space = space::<3>();
        let first = address_space
            .allocate(1, PagePermissions::KERNEL_READ_ONLY, RegionKind::Kernel, 0, 0)
            .unwrap();
        let second = address_space
            .allocate(1, PagePermissions::USER_READ_ONLY, RegionKind::User, 0, 0)
            .unwrap();

        let mut regions = address_space.regions();
        assert_eq!(regions.next(), Some(first));
        assert_eq!(regions.next(), Some(second));
        assert_eq!(regions.next(), None);
    }
}
