#![no_std]

//! Early CPU memory protections for the RustOS kernel.
//!
//! NX and supervisor write-protect are mandatory. SMEP and SMAP are enabled
//! when the processor advertises them. User mappings remain disabled until
//! the kernel has explicit, audited user-memory access helpers.

use core::arch::x86_64::{__cpuid, __cpuid_count};

const EFER_MSR: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;
const CR0_WP: u64 = 1 << 16;
const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;

/// CPU memory-protection state enabled during early boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecurityFeatures {
    pub nx: bool,
    pub supervisor_write_protect: bool,
    pub smep: bool,
    pub smap: bool,
}

/// Errors that prevent the kernel from establishing its minimum memory policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecurityError {
    ExtendedCpuidUnavailable,
    NxUnsupported,
    NxEnableFailed,
    WriteProtectEnableFailed,
}

/// Enables mandatory protection and any supported supervisor access controls.
///
/// NX and CR0.WP are mandatory: RustOS refuses to continue if it cannot keep
/// data pages non-executable and protect read-only pages from kernel writes.
/// SMEP/SMAP are optional CPU features and are enabled only when advertised.
pub fn initialize() -> Result<SecurityFeatures, SecurityError> {
    let extended_max = unsafe { __cpuid(0x8000_0000) }.eax;
    if extended_max < 0x8000_0001 {
        return Err(SecurityError::ExtendedCpuidUnavailable);
    }

    let extended_features = unsafe { __cpuid(0x8000_0001) };
    if extended_features.edx & (1 << 20) == 0 {
        return Err(SecurityError::NxUnsupported);
    }

    let efer = read_msr(EFER_MSR);
    write_msr(EFER_MSR, efer | EFER_NXE);
    if read_msr(EFER_MSR) & EFER_NXE == 0 {
        return Err(SecurityError::NxEnableFailed);
    }

    let cr0 = read_cr0();
    write_cr0(cr0 | CR0_WP);
    if read_cr0() & CR0_WP == 0 {
        return Err(SecurityError::WriteProtectEnableFailed);
    }

    let max_basic = unsafe { __cpuid(0) }.eax;
    let (smep, smap) = if max_basic >= 7 {
        let structured_features = unsafe { __cpuid_count(7, 0) };
        (
            structured_features.ebx & (1 << 7) != 0,
            structured_features.ebx & (1 << 20) != 0,
        )
    } else {
        (false, false)
    };

    let mut cr4 = read_cr4();
    if smep {
        cr4 |= CR4_SMEP;
    }
    if smap {
        cr4 |= CR4_SMAP;
    }
    write_cr4(cr4);

    let enabled_cr4 = read_cr4();
    let smep_enabled = smep && enabled_cr4 & CR4_SMEP != 0;
    let smap_enabled = smap && enabled_cr4 & CR4_SMAP != 0;

    Ok(SecurityFeatures {
        nx: true,
        supervisor_write_protect: true,
        smep: smep_enabled,
        smap: smap_enabled,
    })
}

fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: EFER is a documented x86_64 MSR and the CPU feature was checked.
    unsafe {
        core::arch::asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        );
    }
    ((high as u64) << 32) | low as u64
}

fn write_msr(msr: u32, value: u64) {
    // SAFETY: caller supplies the EFER MSR and preserves all unrelated bits.
    unsafe {
        core::arch::asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nomem, nostack, preserves_flags),
        );
    }
}

fn read_cr0() -> u64 {
    let value: u64;
    // SAFETY: reading CR0 is permitted at kernel privilege level.
    unsafe {
        core::arch::asm!(
            "mov {}, cr0",
            out(reg) value,
            options(nomem, nostack, preserves_flags),
        );
    }
    value
}

fn write_cr0(value: u64) {
    // SAFETY: only CR0.WP is changed; all other control bits are preserved.
    unsafe {
        core::arch::asm!(
            "mov cr0, {}",
            in(reg) value,
            options(nomem, nostack, preserves_flags),
        );
    }
}

fn read_cr4() -> u64 {
    let value: u64;
    // SAFETY: reading CR4 is permitted at kernel privilege level.
    unsafe {
        core::arch::asm!(
            "mov {}, cr4",
            out(reg) value,
            options(nomem, nostack, preserves_flags),
        );
    }
    value
}

fn write_cr4(value: u64) {
    // SAFETY: only advertised SMEP/SMAP bits are added; other bits are preserved.
    unsafe {
        core::arch::asm!(
            "mov cr4, {}",
            in(reg) value,
            options(nomem, nostack, preserves_flags),
        );
    }
}
