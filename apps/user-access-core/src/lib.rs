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
}
