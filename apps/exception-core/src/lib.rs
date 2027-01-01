#![no_std]

/// Decoded architecture-defined fields in an x86_64 page-fault error code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageFaultFlags {
    pub protection_violation: bool,
    pub caused_by_write: bool,
    pub user_mode: bool,
    pub malformed_page_table: bool,
    pub instruction_fetch: bool,
    pub protection_key: bool,
    pub shadow_stack: bool,
    pub sgx: bool,
    pub rmp: bool,
}

impl PageFaultFlags {
    /// Decodes the defined x86_64 page-fault bits and ignores reserved bits.
    pub const fn decode(error_code: u64) -> Self {
        Self {
            protection_violation: error_code & (1 << 0) != 0,
            caused_by_write: error_code & (1 << 1) != 0,
            user_mode: error_code & (1 << 2) != 0,
            malformed_page_table: error_code & (1 << 3) != 0,
            instruction_fetch: error_code & (1 << 4) != 0,
            protection_key: error_code & (1 << 5) != 0,
            shadow_stack: error_code & (1 << 6) != 0,
            sgx: error_code & (1 << 15) != 0,
            rmp: error_code & (1 << 31) != 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PageFaultFlags;

    #[test]
    fn zero_error_code_means_not_present_supervisor_read() {
        assert_eq!(PageFaultFlags::decode(0), PageFaultFlags::default());
    }

    #[test]
    fn decodes_common_not_present_user_write_fault() {
        let flags = PageFaultFlags::decode((1 << 1) | (1 << 2));
        assert!(!flags.protection_violation);
        assert!(flags.caused_by_write);
        assert!(flags.user_mode);
        assert!(!flags.instruction_fetch);
    }

    #[test]
    fn decodes_supervisor_protection_violation_on_instruction_fetch() {
        let flags = PageFaultFlags::decode((1 << 0) | (1 << 4));
        assert!(flags.protection_violation);
        assert!(!flags.user_mode);
        assert!(flags.instruction_fetch);
        assert!(!flags.caused_by_write);
    }

    #[test]
    fn decodes_all_extended_architecture_flags() {
        let bits = (1 << 3) | (1 << 5) | (1 << 6) | (1 << 15) | (1 << 31);
        let flags = PageFaultFlags::decode(bits);
        assert!(flags.malformed_page_table);
        assert!(flags.protection_key);
        assert!(flags.shadow_stack);
        assert!(flags.sgx);
        assert!(flags.rmp);
    }

    #[test]
    fn reserved_bits_do_not_change_decoded_flags() {
        let flags = PageFaultFlags::decode((1 << 8) | (1 << 30));
        assert_eq!(flags, PageFaultFlags::default());
    }
}
