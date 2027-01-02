use alloc::vec::Vec;

use rustos_acpi_core::{
    AcpiError, Madt, MadtSummary, RootTable, RootTableKind, Rsdp, Sdt, SdtHeader,
    MAX_RSDP_LENGTH, MAX_SDT_LENGTH, RSDP_V2_FIXED_LENGTH, SDT_HEADER_LENGTH,
};
use rustos_memory_core::MemoryRegion;

const EBDA_POINTER_PHYSICAL: u64 = 0x40E;
const EBDA_MIN: u64 = 0x400;
const EBDA_LIMIT: u64 = 0xA0000;
const EBDA_SCAN_BYTES: u64 = 1024;
const BIOS_SCAN_START: u64 = 0xE0000;
const BIOS_SCAN_END: u64 = 0x100000;
const RSDP_ALIGNMENT: u64 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcpiDiscoveryError {
    RsdpNotFound,
    PhysicalRangeUnavailable,
    PhysicalAddressOverflow,
    NonCanonicalVirtualAddress,
    InvalidRsdp(AcpiError),
    MissingRootTable,
    InvalidRootTable(AcpiError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpiInfo {
    pub rsdp_address: u64,
    pub revision: u8,
    pub root_kind: RootTableKind,
    pub root_table_address: u64,
    pub root_entry_count: usize,
    pub valid_table_count: u16,
    pub invalid_table_count: u16,
    pub madt_address: Option<u64>,
    pub madt: Option<MadtSummary>,
    pub fadt_address: Option<u64>,
}

impl AcpiInfo {
    pub const fn root_name(self) -> &'static str {
        match self.root_kind {
            RootTableKind::Rsdt => "RSDT",
            RootTableKind::Xsdt => "XSDT",
        }
    }
}

/// Discovers and validates firmware ACPI tables through the bootloader's
/// read-only dynamic physical-memory mapping.
///
/// No chipset registers are written and neither the local APIC nor I/O APIC
/// is enabled. Every physical read must fit inside one bootloader memory-map
/// region before it is translated through the physical-memory offset.
pub fn discover(
    physical_memory_offset: u64,
    memory_regions: &[MemoryRegion],
) -> Result<AcpiInfo, AcpiDiscoveryError> {
    let (rsdp_address, rsdp) =
        find_rsdp(physical_memory_offset, memory_regions)?;
    let (root_kind, root_table_address) =
        rsdp.root_table().ok_or(AcpiDiscoveryError::MissingRootTable)?;

    let root_bytes = read_sdt(
        physical_memory_offset,
        memory_regions,
        root_table_address,
    )
    .map_err(AcpiDiscoveryError::InvalidRootTable)?;
    let root = RootTable::parse(&root_bytes, root_kind)
        .map_err(AcpiDiscoveryError::InvalidRootTable)?;

    let root_entry_count = root.entry_count();
    let mut valid_table_count = 0_u16;
    let mut invalid_table_count = 0_u16;
    let mut madt_address = None;
    let mut madt_summary = None;
    let mut fadt_address = None;

    for table_address in root.entries() {
        if table_address == 0 {
            invalid_table_count = invalid_table_count.saturating_add(1);
            continue;
        }

        let bytes = match read_sdt(physical_memory_offset, memory_regions, table_address) {
            Ok(bytes) => bytes,
            Err(_) => {
                invalid_table_count = invalid_table_count.saturating_add(1);
                continue;
            }
        };
        let table = match Sdt::parse(&bytes) {
            Ok(table) => table,
            Err(_) => {
                invalid_table_count = invalid_table_count.saturating_add(1);
                continue;
            }
        };

        valid_table_count = valid_table_count.saturating_add(1);
        match &table.header().signature {
            b"APIC" if madt_summary.is_none() => {
                if let Ok(madt) = Madt::parse(&bytes) {
                    madt_address = Some(table_address);
                    madt_summary = Some(madt.summary());
                } else {
                    invalid_table_count = invalid_table_count.saturating_add(1);
                }
            }
            b"FACP" if fadt_address.is_none() => {
                // A valid FADT is recorded but not acted on. Power-management
                // register access is intentionally a separate, later driver.
                fadt_address = Some(table_address);
            }
            _ => {}
        }
    }

    Ok(AcpiInfo {
        rsdp_address,
        revision: rsdp.revision,
        root_kind,
        root_table_address,
        root_entry_count,
        valid_table_count,
        invalid_table_count,
        madt_address,
        madt: madt_summary,
        fadt_address,
    })
}

fn find_rsdp(
    physical_memory_offset: u64,
    memory_regions: &[MemoryRegion],
) -> Result<(u64, Rsdp), AcpiDiscoveryError> {
    let mut ebda_segment = [0_u8; 2];
    if read_physical(
        physical_memory_offset,
        memory_regions,
        EBDA_POINTER_PHYSICAL,
        &mut ebda_segment,
    )
    .is_ok()
    {
        let start = u64::from(u16::from_le_bytes(ebda_segment)) * 16;
        if (EBDA_MIN..EBDA_LIMIT).contains(&start) {
            let end = start
                .saturating_add(EBDA_SCAN_BYTES)
                .min(EBDA_LIMIT);
            if let Some(found) = scan_rsdp_range(
                physical_memory_offset,
                memory_regions,
                start,
                end,
            ) {
                return Ok(found);
            }
        }
    }

    scan_rsdp_range(
        physical_memory_offset,
        memory_regions,
        BIOS_SCAN_START,
        BIOS_SCAN_END,
    )
    .ok_or(AcpiDiscoveryError::RsdpNotFound)
}

fn scan_rsdp_range(
    physical_memory_offset: u64,
    memory_regions: &[MemoryRegion],
    start: u64,
    end: u64,
) -> Option<(u64, Rsdp)> {
    let aligned_start = start.checked_add(RSDP_ALIGNMENT - 1)? & !(RSDP_ALIGNMENT - 1);
    let mut candidate = aligned_start;

    while candidate
        .checked_add(RSDP_V2_FIXED_LENGTH as u64)
        .is_some_and(|candidate_end| candidate_end <= end)
    {
        let mut prefix = [0_u8; RSDP_V2_FIXED_LENGTH];
        if read_physical(
            physical_memory_offset,
            memory_regions,
            candidate,
            &mut prefix,
        )
        .is_ok()
            && &prefix[..8] == b"RSD PTR "
        {
            if let Ok(length) = Rsdp::required_length(&prefix) {
                let mut bytes = [0_u8; MAX_RSDP_LENGTH];
                if read_physical(
                    physical_memory_offset,
                    memory_regions,
                    candidate,
                    &mut bytes[..length],
                )
                .is_ok()
                {
                    if let Ok(rsdp) = Rsdp::parse(&bytes[..length]) {
                        return Some((candidate, rsdp));
                    }
                }
            }
        }

        candidate = candidate.checked_add(RSDP_ALIGNMENT)?;
    }

    None
}

fn read_sdt(
    physical_memory_offset: u64,
    memory_regions: &[MemoryRegion],
    physical_address: u64,
) -> Result<Vec<u8>, AcpiError> {
    let mut header_bytes = [0_u8; SDT_HEADER_LENGTH];
    read_physical(
        physical_memory_offset,
        memory_regions,
        physical_address,
        &mut header_bytes,
    )
    .map_err(|_| AcpiError::InvalidAddress)?;

    let header = SdtHeader::parse(&header_bytes)?;
    if header.length > MAX_SDT_LENGTH {
        return Err(AcpiError::InvalidLength);
    }

    let mut bytes = alloc::vec![0_u8; header.length];
    read_physical(
        physical_memory_offset,
        memory_regions,
        physical_address,
        &mut bytes,
    )
    .map_err(|_| AcpiError::InvalidAddress)?;
    Ok(bytes)
}

fn read_physical(
    physical_memory_offset: u64,
    memory_regions: &[MemoryRegion],
    physical_address: u64,
    output: &mut [u8],
) -> Result<(), AcpiDiscoveryError> {
    if output.is_empty() {
        return Ok(());
    }

    let length = u64::try_from(output.len())
        .map_err(|_| AcpiDiscoveryError::PhysicalAddressOverflow)?;
    let end = physical_address
        .checked_add(length)
        .ok_or(AcpiDiscoveryError::PhysicalAddressOverflow)?;

    let mapped_by_bootloader = memory_regions
        .iter()
        .any(|region| physical_address >= region.start && end <= region.end);
    if !mapped_by_bootloader {
        return Err(AcpiDiscoveryError::PhysicalRangeUnavailable);
    }

    let virtual_address = physical_memory_offset
        .checked_add(physical_address)
        .ok_or(AcpiDiscoveryError::PhysicalAddressOverflow)?;
    if !is_canonical_x86_64(virtual_address) {
        return Err(AcpiDiscoveryError::NonCanonicalVirtualAddress);
    }

    // SAFETY: the bootloader's dynamic physical-memory mapping is active;
    // the complete physical range was checked against its firmware memory map,
    // the translated address is canonical, and output is a separate kernel
    // buffer. This function only copies bytes and never writes to firmware RAM.
    unsafe {
        core::ptr::copy_nonoverlapping(
            virtual_address as *const u8,
            output.as_mut_ptr(),
            output.len(),
        );
    }

    Ok(())
}

fn is_canonical_x86_64(address: u64) -> bool {
    let sign_bit = (address >> 47) & 1;
    let upper = address >> 48;
    (sign_bit == 0 && upper == 0) || (sign_bit == 1 && upper == 0xFFFF)
}
