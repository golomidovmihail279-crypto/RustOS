#![no_std]

//! Checked user-address ranges for future syscall and user-copy boundaries.
//!
//! This crate validates address arithmetic and process bounds only. It never
//! dereferences a user pointer or claims that the pages are mapped. Kernel code
//! must separately validate mappings and permissions before copying any bytes.

pub const PAGE_SIZE: u64 = 4096;
pub const MIN_USER_ADDRESS: u64 = PAGE_SIZE;
/// Exclusive limit: the first PML4 slot reserved for shared kernel mappings.
pub const MAX_USER_ADDRESS_EXCLUSIVE: u64 = 0x0000_4000_0000_0000;

/// Errors returned while validating process user-space bounds and buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserRangeError {
    InvalidBounds,
    UnalignedBounds,
    OutsideUserHalf,
    NullAddress,
    EmptyBuffer,
    AddressOverflow,
    OutOfBounds,
}

/// A process-specific, page-aligned user virtual-address interval [start, end).
///
/// Bounds must stay inside the lower user half and below the PML4 slots reserved
/// by RustOS for supervisor-only kernel mappings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserAddressSpaceBounds {
    start: u64,
    end: u64,
}

impl UserAddressSpaceBounds {
    pub const fn new(start: u64, end: u64) -> Result<Self, UserRangeError> {
        if start == 0 || start >= end {
            return Err(UserRangeError::InvalidBounds);
        }
        if start % PAGE_SIZE != 0 || end % PAGE_SIZE != 0 {
            return Err(UserRangeError::UnalignedBounds);
        }
        if start < MIN_USER_ADDRESS || end > MAX_USER_ADDRESS_EXCLUSIVE {
            return Err(UserRangeError::OutsideUserHalf);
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

    pub const fn contains_address(self, address: u64) -> bool {
        address >= self.start && address < self.end
    }

    pub const fn contains_range(self, range: UserRange) -> bool {
        range.start >= self.start && range.end <= self.end
    }

    /// Validates a non-empty byte buffer without dereferencing its address.
    ///
    /// The returned range is half-open. The caller must still check that every
    /// covered page is mapped with the required user permissions before copy.
    pub fn validate_buffer(
        self,
        address: u64,
        length: u64,
    ) -> Result<UserRange, UserRangeError> {
        if length == 0 {
            return Err(UserRangeError::EmptyBuffer);
        }
        if address == 0 {
            return Err(UserRangeError::NullAddress);
        }

        let end = address
            .checked_add(length)
            .ok_or(UserRangeError::AddressOverflow)?;

        if address < self.start || address >= self.end || end > self.end {
            return Err(UserRangeError::OutOfBounds);
        }

        Ok(UserRange { start: address, end })
    }
}

/// A checked, non-empty user byte range [start, end).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserRange {
    start: u64,
    end: u64,
}

impl UserRange {
    pub const fn start(self) -> u64 {
        self.start
    }

    pub const fn end(self) -> u64 {
        self.end
    }

    pub const fn len(self) -> u64 {
        self.end - self.start
    }

    pub const fn contains_address(self, address: u64) -> bool {
        address >= self.start && address < self.end
    }

    pub const fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}


/// The operation a kernel intends to perform with a user buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserAccess {
    Read,
    Write,
    Execute,
}

/// Effective permissions for one mapped 4-KiB user virtual page.
///
/// These must be the effective permissions after combining every level of the
/// hardware page-table walk, not merely the leaf PTE flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserPagePermissions {
    user_accessible: bool,
    writable: bool,
    executable: bool,
}

impl UserPagePermissions {
    pub const fn new(
        user_accessible: bool,
        writable: bool,
        executable: bool,
    ) -> Self {
        Self {
            user_accessible,
            writable,
            executable,
        }
    }

    pub const fn user_accessible(self) -> bool {
        self.user_accessible
    }

    pub const fn writable(self) -> bool {
        self.writable
    }

    pub const fn executable(self) -> bool {
        self.executable
    }
}

/// Read-only view of a process page table.
///
/// Implementations must return effective permissions for the entire 4-KiB page
/// beginning at the supplied page address. Return None when it is not mapped.
pub trait UserPageTable {
    fn permissions_for_page(&self, page_address: u64) -> Option<UserPagePermissions>;
}

/// Checks process bounds and every page touched by a user buffer.
///
/// This validates mapping presence, user accessibility, W^X, and the requested
/// operation. It does not dereference or pin pages. Callers must prevent page
/// table changes for the whole validation-and-copy operation before using this
/// as part of a future syscall boundary.
pub fn validate_user_buffer_access(
    bounds: UserAddressSpaceBounds,
    address: u64,
    length: u64,
    access: UserAccess,
    page_table: &impl UserPageTable,
) -> Result<UserRange, UserAccessError> {
    let range = bounds
        .validate_buffer(address, length)
        .map_err(UserAccessError::InvalidRange)?;

    let last_page = (range.end() - 1) & !(PAGE_SIZE - 1);
    let mut page_address = range.start() & !(PAGE_SIZE - 1);

    loop {
        let permissions = page_table
            .permissions_for_page(page_address)
            .ok_or(UserAccessError::UnmappedPage)?;

        if !permissions.user_accessible {
            return Err(UserAccessError::NotUserAccessible);
        }
        if permissions.writable && permissions.executable {
            return Err(UserAccessError::WritableExecutablePage);
        }

        match access {
            UserAccess::Read => {}
            UserAccess::Write if !permissions.writable => {
                return Err(UserAccessError::NotWritable);
            }
            UserAccess::Execute if !permissions.executable => {
                return Err(UserAccessError::NotExecutable);
            }
            UserAccess::Write | UserAccess::Execute => {}
        }

        if page_address == last_page {
            break;
        }

        page_address = page_address
            .checked_add(PAGE_SIZE)
            .ok_or(UserAccessError::AddressOverflow)?;
    }

    Ok(range)
}

/// Failures returned while checking mapped user pages and their permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserAccessError {
    InvalidRange(UserRangeError),
    AddressOverflow,
    UnmappedPage,
    NotUserAccessible,
    NotWritable,
    NotExecutable,
    WritableExecutablePage,
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_USER_ADDRESS_EXCLUSIVE, MIN_USER_ADDRESS, PAGE_SIZE, UserAddressSpaceBounds,
        UserRangeError,
    };

    fn bounds() -> UserAddressSpaceBounds {
        UserAddressSpaceBounds::new(
            MIN_USER_ADDRESS,
            MAX_USER_ADDRESS_EXCLUSIVE,
        )
        .unwrap()
    }

    #[test]
    fn accepts_an_ordinary_user_buffer() {
        let range = bounds().validate_buffer(0x2000, 64).unwrap();
        assert_eq!(range.start(), 0x2000);
        assert_eq!(range.end(), 0x2040);
        assert_eq!(range.len(), 64);
    }

    #[test]
    fn accepts_a_buffer_ending_exactly_at_the_user_limit() {
        let start = MAX_USER_ADDRESS_EXCLUSIVE - 32;
        let range = bounds().validate_buffer(start, 32).unwrap();
        assert_eq!(range.end(), MAX_USER_ADDRESS_EXCLUSIVE);
    }

    #[test]
    fn accepts_unaligned_byte_ranges_inside_aligned_bounds() {
        let range = bounds().validate_buffer(0x2FFF, 3).unwrap();
        assert_eq!(range.start(), 0x2FFF);
        assert_eq!(range.end(), 0x3002);
    }

    #[test]
    fn rejects_null_user_pointers() {
        assert_eq!(
            bounds().validate_buffer(0, 8),
            Err(UserRangeError::NullAddress)
        );
    }

    #[test]
    fn rejects_zero_length_buffers() {
        assert_eq!(
            bounds().validate_buffer(0x2000, 0),
            Err(UserRangeError::EmptyBuffer)
        );
    }

    #[test]
    fn rejects_addresses_below_process_bounds() {
        assert_eq!(
            bounds().validate_buffer(0x800, 8),
            Err(UserRangeError::OutOfBounds)
        );
    }

    #[test]
    fn rejects_an_address_at_the_exclusive_end() {
        assert_eq!(
            bounds().validate_buffer(MAX_USER_ADDRESS_EXCLUSIVE, 1),
            Err(UserRangeError::OutOfBounds)
        );
    }

    #[test]
    fn rejects_a_range_crossing_the_process_limit() {
        assert_eq!(
            bounds().validate_buffer(MAX_USER_ADDRESS_EXCLUSIVE - 4, 8),
            Err(UserRangeError::OutOfBounds)
        );
    }

    #[test]
    fn rejects_integer_overflow_before_comparing_bounds() {
        assert_eq!(
            bounds().validate_buffer(u64::MAX - 3, 8),
            Err(UserRangeError::AddressOverflow)
        );
    }

    #[test]
    fn rejects_empty_or_reversed_bounds() {
        assert_eq!(
            UserAddressSpaceBounds::new(0x2000, 0x2000),
            Err(UserRangeError::InvalidBounds)
        );
        assert_eq!(
            UserAddressSpaceBounds::new(0x3000, 0x2000),
            Err(UserRangeError::InvalidBounds)
        );
        assert_eq!(
            UserAddressSpaceBounds::new(0, 0x4000),
            Err(UserRangeError::InvalidBounds)
        );
    }

    #[test]
    fn rejects_unaligned_process_bounds() {
        assert_eq!(
            UserAddressSpaceBounds::new(0x1001, 0x4000),
            Err(UserRangeError::UnalignedBounds)
        );
        assert_eq!(
            UserAddressSpaceBounds::new(0x1000, 0x4001),
            Err(UserRangeError::UnalignedBounds)
        );
    }

    #[test]
    fn rejects_ranges_that_reach_the_kernel_reserved_half() {
        assert_eq!(
            UserAddressSpaceBounds::new(
                MIN_USER_ADDRESS,
                MAX_USER_ADDRESS_EXCLUSIVE + PAGE_SIZE,
            ),
            Err(UserRangeError::OutsideUserHalf)
        );
    }

    #[test]
    fn bounds_report_containment_without_dereferencing() {
        let bounds = bounds();
        let range = bounds.validate_buffer(0x4000, 0x1000).unwrap();
        assert!(bounds.contains_range(range));
        assert!(bounds.contains_address(0x4FFF));
        assert!(!bounds.contains_address(MAX_USER_ADDRESS_EXCLUSIVE));
    }

    #[test]
    fn checked_ranges_report_overlap_correctly() {
        let bounds = bounds();
        let first = bounds.validate_buffer(0x2000, 0x100).unwrap();
        let touching = bounds.validate_buffer(0x2100, 0x80).unwrap();
        let overlapping = bounds.validate_buffer(0x20F0, 0x20).unwrap();

        assert!(!first.overlaps(touching));
        assert!(first.overlaps(overlapping));
    }

    #[test]
    fn a_range_must_be_contained_by_its_own_process_bounds() {
        let narrow = UserAddressSpaceBounds::new(0x4000, 0x8000).unwrap();

        assert!(narrow.validate_buffer(0x4000, 0x4000).is_ok());
        assert_eq!(
            narrow.validate_buffer(0x3FFF, 1),
            Err(UserRangeError::OutOfBounds)
        );
        assert_eq!(
            narrow.validate_buffer(0x7FFF, 2),
            Err(UserRangeError::OutOfBounds)
        );
    }

    use super::{
        validate_user_buffer_access, UserAccess, UserAccessError, UserPagePermissions,
        UserPageTable,
    };

    struct TestPageTable {
        pages: [Option<(u64, UserPagePermissions)>; 4],
    }

    impl TestPageTable {
        fn new() -> Self {
            Self { pages: [None; 4] }
        }

        fn map(&mut self, page_address: u64, permissions: UserPagePermissions) {
            assert_eq!(page_address % PAGE_SIZE, 0);
            let slot = self.pages.iter_mut().find(|slot| slot.is_none()).unwrap();
            *slot = Some((page_address, permissions));
        }
    }

    impl UserPageTable for TestPageTable {
        fn permissions_for_page(&self, page_address: u64) -> Option<UserPagePermissions> {
            self.pages
                .iter()
                .flatten()
                .find(|(mapped_address, _)| *mapped_address == page_address)
                .map(|(_, permissions)| *permissions)
        }
    }

    #[test]
    fn validates_every_page_touched_by_a_buffer() {
        let mut table = TestPageTable::new();
        let rw_nx = UserPagePermissions::new(true, true, false);
        table.map(0x2000, rw_nx);
        table.map(0x3000, rw_nx);

        assert!(validate_user_buffer_access(
            bounds(),
            0x2FFC,
            8,
            UserAccess::Read,
            &table,
        )
        .is_ok());
        assert!(validate_user_buffer_access(
            bounds(),
            0x2FFC,
            8,
            UserAccess::Write,
            &table,
        )
        .is_ok());
    }

    #[test]
    fn rejects_a_buffer_when_any_touched_page_is_unmapped() {
        let mut table = TestPageTable::new();
        table.map(0x2000, UserPagePermissions::new(true, true, false));

        assert_eq!(
            validate_user_buffer_access(
                bounds(),
                0x2FFC,
                8,
                UserAccess::Read,
                &table,
            ),
            Err(UserAccessError::UnmappedPage)
        );
    }

    #[test]
    fn rejects_supervisor_only_pages() {
        let mut table = TestPageTable::new();
        table.map(0x2000, UserPagePermissions::new(false, true, false));

        assert_eq!(
            validate_user_buffer_access(
                bounds(),
                0x2000,
                8,
                UserAccess::Read,
                &table,
            ),
            Err(UserAccessError::NotUserAccessible)
        );
    }

    #[test]
    fn rejects_writes_to_read_only_pages_but_allows_reads() {
        let mut table = TestPageTable::new();
        table.map(0x2000, UserPagePermissions::new(true, false, false));

        assert!(validate_user_buffer_access(
            bounds(),
            0x2000,
            8,
            UserAccess::Read,
            &table,
        )
        .is_ok());
        assert_eq!(
            validate_user_buffer_access(
                bounds(),
                0x2000,
                8,
                UserAccess::Write,
                &table,
            ),
            Err(UserAccessError::NotWritable)
        );
    }

    #[test]
    fn rejects_execution_from_nx_pages() {
        let mut table = TestPageTable::new();
        table.map(0x2000, UserPagePermissions::new(true, false, false));

        assert_eq!(
            validate_user_buffer_access(
                bounds(),
                0x2000,
                8,
                UserAccess::Execute,
                &table,
            ),
            Err(UserAccessError::NotExecutable)
        );
    }

    #[test]
    fn rejects_writable_executable_pages_even_for_reads() {
        let mut table = TestPageTable::new();
        table.map(0x2000, UserPagePermissions::new(true, true, true));

        assert_eq!(
            validate_user_buffer_access(
                bounds(),
                0x2000,
                8,
                UserAccess::Read,
                &table,
            ),
            Err(UserAccessError::WritableExecutablePage)
        );
    }

}
