use core::arch::x86_64::{__cpuid, __cpuid_count};
use core::fmt::Write;
use core::str;

/// CPU identity and features discovered directly through CPUID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuInfo {
    pub vendor: [u8; 12],
    pub brand: [u8; 48],
    pub family: u16,
    pub model: u16,
    pub stepping: u8,
    pub maximum_addressable_logical_processor_ids: u8,
    pub physical_address_bits: u8,
    pub long_mode: bool,
    pub nx: bool,
    pub sse2: bool,
    pub sse3: bool,
    pub ssse3: bool,
    pub sse41: bool,
    pub sse42: bool,
    pub avx_hardware: bool,
    pub avx2_hardware: bool,
    pub smep_hardware: bool,
    pub smap_hardware: bool,
    pub invariant_tsc: bool,
    pub hypervisor_present: bool,
}

impl CpuInfo {
    /// Detects the processor without heap allocation or device initialization.
    pub fn detect() -> Self {
        // SAFETY: CPUID is available on every x86_64 processor.
        let basic = unsafe { __cpuid(0) };
        let max_basic_leaf = basic.eax;
        let mut vendor = [0_u8; 12];
        vendor[0..4].copy_from_slice(&basic.ebx.to_le_bytes());
        vendor[4..8].copy_from_slice(&basic.edx.to_le_bytes());
        vendor[8..12].copy_from_slice(&basic.ecx.to_le_bytes());

        // SAFETY: the extended maximum leaf is a standard CPUID query.
        let max_extended_leaf = unsafe { __cpuid(0x8000_0000) }.eax;
        let mut brand = [0_u8; 48];
        if max_extended_leaf >= 0x8000_0004 {
            for index in 0..3 {
                // SAFETY: all three brand-string leaves are supported above.
                let leaf = unsafe { __cpuid(0x8000_0002 + index) };
                let words = [leaf.eax, leaf.ebx, leaf.ecx, leaf.edx];
                for (word_index, word) in words.iter().enumerate() {
                    let start = index as usize * 16 + word_index * 4;
                    brand[start..start + 4].copy_from_slice(&word.to_le_bytes());
                }
            }
        }

        let (leaf_one_eax, leaf_one_ebx, leaf_one_ecx, leaf_one_edx) =
            if max_basic_leaf >= 1 {
                // SAFETY: basic leaf one is supported by this processor.
                let leaf = unsafe { __cpuid(1) };
                (leaf.eax, leaf.ebx, leaf.ecx, leaf.edx)
            } else {
                (0, 0, 0, 0)
            };
        let (extended_edx, extended_ecx) = if max_extended_leaf >= 0x8000_0001 {
            // SAFETY: extended feature leaf is supported above.
            let leaf = unsafe { __cpuid(0x8000_0001) };
            (leaf.edx, leaf.ecx)
        } else {
            (0, 0)
        };
        let structured_ebx = if max_basic_leaf >= 7 {
            // SAFETY: structured feature leaf zero is supported above.
            unsafe { __cpuid_count(7, 0) }.ebx
        } else {
            0
        };

        let (family, model, stepping) = decode_family_model(leaf_one_eax);
        let invariant_tsc = if max_extended_leaf >= 0x8000_0007 {
            // SAFETY: invariant TSC leaf is supported above.
            unsafe { __cpuid(0x8000_0007) }.edx & (1 << 8) != 0
        } else {
            false
        };

        let physical_address_bits = if max_extended_leaf >= 0x8000_0008 {
            // SAFETY: address-width leaf is supported above.
            (unsafe { __cpuid(0x8000_0008) }.eax & 0xFF) as u8
        } else {
            36
        };

        Self {
            vendor,
            brand,
            family,
            model,
            stepping,
            maximum_addressable_logical_processor_ids: ((leaf_one_ebx >> 16) & 0xFF) as u8,
            physical_address_bits,
            long_mode: extended_edx & (1 << 29) != 0,
            nx: extended_edx & (1 << 20) != 0,
            sse2: leaf_one_edx & (1 << 26) != 0,
            sse3: leaf_one_ecx & (1 << 0) != 0,
            ssse3: leaf_one_ecx & (1 << 9) != 0,
            sse41: leaf_one_ecx & (1 << 19) != 0,
            sse42: leaf_one_ecx & (1 << 20) != 0,
            avx_hardware: leaf_one_ecx & (1 << 28) != 0,
            avx2_hardware: structured_ebx & (1 << 5) != 0,
            smep_hardware: structured_ebx & (1 << 7) != 0,
            smap_hardware: structured_ebx & (1 << 20) != 0,
            invariant_tsc,
            hypervisor_present: leaf_one_ecx & (1 << 31) != 0,
        }
    }

    /// Writes a concise hardware report without allocating memory.
    pub fn report(&self, output: &mut impl Write) {
        let vendor = str::from_utf8(&self.vendor).unwrap_or("Unknown");
        let brand = str::from_utf8(&self.brand)
            .unwrap_or("Unknown CPU")
            .trim_matches('\0')
            .trim();
        let _ = writeln!(
            output,
            "CPU: {} / {} (family {}, model {}, stepping {})",
            vendor,
            if brand.is_empty() { "Unknown CPU" } else { brand },
            self.family,
            self.model,
            self.stepping
        );
        let _ = writeln!(
            output,
            "CPU baseline: x86_64={}, SSE2={}, NX={}, physical address bits={}",
            self.long_mode,
            self.sse2,
            self.nx,
            self.physical_address_bits
        );
        if self.maximum_addressable_logical_processor_ids == 0 {
            let _ = writeln!(output, "CPU topology: logical processor ID limit not reported");
        } else {
            let _ = writeln!(
                output,
                "CPU topology: maximum addressable logical processor IDs={}",
                self.maximum_addressable_logical_processor_ids
            );
        }
        let _ = writeln!(
            output,
            "CPU optional: SSE3={}, SSSE3={}, SSE4.1={}, SSE4.2={}, AVX hardware={}, AVX2 hardware={}, SMEP hardware={}, SMAP hardware={}, invariant TSC={}, hypervisor={}",
            self.sse3,
            self.ssse3,
            self.sse41,
            self.sse42,
            self.avx_hardware,
            self.avx2_hardware,
            self.smep_hardware,
            self.smap_hardware,
            self.invariant_tsc,
            self.hypervisor_present
        );
        let _ = writeln!(output, "RUSTOS_CPU_READY");
    }

    /// The minimum runtime baseline expected by the x86_64 kernel build.
    pub const fn supports_kernel_baseline(&self) -> bool {
        self.long_mode && self.sse2 && self.nx
    }
}

/// Decodes the architectural display family, model, and stepping fields.
const fn decode_family_model(eax: u32) -> (u16, u16, u8) {
    let base_family = ((eax >> 8) & 0xF) as u16;
    let base_model = ((eax >> 4) & 0xF) as u16;
    let extended_family = ((eax >> 20) & 0xFF) as u16;
    let extended_model = ((eax >> 16) & 0xF) as u16;
    let stepping = (eax & 0xF) as u8;

    let family = if base_family == 0xF {
        base_family + extended_family
    } else {
        base_family
    };

    let model = if base_family == 0x6 || base_family == 0xF {
        (extended_model << 4) | base_model
    } else {
        base_model
    };

    (family, model, stepping)
}

#[cfg(test)]
mod tests {
    use super::decode_family_model;

    #[test]
    fn decodes_intel_core_family_model_fields() {
        // Base family 6, base model 7, extended model 0xA, stepping 3.
        let eax = (0x6 << 8) | (0x7 << 4) | (0xA << 16) | 0x3;
        assert_eq!(decode_family_model(eax), (6, 0xA7, 3));
    }

    #[test]
    fn adds_extended_family_for_family_f_processors() {
        // Base family 0xF, extended family 2, base model 1, ext model 4.
        let eax = (0xF << 8) | (0x1 << 4) | (0x4 << 16) | (0x2 << 20) | 0x5;
        assert_eq!(decode_family_model(eax), (0x11, 0x41, 5));
    }

    #[test]
    fn leaves_legacy_model_fields_unchanged() {
        let eax = (0x5 << 8) | (0x3 << 4) | 0x2;
        assert_eq!(decode_family_model(eax), (5, 3, 2));
    }
}
