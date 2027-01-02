#![no_std]

/// ACPI Root System Description Pointer signature.
pub const RSDP_SIGNATURE: &[u8; 8] = b"RSD PTR ";
pub const RSDP_V1_LENGTH: usize = 20;
pub const RSDP_V2_FIXED_LENGTH: usize = 36;
pub const MAX_RSDP_LENGTH: usize = 256;
pub const MAX_SDT_LENGTH: usize = 64 * 1024;
pub const SDT_HEADER_LENGTH: usize = 36;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcpiError {
    Truncated,
    BadSignature,
    ChecksumMismatch,
    InvalidLength,
    UnsupportedRootSignature,
    MisalignedRootEntries,
    InvalidMadtEntry,
    InvalidAddress,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rsdp {
    pub revision: u8,
    pub rsdt_address: u32,
    pub xsdt_address: u64,
    pub length: usize,
}

impl Rsdp {
    /// Returns the declared RSDP length after validating the fixed signature
    /// and fixed-field bounds. The checksum is checked by parse().
    pub fn required_length(prefix: &[u8]) -> Result<usize, AcpiError> {
        if prefix.len() < RSDP_V1_LENGTH {
            return Err(AcpiError::Truncated);
        }
        if &prefix[..8] != RSDP_SIGNATURE {
            return Err(AcpiError::BadSignature);
        }

        let revision = prefix[15];
        if revision < 2 {
            return Ok(RSDP_V1_LENGTH);
        }

        if prefix.len() < 24 {
            return Err(AcpiError::Truncated);
        }
        let length = read_u32(prefix, 20)? as usize;
        if !(RSDP_V2_FIXED_LENGTH..=MAX_RSDP_LENGTH).contains(&length) {
            return Err(AcpiError::InvalidLength);
        }
        Ok(length)
    }

    /// Parses and checksum-validates an ACPI 1.0 or ACPI 2.0+ RSDP.
    pub fn parse(bytes: &[u8]) -> Result<Self, AcpiError> {
        let length = Self::required_length(bytes)?;
        if bytes.len() < length {
            return Err(AcpiError::Truncated);
        }
        if checksum(&bytes[..RSDP_V1_LENGTH]) != 0 {
            return Err(AcpiError::ChecksumMismatch);
        }

        let revision = bytes[15];
        let rsdt_address = read_u32(bytes, 16)?;
        if revision < 2 {
            return Ok(Self {
                revision,
                rsdt_address,
                xsdt_address: 0,
                length,
            });
        }

        if checksum(&bytes[..length]) != 0 {
            return Err(AcpiError::ChecksumMismatch);
        }

        Ok(Self {
            revision,
            rsdt_address,
            xsdt_address: read_u64(bytes, 24)?,
            length,
        })
    }

    /// Selects XSDT when available, otherwise the legacy RSDT.
    pub const fn root_table(self) -> Option<(RootTableKind, u64)> {
        if self.revision >= 2 && self.xsdt_address != 0 {
            Some((RootTableKind::Xsdt, self.xsdt_address))
        } else if self.rsdt_address != 0 {
            Some((RootTableKind::Rsdt, self.rsdt_address as u64))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdtHeader {
    pub signature: [u8; 4],
    pub length: usize,
    pub revision: u8,
}

impl SdtHeader {
    pub fn parse(bytes: &[u8]) -> Result<Self, AcpiError> {
        if bytes.len() < SDT_HEADER_LENGTH {
            return Err(AcpiError::Truncated);
        }

        let length = read_u32(bytes, 4)? as usize;
        if !(SDT_HEADER_LENGTH..=MAX_SDT_LENGTH).contains(&length) {
            return Err(AcpiError::InvalidLength);
        }

        let mut signature = [0_u8; 4];
        signature.copy_from_slice(&bytes[..4]);
        Ok(Self {
            signature,
            length,
            revision: bytes[8],
        })
    }
}

/// A validated ACPI System Description Table borrowed from its backing bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sdt<'a> {
    header: SdtHeader,
    bytes: &'a [u8],
}

impl<'a> Sdt<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, AcpiError> {
        Self::parse_expected(bytes, None)
    }

    pub fn parse_expected(
        bytes: &'a [u8],
        expected_signature: Option<&[u8; 4]>,
    ) -> Result<Self, AcpiError> {
        let header = SdtHeader::parse(bytes)?;
        if bytes.len() < header.length {
            return Err(AcpiError::Truncated);
        }
        if expected_signature.is_some_and(|expected| &header.signature != expected) {
            return Err(AcpiError::BadSignature);
        }

        let bytes = &bytes[..header.length];
        if checksum(bytes) != 0 {
            return Err(AcpiError::ChecksumMismatch);
        }

        Ok(Self { header, bytes })
    }

    pub const fn header(&self) -> SdtHeader {
        self.header
    }

    /// Returns the table payload after the common 36-byte SDT header.
    pub fn payload(&self) -> &'a [u8] {
        &self.bytes[SDT_HEADER_LENGTH..]
    }

    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootTableKind {
    Rsdt,
    Xsdt,
}

impl RootTableKind {
    pub const fn signature(self) -> &'static [u8; 4] {
        match self {
            Self::Rsdt => b"RSDT",
            Self::Xsdt => b"XSDT",
        }
    }

    pub const fn entry_width(self) -> usize {
        match self {
            Self::Rsdt => 4,
            Self::Xsdt => 8,
        }
    }
}

/// A validated RSDT or XSDT. Entries are physical addresses and are not
/// dereferenced by this crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootTable<'a> {
    table: Sdt<'a>,
    kind: RootTableKind,
}

impl<'a> RootTable<'a> {
    pub fn parse(bytes: &'a [u8], kind: RootTableKind) -> Result<Self, AcpiError> {
        let table = Sdt::parse_expected(bytes, Some(kind.signature()))?;
        if table.payload().len() % kind.entry_width() != 0 {
            return Err(AcpiError::MisalignedRootEntries);
        }
        Ok(Self { table, kind })
    }

    pub const fn kind(&self) -> RootTableKind {
        self.kind
    }

    pub fn entry_count(&self) -> usize {
        self.table.payload().len() / self.kind.entry_width()
    }

    pub fn entries(&self) -> RootTableEntries<'a> {
        RootTableEntries {
            bytes: self.table.payload(),
            width: self.kind.entry_width(),
            offset: 0,
        }
    }
}

pub struct RootTableEntries<'a> {
    bytes: &'a [u8],
    width: usize,
    offset: usize,
}

impl Iterator for RootTableEntries<'_> {
    type Item = u64;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset >= self.bytes.len() {
            return None;
        }
        let offset = self.offset;
        self.offset += self.width;

        if self.width == 4 {
            read_u32(self.bytes, offset).ok().map(u64::from)
        } else {
            read_u64(self.bytes, offset).ok()
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = (self.bytes.len() - self.offset) / self.width;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for RootTableEntries<'_> {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MadtSummary {
    pub local_apic_address: u64,
    pub flags: u32,
    pub local_apic_count: u16,
    pub io_apic_count: u16,
    pub interrupt_override_count: u16,
    pub nmi_source_count: u16,
    pub x2apic_count: u16,
    pub local_apic_address_override: Option<u64>,
}

impl MadtSummary {
    pub const fn legacy_pic_compatible(self) -> bool {
        self.flags & 1 != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MadtEntry<'a> {
    pub kind: u8,
    pub bytes: &'a [u8],
}

impl MadtEntry<'_> {
    pub const fn length(&self) -> usize {
        self.bytes.len()
    }
}

/// A validated Multiple APIC Description Table (MADT).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Madt<'a> {
    table: Sdt<'a>,
    local_apic_address: u32,
    flags: u32,
    entries: &'a [u8],
}

impl<'a> Madt<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, AcpiError> {
        let table = Sdt::parse_expected(bytes, Some(b"APIC"))?;
        let payload = table.payload();
        if payload.len() < 8 {
            return Err(AcpiError::Truncated);
        }

        let entries = &payload[8..];
        validate_madt_entries(entries)?;
        Ok(Self {
            table,
            local_apic_address: read_u32(payload, 0)?,
            flags: read_u32(payload, 4)?,
            entries,
        })
    }

    pub const fn local_apic_address(&self) -> u32 {
        self.local_apic_address
    }

    pub const fn flags(&self) -> u32 {
        self.flags
    }

    pub const fn table_revision(&self) -> u8 {
        self.table.header().revision
    }

    pub fn entries(&self) -> MadtEntries<'a> {
        MadtEntries {
            bytes: self.entries,
            offset: 0,
        }
    }

    pub fn summary(&self) -> MadtSummary {
        let mut summary = MadtSummary {
            local_apic_address: self.local_apic_address as u64,
            flags: self.flags,
            local_apic_count: 0,
            io_apic_count: 0,
            interrupt_override_count: 0,
            nmi_source_count: 0,
            x2apic_count: 0,
            local_apic_address_override: None,
        };

        for entry in self.entries() {
            match entry.kind {
                0 => summary.local_apic_count = summary.local_apic_count.saturating_add(1),
                1 => summary.io_apic_count = summary.io_apic_count.saturating_add(1),
                2 => summary.interrupt_override_count =
                    summary.interrupt_override_count.saturating_add(1),
                3 => summary.nmi_source_count = summary.nmi_source_count.saturating_add(1),
                5 => {
                    if let Ok(address) = read_u64(entry.bytes, 4) {
                        summary.local_apic_address_override = Some(address);
                        summary.local_apic_address = address;
                    }
                }
                9 => summary.x2apic_count = summary.x2apic_count.saturating_add(1),
                _ => {}
            }
        }

        summary
    }
}

pub struct MadtEntries<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Iterator for MadtEntries<'a> {
    type Item = MadtEntry<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset >= self.bytes.len() {
            return None;
        }
        let length = *self.bytes.get(self.offset + 1)? as usize;
        let end = self.offset.checked_add(length)?;
        let bytes = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(MadtEntry {
            kind: bytes[0],
            bytes,
        })
    }
}

impl ExactSizeIterator for MadtEntries<'_> {
    fn len(&self) -> usize {
        let mut offset = self.offset;
        let mut count = 0usize;
        while offset < self.bytes.len() {
            let Some(length) = self.bytes.get(offset + 1).map(|value| *value as usize) else {
                break;
            };
            let Some(end) = offset.checked_add(length) else {
                break;
            };
            if length < 2 || end > self.bytes.len() {
                break;
            }
            count += 1;
            offset = end;
        }
        count
    }
}

fn validate_madt_entries(bytes: &[u8]) -> Result<(), AcpiError> {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let header = bytes.get(offset..offset + 2).ok_or(AcpiError::InvalidMadtEntry)?;
        let kind = header[0];
        let length = header[1] as usize;
        let end = offset.checked_add(length).ok_or(AcpiError::InvalidMadtEntry)?;
        if length < 2 || end > bytes.len() {
            return Err(AcpiError::InvalidMadtEntry);
        }

        let minimum = match kind {
            0 => 8,
            1 => 12,
            2 => 10,
            3 => 8,
            4 => 6,
            5 => 12,
            6 => 16,
            7 => 16,
            8 => 16,
            9 => 16,
            10 => 12,
            _ => 2,
        };
        if length < minimum {
            return Err(AcpiError::InvalidMadtEntry);
        }
        offset = end;
    }
    Ok(())
}

pub fn checksum(bytes: &[u8]) -> u8 {
    bytes
        .iter()
        .fold(0_u8, |sum, byte| sum.wrapping_add(*byte))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, AcpiError> {
    let end = offset.checked_add(4).ok_or(AcpiError::InvalidLength)?;
    let field = bytes.get(offset..end).ok_or(AcpiError::Truncated)?;
    Ok(u32::from_le_bytes([field[0], field[1], field[2], field[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, AcpiError> {
    let end = offset.checked_add(8).ok_or(AcpiError::InvalidLength)?;
    let field = bytes.get(offset..end).ok_or(AcpiError::Truncated)?;
    Ok(u64::from_le_bytes([
        field[0], field[1], field[2], field[3],
        field[4], field[5], field[6], field[7],
    ]))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec;
    use std::vec::Vec;
    use super::{
        AcpiError, Madt, RootTable, RootTableKind, Rsdp, Sdt, checksum, SDT_HEADER_LENGTH,
    };

    fn fix_sdt_checksum(bytes: &mut [u8]) {
        bytes[9] = 0;
        bytes[9] = 0_u8.wrapping_sub(checksum(bytes));
    }

    fn sdt(signature: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let length = SDT_HEADER_LENGTH + payload.len();
        let mut bytes = vec![0_u8; length];
        bytes[..4].copy_from_slice(signature);
        bytes[4..8].copy_from_slice(&(length as u32).to_le_bytes());
        bytes[8] = 1;
        bytes[10..16].copy_from_slice(b"RUSTOS");
        bytes[16..24].copy_from_slice(b"ACPItest");
        bytes[24..28].copy_from_slice(&1_u32.to_le_bytes());
        bytes[28..32].copy_from_slice(b"RUST");
        bytes[32..36].copy_from_slice(&1_u32.to_le_bytes());
        bytes[36..].copy_from_slice(payload);
        fix_sdt_checksum(&mut bytes);
        bytes
    }

    #[test]
    fn parses_and_validates_acpi_v1_rsdp() {
        let mut bytes = [0_u8; 20];
        bytes[..8].copy_from_slice(b"RSD PTR ");
        bytes[9..15].copy_from_slice(b"RUSTOS");
        bytes[15] = 0;
        bytes[16..20].copy_from_slice(&0x1234_5000_u32.to_le_bytes());
        bytes[8] = 0_u8.wrapping_sub(checksum(&bytes));
        let parsed = Rsdp::parse(&bytes).unwrap();
        assert_eq!(parsed.revision, 0);
        assert_eq!(parsed.rsdt_address, 0x1234_5000);
        assert_eq!(parsed.xsdt_address, 0);
    }

    #[test]
    fn parses_and_validates_acpi_v2_rsdp() {
        let mut bytes = [0_u8; 36];
        bytes[..8].copy_from_slice(b"RSD PTR ");
        bytes[9..15].copy_from_slice(b"RUSTOS");
        bytes[15] = 2;
        bytes[16..20].copy_from_slice(&0x1234_5000_u32.to_le_bytes());
        bytes[20..24].copy_from_slice(&36_u32.to_le_bytes());
        bytes[24..32].copy_from_slice(&0x1_1234_5000_u64.to_le_bytes());
        bytes[8] = 0_u8.wrapping_sub(checksum(&bytes[..20]));
        bytes[32] = 0_u8.wrapping_sub(checksum(&bytes));
        let parsed = Rsdp::parse(&bytes).unwrap();
        assert_eq!(parsed.revision, 2);
        assert_eq!(parsed.xsdt_address, 0x1_1234_5000);
        assert_eq!(parsed.root_table(), Some((RootTableKind::Xsdt, 0x1_1234_5000)));
    }

    #[test]
    fn rejects_bad_rsdp_checksum_and_oversized_length() {
        let mut bytes = [0_u8; 36];
        bytes[..8].copy_from_slice(b"RSD PTR ");
        bytes[15] = 2;
        bytes[20..24].copy_from_slice(&36_u32.to_le_bytes());
        assert_eq!(Rsdp::parse(&bytes), Err(AcpiError::ChecksumMismatch));
        bytes[20..24].copy_from_slice(&((super::MAX_RSDP_LENGTH + 1) as u32).to_le_bytes());
        assert_eq!(Rsdp::required_length(&bytes), Err(AcpiError::InvalidLength));
    }

    #[test]
    fn validates_sdt_header_length_and_checksum() {
        let mut table = sdt(b"TEST", b"bounded table");
        assert_eq!(Sdt::parse_expected(&table, Some(b"TEST")).unwrap().payload(), b"bounded table");
        table[9] ^= 0x80;
        assert_eq!(Sdt::parse(&table), Err(AcpiError::ChecksumMismatch));
    }

    #[test]
    fn parses_xsdt_physical_addresses_without_truncation() {
        let entries = [0x1234_5678_9ABC_DEF0_u64, 0xFEDC_BA98_7654_3210_u64];
        let mut payload = Vec::new();
        for address in entries {
            payload.extend_from_slice(&address.to_le_bytes());
        }
        let table = sdt(b"XSDT", &payload);
        let root = RootTable::parse(&table, RootTableKind::Xsdt).unwrap();
        assert_eq!(root.entry_count(), 2);
        assert_eq!(root.entries().collect::<Vec<_>>(), entries);
    }

    #[test]
    fn rejects_root_table_payload_with_partial_entry() {
        let table = sdt(b"XSDT", &[1, 2, 3]);
        assert_eq!(
            RootTable::parse(&table, RootTableKind::Xsdt),
            Err(AcpiError::MisalignedRootEntries)
        );
    }

    #[test]
    fn parses_madt_local_apic_and_io_apic_records() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&0xFEE0_0000_u32.to_le_bytes());
        payload.extend_from_slice(&1_u32.to_le_bytes());
        payload.extend_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
        payload.extend_from_slice(&[1, 12, 2, 0, 0, 0, 0xC0, 0xFE, 0, 0, 0, 0]);
        let table = sdt(b"APIC", &payload);
        let madt = Madt::parse(&table).unwrap();
        let summary = madt.summary();
        assert_eq!(summary.local_apic_address, 0xFEE0_0000);
        assert_eq!(summary.local_apic_count, 1);
        assert_eq!(summary.io_apic_count, 1);
        assert!(summary.legacy_pic_compatible());
    }

    #[test]
    fn rejects_malformed_madt_entry_lengths() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&0xFEE0_0000_u32.to_le_bytes());
        payload.extend_from_slice(&0_u32.to_le_bytes());
        payload.extend_from_slice(&[1, 1]);
        let table = sdt(b"APIC", &payload);
        assert_eq!(Madt::parse(&table), Err(AcpiError::InvalidMadtEntry));
    }

    #[test]
    fn rejects_known_madt_records_shorter_than_specified_minimum() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&0xFEE0_0000_u32.to_le_bytes());
        payload.extend_from_slice(&0_u32.to_le_bytes());
        payload.extend_from_slice(&[1, 8, 2, 0, 0, 0, 0, 0]);
        let table = sdt(b"APIC", &payload);
        assert_eq!(Madt::parse(&table), Err(AcpiError::InvalidMadtEntry));
    }
}
