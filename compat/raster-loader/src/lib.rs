#![no_std]

extern crate alloc;

use alloc::vec::Vec;
use raster_pe::{
    parse_pe, PeArchitecture, PeBaseRelocation, PeError, PeExportTarget, PeImage,
    PeImportBinding, PeImportSymbol,
};

/// Upper bound for an image mapped by the early Raster loader.
pub const MAX_IMAGE_SIZE_BYTES: usize = 128 * 1024 * 1024;
/// Windows x86_64 user address space must remain in the lower canonical half.
const MAX_USER_ADDRESS: u64 = 0x0000_8000_0000_0000;
const WINDOWS_ALLOCATION_GRANULARITY: u64 = 0x1_0000;
/// Keep image mappings out of the null/low-reserved portion of user space.
const MIN_USER_ADDRESS: u64 = 0x0000_0000_0001_0000;

/// Errors returned while validating and mapping a PE image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoaderError {
    Pe(PeError),
    UnsupportedArchitecture,
    ImageTooLarge,
    InvalidLoadAddress,
    AddressOverflow,
    OverlappingSections,
    InvalidSectionAlignment,
    InvalidEntryPoint,
    RelocationsRequired,
    UnsupportedRelocationType(u8),
    RelocationTargetOutOfBounds,
}

/// An image mapped into a private byte buffer.
///
/// This is not an executable process. The image has no page-table mappings,
/// process isolation, Windows API bindings, or entry-point execution.
pub struct LoadedImage {
    architecture: PeArchitecture,
    preferred_base: u64,
    load_base: u64,
    entry_point: Option<u64>,
    bytes: Vec<u8>,
    unresolved_import_count: usize,
}

impl LoadedImage {
    pub const fn architecture(&self) -> PeArchitecture {
        self.architecture
    }

    pub const fn preferred_base(&self) -> u64 {
        self.preferred_base
    }

    pub const fn load_base(&self) -> u64 {
        self.load_base
    }

    pub const fn entry_point(&self) -> Option<u64> {
        self.entry_point
    }

    pub const fn unresolved_import_count(&self) -> usize {
        self.unresolved_import_count
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns true only when the image has no imported Windows functions.
    ///
    /// Even then, RustOS still needs a user-mode process and an execution
    /// environment before the image can be started.
    pub const fn has_unresolved_imports(&self) -> bool {
        self.unresolved_import_count != 0
    }
}

/// Maps a validated PE32+ image into a zero-filled in-memory image buffer.
///
/// The loader copies headers and section data, checks section/entry-point
/// boundaries, and applies DIR64 base relocations if the image is not loaded
/// at its preferred base. Imported functions are counted but not resolved.
/// No machine code is executed and no page tables are modified.
pub fn map_pe32_plus(
    file: &[u8],
    load_base: u64,
) -> Result<LoadedImage, LoaderError> {
    let image = parse_pe(file).map_err(LoaderError::Pe)?;
    if image.architecture != PeArchitecture::X86_64 {
        return Err(LoaderError::UnsupportedArchitecture);
    }

    let image_size = usize::try_from(image.size_of_image)
        .map_err(|_| LoaderError::ImageTooLarge)?;
    if image_size == 0 || image_size > MAX_IMAGE_SIZE_BYTES {
        return Err(LoaderError::ImageTooLarge);
    }

    if load_base % WINDOWS_ALLOCATION_GRANULARITY != 0
        || image.section_alignment == 0
        || load_base % u64::from(image.section_alignment) != 0
    {
        return Err(LoaderError::InvalidLoadAddress);
    }

    let image_end = load_base
        .checked_add(u64::from(image.size_of_image))
        .ok_or(LoaderError::AddressOverflow)?;
    if load_base >= MAX_USER_ADDRESS || image_end > MAX_USER_ADDRESS {
        return Err(LoaderError::InvalidLoadAddress);
    }

    validate_sections(&image)?;

    let headers_size = usize::try_from(image.size_of_headers)
        .map_err(|_| LoaderError::ImageTooLarge)?;
    let file_headers = file
        .get(..headers_size)
        .ok_or(LoaderError::Pe(PeError::Truncated))?;

    let mut bytes = Vec::new();
    bytes.resize(image_size, 0);
    bytes.get_mut(..headers_size)
        .ok_or(LoaderError::ImageTooLarge)?
        .copy_from_slice(file_headers);

    for section in &image.sections {
        if section.raw_size == 0 {
            continue;
        }

        let destination_start = usize::try_from(section.virtual_address)
            .map_err(|_| LoaderError::ImageTooLarge)?;
        let raw_data = section
            .raw_data(file)
            .map_err(LoaderError::Pe)?;
        let destination_end = destination_start
            .checked_add(raw_data.len())
            .ok_or(LoaderError::ImageTooLarge)?;
        let destination = bytes
            .get_mut(destination_start..destination_end)
            .ok_or(LoaderError::ImageTooLarge)?;
        destination.copy_from_slice(raw_data);
    }

    if load_base != image.image_base {
        apply_x64_relocations(&mut bytes, &image, file, load_base)?;
    }

    let entry_point = if image.entry_point_rva == 0 {
        None
    } else {
        let entry_rva = u64::from(image.entry_point_rva);
        let executable = image.sections.iter().any(|section| {
            if !section.is_executable() {
                return false;
            }
            let start = u64::from(section.virtual_address);
            let length = u64::from(section.virtual_size.max(section.raw_size));
            start <= entry_rva && entry_rva < start.saturating_add(length)
        });
        if !executable {
            return Err(LoaderError::InvalidEntryPoint);
        }
        Some(
            load_base
                .checked_add(entry_rva)
                .ok_or(LoaderError::AddressOverflow)?,
        )
    };

    let unresolved_import_count = image
        .imported_symbols(file)
        .map_err(LoaderError::Pe)?
        .len();

    Ok(LoadedImage {
        architecture: image.architecture,
        preferred_base: image.image_base,
        load_base,
        entry_point,
        bytes,
        unresolved_import_count,
    })
}



/// Errors while resolving a PE image's imports into its Import Address Table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IatBindError {
    Pe(PeError),
    Export(ExportResolveError),
    UnsupportedArchitecture,
    ImageMismatch,
    IatOutOfBounds,
    IatSlotOverlap,
}

/// Resolves every import and writes its address into the mapped image's IAT.
///
/// The operation is transactional: all imports are resolved and every slot is
/// validated before the first byte is changed. If a DLL or symbol is missing,
/// the image remains byte-for-byte unchanged and its unresolved import count
/// remains intact. This is a preparatory loader operation; it does not execute
/// the resolved code or make the module's address space executable.
pub fn bind_import_address_table(
    file: &[u8],
    image: &mut LoadedImage,
    catalog: &ModuleCatalog,
) -> Result<usize, IatBindError> {
    let pe = parse_pe(file).map_err(IatBindError::Pe)?;
    if pe.architecture != PeArchitecture::X86_64
        || image.architecture != PeArchitecture::X86_64
    {
        return Err(IatBindError::UnsupportedArchitecture);
    }

    let expected_entry = if pe.entry_point_rva == 0 {
        None
    } else {
        Some(
            image
                .load_base
                .checked_add(u64::from(pe.entry_point_rva))
                .ok_or(IatBindError::ImageMismatch)?,
        )
    };
    if pe.image_base != image.preferred_base
        || u64::from(pe.size_of_image) != image.bytes.len() as u64
        || expected_entry != image.entry_point
    {
        return Err(IatBindError::ImageMismatch);
    }

    let bindings: Vec<PeImportBinding<'_>> =
        pe.import_bindings(file).map_err(IatBindError::Pe)?;
    if bindings.len() != image.unresolved_import_count {
        return Err(IatBindError::ImageMismatch);
    }

    let mut patches = Vec::with_capacity(bindings.len());
    for binding in &bindings {
        let lookup = match &binding.symbol {
            PeImportSymbol::Name { name, .. } => ExportLookup::Name(name),
            PeImportSymbol::Ordinal(ordinal) => ExportLookup::Ordinal(u32::from(*ordinal)),
        };
        let resolved = catalog
            .resolve(binding.dll_name, lookup)
            .map_err(IatBindError::Export)?;
        let start = usize::try_from(binding.iat_rva)
            .map_err(|_| IatBindError::IatOutOfBounds)?;
        let end = start
            .checked_add(core::mem::size_of::<u64>())
            .ok_or(IatBindError::IatOutOfBounds)?;
        if end > image.bytes.len() || binding.iat_rva % 8 != 0 {
            return Err(IatBindError::IatOutOfBounds);
        }
        if patches.iter().any(|(existing, _): &(usize, u64)| *existing == start) {
            return Err(IatBindError::IatSlotOverlap);
        }
        patches.push((start, resolved.address));
    }

    for (start, address) in &patches {
        let end = start
            .checked_add(core::mem::size_of::<u64>())
            .ok_or(IatBindError::IatOutOfBounds)?;
        let slot = image
            .bytes
            .get_mut(*start..end)
            .ok_or(IatBindError::IatOutOfBounds)?;
        slot.copy_from_slice(&address.to_le_bytes());
    }

    image.unresolved_import_count = 0;
    Ok(patches.len())
}


/// Maximum number of PE modules tracked by the early export resolver.
pub const MAX_RESOLVER_MODULES: usize = 128;
/// Maximum exports copied into the resolver for one module.
pub const MAX_RESOLVER_EXPORTS_PER_MODULE: usize = 16_384;
/// Maximum number of forwarded-export hops accepted for one lookup.
pub const MAX_FORWARDER_DEPTH: u8 = 16;

/// A symbol requested from an exported PE module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportLookup<'a> {
    Name(&'a [u8]),
    Ordinal(u32),
}

/// The final address found after following any forwarded exports.
///
/// The address is a virtual address derived from the caller-supplied module
/// load base. The caller must ensure that the corresponding image is actually
/// mapped at that base before using the address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedExport<'a> {
    pub module_name: &'a [u8],
    pub address: u64,
    pub ordinal: u32,
    pub forwarder_count: u8,
}

/// Failures from module registration and forwarded-export resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportResolveError {
    Pe(PeError),
    UnsupportedArchitecture,
    InvalidModuleName,
    InvalidModuleImage,
    InvalidLoadBase,
    AddressOverflow,
    ModuleLimitExceeded,
    ExportLimitExceeded,
    DuplicateModule,
    ModuleOverlap,
    ModuleNotFound,
    ExportNotFound,
    InvalidForwarder,
    ForwarderDepthExceeded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CatalogExportTarget {
    Address(u32),
    Forwarder(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CatalogExport {
    ordinal: u32,
    name: Option<Vec<u8>>,
    target: CatalogExportTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CatalogModule {
    name: Vec<u8>,
    load_base: u64,
    image_size: u32,
    exports: Vec<CatalogExport>,
}

/// Metadata for x86_64 PE modules and their exported symbols.
///
/// Registration records the module's image name, reserved load base, image
/// size, and a bounded copy of its export table. It does not map an image,
/// write an import address table, or execute a module.
#[derive(Default)]
pub struct ModuleCatalog {
    modules: Vec<CatalogModule>,
}

impl ModuleCatalog {
    pub const fn new() -> Self {
        Self {
            modules: Vec::new(),
        }
    }

    /// Registers an x86_64 PE module that the caller has loaded or reserved.
    ///
    /// Module names are normalized to ASCII lowercase and gain a .dll
    /// suffix when no extension is supplied. Names containing path separators
    /// or non-ASCII bytes are rejected.
    pub fn register_module(
        &mut self,
        module_name: &[u8],
        file: &[u8],
        load_base: u64,
    ) -> Result<(), ExportResolveError> {
        if self.modules.len() >= MAX_RESOLVER_MODULES {
            return Err(ExportResolveError::ModuleLimitExceeded);
        }

        let canonical_name = canonical_module_name(module_name)?;
        if self.modules.iter().any(|module| module.name == canonical_name) {
            return Err(ExportResolveError::DuplicateModule);
        }

        let image = parse_pe(file).map_err(ExportResolveError::Pe)?;
        if image.architecture != PeArchitecture::X86_64 {
            return Err(ExportResolveError::UnsupportedArchitecture);
        }
        validate_sections(&image).map_err(|_| ExportResolveError::InvalidModuleImage)?;

        if load_base < MIN_USER_ADDRESS
            || load_base % WINDOWS_ALLOCATION_GRANULARITY != 0
            || image.section_alignment == 0
            || load_base % u64::from(image.section_alignment) != 0
        {
            return Err(ExportResolveError::InvalidLoadBase);
        }

        let image_end = load_base
            .checked_add(u64::from(image.size_of_image))
            .ok_or(ExportResolveError::AddressOverflow)?;
        if load_base >= MAX_USER_ADDRESS || image_end > MAX_USER_ADDRESS {
            return Err(ExportResolveError::InvalidLoadBase);
        }

        for module in &self.modules {
            let other_end = module
                .load_base
                .checked_add(u64::from(module.image_size))
                .ok_or(ExportResolveError::AddressOverflow)?;
            if load_base < other_end && module.load_base < image_end {
                return Err(ExportResolveError::ModuleOverlap);
            }
        }

        let parsed_exports = image
            .export_symbols(file)
            .map_err(ExportResolveError::Pe)?;
        if parsed_exports.len() > MAX_RESOLVER_EXPORTS_PER_MODULE {
            return Err(ExportResolveError::ExportLimitExceeded);
        }

        let mut exports = Vec::with_capacity(parsed_exports.len());
        for export in parsed_exports {
            let target = match export.target {
                PeExportTarget::Address(rva) => {
                    if rva >= image.size_of_image {
                        return Err(ExportResolveError::InvalidModuleImage);
                    }
                    CatalogExportTarget::Address(rva)
                }
                PeExportTarget::Forwarder(name) => {
                    CatalogExportTarget::Forwarder(name.to_vec())
                }
            };
            exports.push(CatalogExport {
                ordinal: export.ordinal,
                name: export.name.map(|name| name.to_vec()),
                target,
            });
        }

        self.modules.push(CatalogModule {
            name: canonical_name,
            load_base,
            image_size: image.size_of_image,
            exports,
        });
        Ok(())
    }

    /// Resolves an export by exact, case-sensitive name or by ordinal.
    ///
    /// Forwarder strings such as KERNELBASE.Sleep and KERNELBASE.dll.Sleep
    /// are followed recursively, with a strict depth limit so malformed cycles
    /// cannot cause unbounded recursion.
    pub fn resolve(
        &self,
        module_name: &[u8],
        lookup: ExportLookup<'_>,
    ) -> Result<ResolvedExport<'_>, ExportResolveError> {
        self.resolve_inner(module_name, lookup, 0)
    }

    pub fn module_count(&self) -> usize {
        self.modules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    fn resolve_inner(
        &self,
        module_name: &[u8],
        lookup: ExportLookup<'_>,
        depth: u8,
    ) -> Result<ResolvedExport<'_>, ExportResolveError> {
        if depth > MAX_FORWARDER_DEPTH {
            return Err(ExportResolveError::ForwarderDepthExceeded);
        }

        let canonical_name = canonical_module_name(module_name)?;
        let module = self
            .modules
            .iter()
            .find(|module| module.name == canonical_name)
            .ok_or(ExportResolveError::ModuleNotFound)?;

        let export = module
            .exports
            .iter()
            .find(|export| match lookup {
                ExportLookup::Name(name) => export.name.as_deref() == Some(name),
                ExportLookup::Ordinal(ordinal) => export.ordinal == ordinal,
            })
            .ok_or(ExportResolveError::ExportNotFound)?;

        match &export.target {
            CatalogExportTarget::Address(rva) => {
                let address = module
                    .load_base
                    .checked_add(u64::from(*rva))
                    .ok_or(ExportResolveError::AddressOverflow)?;
                if address < MIN_USER_ADDRESS
                    || address >= MAX_USER_ADDRESS
                    || u64::from(*rva) >= u64::from(module.image_size)
                {
                    return Err(ExportResolveError::InvalidModuleImage);
                }
                Ok(ResolvedExport {
                    module_name: &module.name,
                    address,
                    ordinal: export.ordinal,
                    forwarder_count: depth,
                })
            }
            CatalogExportTarget::Forwarder(forwarder) => {
                let (next_module, next_lookup) = parse_forwarder(forwarder)?;
                self.resolve_inner(&next_module, next_lookup, depth + 1)
            }
        }
    }
}

fn canonical_module_name(name: &[u8]) -> Result<Vec<u8>, ExportResolveError> {
    if name.is_empty()
        || name.len() > 260
        || name.iter().any(|byte| {
            !byte.is_ascii()
                || !byte.is_ascii_graphic()
                || matches!(*byte, b'/' | b'\\' | b':')
        })
    {
        return Err(ExportResolveError::InvalidModuleName);
    }

    let mut canonical = Vec::with_capacity(name.len() + 4);
    canonical.extend(name.iter().map(u8::to_ascii_lowercase));
    if !canonical.contains(&b'.') {
        canonical.extend_from_slice(b".dll");
    }
    if canonical.len() > 260 {
        return Err(ExportResolveError::InvalidModuleName);
    }
    Ok(canonical)
}

fn parse_forwarder(
    forwarder: &[u8],
) -> Result<(Vec<u8>, ExportLookup<'_>), ExportResolveError> {
    let split = forwarder
        .windows(5)
        .position(|window| window.eq_ignore_ascii_case(b".dll."))
        .map(|index| index + 4)
        .or_else(|| forwarder.iter().position(|byte| *byte == b'.'))
        .ok_or(ExportResolveError::InvalidForwarder)?;

    let module_name = forwarder
        .get(..split)
        .ok_or(ExportResolveError::InvalidForwarder)?;
    let target = forwarder
        .get(split + 1..)
        .filter(|target| !target.is_empty())
        .ok_or(ExportResolveError::InvalidForwarder)?;
    let module_name = canonical_module_name(module_name)?;

    let lookup = if let Some(digits) = target.strip_prefix(b"#") {
        if digits.is_empty() {
            return Err(ExportResolveError::InvalidForwarder);
        }
        let mut ordinal = 0_u32;
        for digit in digits {
            if !digit.is_ascii_digit() {
                return Err(ExportResolveError::InvalidForwarder);
            }
            ordinal = ordinal
                .checked_mul(10)
                .and_then(|value| value.checked_add(u32::from(*digit - b'0')))
                .ok_or(ExportResolveError::InvalidForwarder)?;
        }
        ExportLookup::Ordinal(ordinal)
    } else {
        ExportLookup::Name(target)
    };

    Ok((module_name, lookup))
}


fn validate_sections(image: &PeImage) -> Result<(), LoaderError> {
    let headers_end = u64::from(image.size_of_headers);
    let image_size = u64::from(image.size_of_image);
    let section_alignment = u64::from(image.section_alignment);
    let file_alignment = u64::from(image.file_alignment);

    for (index, section) in image.sections.iter().enumerate() {
        let start = u64::from(section.virtual_address);
        let memory_size = u64::from(section.virtual_size.max(section.raw_size));
        let end = start
            .checked_add(memory_size)
            .ok_or(LoaderError::InvalidSectionAlignment)?;

        if memory_size == 0 {
            continue;
        }
        if start < headers_end
            || end > image_size
            || start % section_alignment != 0
        {
            return Err(LoaderError::InvalidSectionAlignment);
        }

        if section.raw_size != 0
            && (u64::from(section.raw_offset) % file_alignment != 0
                || u64::from(section.raw_size) % file_alignment != 0)
        {
            return Err(LoaderError::InvalidSectionAlignment);
        }

        for other in image.sections.iter().skip(index + 1) {
            let other_start = u64::from(other.virtual_address);
            let other_size = u64::from(other.virtual_size.max(other.raw_size));
            let other_end = other_start
                .checked_add(other_size)
                .ok_or(LoaderError::InvalidSectionAlignment)?;
            if other_size != 0 && start < other_end && other_start < end {
                return Err(LoaderError::OverlappingSections);
            }
        }
    }

    Ok(())
}

fn apply_x64_relocations(
    bytes: &mut [u8],
    image: &PeImage,
    file: &[u8],
    load_base: u64,
) -> Result<(), LoaderError> {
    let relocations: Vec<PeBaseRelocation> = image
        .base_relocations(file)
        .map_err(LoaderError::Pe)?;
    if relocations.is_empty() {
        return Err(LoaderError::RelocationsRequired);
    }

    let positive_delta = load_base >= image.image_base;
    let delta = if positive_delta {
        load_base - image.image_base
    } else {
        image.image_base - load_base
    };

    for relocation in relocations {
        if relocation.relocation_type != 10 {
            return Err(LoaderError::UnsupportedRelocationType(
                relocation.relocation_type,
            ));
        }

        let start = usize::try_from(relocation.target_rva)
            .map_err(|_| LoaderError::RelocationTargetOutOfBounds)?;
        let end = start
            .checked_add(8)
            .ok_or(LoaderError::RelocationTargetOutOfBounds)?;
        let value_bytes = bytes
            .get_mut(start..end)
            .ok_or(LoaderError::RelocationTargetOutOfBounds)?;
        let current = u64::from_le_bytes(
            value_bytes
                .try_into()
                .map_err(|_| LoaderError::RelocationTargetOutOfBounds)?,
        );

        let relocated = if positive_delta {
            current.checked_add(delta)
        } else {
            current.checked_sub(delta)
        }
        .ok_or(LoaderError::RelocationTargetOutOfBounds)?;

        value_bytes.copy_from_slice(&relocated.to_le_bytes());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{map_pe32_plus, ExportLookup, ExportResolveError, LoaderError, ModuleCatalog};
    use alloc::vec;
    use alloc::vec::Vec;
    use raster_pe::PeArchitecture;

    const PE_OFFSET: usize = 0x80;
    const OPTIONAL_OFFSET: usize = PE_OFFSET + 4 + 20;
    const SECTION_OFFSET: usize = OPTIONAL_OFFSET + 0xF0;
    const PREFERRED_BASE: u64 = 0x0000_0001_4000_0000;
    const ALTERNATE_BASE: u64 = 0x0000_0001_8000_0000;

    fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn valid_pe() -> Vec<u8> {
        let mut file = vec![0_u8; 0x400];
        put_u16(&mut file, 0, 0x5A4D);
        put_u32(&mut file, 0x3C, PE_OFFSET as u32);
        file[PE_OFFSET..PE_OFFSET + 4].copy_from_slice(b"PE\0\0");

        let coff = PE_OFFSET + 4;
        put_u16(&mut file, coff, 0x8664);
        put_u16(&mut file, coff + 2, 1);
        put_u16(&mut file, coff + 16, 0xF0);
        put_u16(&mut file, coff + 18, 0x0022);

        put_u16(&mut file, OPTIONAL_OFFSET, 0x020B);
        put_u32(&mut file, OPTIONAL_OFFSET + 16, 0x1000);
        put_u64(&mut file, OPTIONAL_OFFSET + 24, PREFERRED_BASE);
        put_u32(&mut file, OPTIONAL_OFFSET + 32, 0x1000);
        put_u32(&mut file, OPTIONAL_OFFSET + 36, 0x200);
        put_u32(&mut file, OPTIONAL_OFFSET + 56, 0x3000);
        put_u32(&mut file, OPTIONAL_OFFSET + 60, 0x200);
        put_u16(&mut file, OPTIONAL_OFFSET + 68, 3);
        put_u32(&mut file, OPTIONAL_OFFSET + 108, 16);

        file[SECTION_OFFSET..SECTION_OFFSET + 5].copy_from_slice(b".text");
        put_u32(&mut file, SECTION_OFFSET + 8, 0x300);
        put_u32(&mut file, SECTION_OFFSET + 12, 0x1000);
        put_u32(&mut file, SECTION_OFFSET + 16, 0x200);
        put_u32(&mut file, SECTION_OFFSET + 20, 0x200);
        put_u32(&mut file, SECTION_OFFSET + 36, 0x6000_0020);

        file[0x200..0x210].fill(0x90);
        put_u64(&mut file, 0x210, PREFERRED_BASE + 0x1234);
        file[0x218..0x240].fill(0xCC);
        file
    }

    fn pe_with_relocations() -> Vec<u8> {
        let mut file = valid_pe();
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 5 * 8, 0x1100);
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 5 * 8 + 4, 10);
        put_u32(&mut file, 0x300, 0x1000);
        put_u32(&mut file, 0x304, 10);
        put_u16(&mut file, 0x308, 0xA010);
        file
    }

    fn pe_with_import_thunk(thunk_value: u64, imported_name: Option<&[u8]>) -> Vec<u8> {
        let mut file = valid_pe();
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 8, 0x1100);
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 12, 40);

        // One IMAGE_IMPORT_DESCRIPTOR, followed by its null terminator.
        put_u32(&mut file, 0x300, 0x1140);
        put_u32(&mut file, 0x30C, 0x1130);
        put_u32(&mut file, 0x310, 0x1150);
        file[0x330..0x33F].copy_from_slice(b"KERNELBASE.dll\0");
        put_u64(&mut file, 0x340, thunk_value);
        put_u64(&mut file, 0x348, 0);
        if let Some(name) = imported_name {
            put_u16(&mut file, 0x360, 7);
            file[0x362..0x362 + name.len()].copy_from_slice(name);
            file[0x362 + name.len()] = 0;
        }
        file
    }

    fn pe_with_two_imports() -> Vec<u8> {
        let mut file = valid_pe();
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 8, 0x1100);
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 12, 40);

        // One IMAGE_IMPORT_DESCRIPTOR, followed by its null terminator.
        put_u32(&mut file, 0x300, 0x1140);
        put_u32(&mut file, 0x30C, 0x1130);
        put_u32(&mut file, 0x310, 0x1180);
        file[0x330..0x33F].copy_from_slice(b"KERNELBASE.dll\\0");

        // Two lookup entries and a zero terminator.
        put_u64(&mut file, 0x340, 0x1160);
        put_u64(&mut file, 0x348, 0x1170);
        put_u64(&mut file, 0x350, 0);
        put_u16(&mut file, 0x360, 7);
        file[0x362..0x367].copy_from_slice(b"Sleep");
        file[0x367] = 0;
        put_u16(&mut file, 0x370, 8);
        file[0x372..0x379].copy_from_slice(b"Missing");
        file[0x379] = 0;
        file
    }

    fn pe_with_export(
        name: &[u8],
        target_rva: u32,
        forwarder: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut file = valid_pe();
        put_u32(&mut file, OPTIONAL_OFFSET + 112, 0x1100);
        put_u32(&mut file, OPTIONAL_OFFSET + 116, 0x80);

        // IMAGE_EXPORT_DIRECTORY at RVA 0x1100 / file offset 0x300.
        put_u32(&mut file, 0x300 + 16, 1);
        put_u32(&mut file, 0x300 + 20, 1);
        put_u32(&mut file, 0x300 + 24, 1);
        put_u32(&mut file, 0x300 + 28, 0x1128);
        put_u32(&mut file, 0x300 + 32, 0x112C);
        put_u32(&mut file, 0x300 + 36, 0x1130);

        // One function, one name, and a zero-based name ordinal.
        put_u32(&mut file, 0x328, target_rva);
        put_u32(&mut file, 0x32C, 0x1140);
        put_u16(&mut file, 0x330, 0);
        file[0x340..0x340 + name.len()].copy_from_slice(name);
        file[0x340 + name.len()] = 0;

        if let Some(forwarder) = forwarder {
            file[0x360..0x360 + forwarder.len()].copy_from_slice(forwarder);
            file[0x360 + forwarder.len()] = 0;
        }
        file
    }

    #[test]
    fn binds_named_and_ordinal_imports_into_the_iat_transactionally() {
        let kernelbase = pe_with_export(b"Sleep", 0x1000, None);
        let mut catalog = ModuleCatalog::new();
        catalog
            .register_module(b"KERNELBASE.dll", &kernelbase, 0x0000_0001_8000_0000)
            .unwrap();

        let named_file = pe_with_import_thunk(0x1160, Some(b"Sleep"));
        let mut named_image = map_pe32_plus(&named_file, PREFERRED_BASE).unwrap();
        assert_eq!(named_image.unresolved_import_count(), 1);
        assert!(named_image.has_unresolved_imports());
        assert_eq!(
            &named_image.bytes()[0x1150..0x1158],
            &[0_u8; 8]
        );

        assert_eq!(
            super::bind_import_address_table(&named_file, &mut named_image, &catalog),
            Ok(1)
        );
        assert_eq!(
            u64::from_le_bytes(named_image.bytes()[0x1150..0x1158].try_into().unwrap()),
            0x0000_0001_8000_1000
        );
        assert_eq!(named_image.unresolved_import_count(), 0);
        assert!(!named_image.has_unresolved_imports());

        let ordinal_file = pe_with_import_thunk(0x8000_0000_0000_0001, None);
        let mut ordinal_image = map_pe32_plus(&ordinal_file, PREFERRED_BASE).unwrap();
        assert_eq!(
            super::bind_import_address_table(&ordinal_file, &mut ordinal_image, &catalog),
            Ok(1)
        );
        assert_eq!(
            u64::from_le_bytes(ordinal_image.bytes()[0x1150..0x1158].try_into().unwrap()),
            0x0000_0001_8000_1000
        );
    }

    #[test]
    fn failed_import_resolution_does_not_partially_patch_any_iat_slot() {
        let kernelbase = pe_with_export(b"Sleep", 0x1000, None);
        let mut catalog = ModuleCatalog::new();
        catalog
            .register_module(b"KERNELBASE", &kernelbase, 0x0000_0001_8000_0000)
            .unwrap();

        let file = pe_with_two_imports();
        let mut image = map_pe32_plus(&file, PREFERRED_BASE).unwrap();
        assert_eq!(image.unresolved_import_count(), 2);
        let before = image.bytes()[0x1180..0x1190].to_vec();

        assert_eq!(
            super::bind_import_address_table(&file, &mut image, &catalog),
            Err(super::IatBindError::Export(ExportResolveError::ExportNotFound))
        );
        assert_eq!(&image.bytes()[0x1180..0x1190], before.as_slice());
        assert_eq!(image.unresolved_import_count(), 2);
    }

    #[test]
    fn resolves_named_and_ordinal_exports_with_case_insensitive_module_names() {
        let kernelbase = pe_with_export(b"Sleep", 0x1000, None);
        let mut catalog = ModuleCatalog::new();
        catalog
            .register_module(b"KERNELBASE.DLL", &kernelbase, 0x0000_0001_8000_0000)
            .unwrap();

        let by_name = catalog
            .resolve(b"kernelbase", ExportLookup::Name(b"Sleep"))
            .unwrap();
        assert_eq!(by_name.module_name, b"kernelbase.dll");
        assert_eq!(by_name.address, 0x0000_0001_8000_1000);
        assert_eq!(by_name.ordinal, 1);
        assert_eq!(by_name.forwarder_count, 0);

        let by_ordinal = catalog
            .resolve(b"KERNELBASE.dll", ExportLookup::Ordinal(1))
            .unwrap();
        assert_eq!(by_ordinal, by_name);
    }

    #[test]
    fn follows_named_and_ordinal_forwarders_to_final_module() {
        let kernelbase = pe_with_export(b"Sleep", 0x1000, None);
        let named_forwarder = pe_with_export(b"CallSleep", 0x1160, Some(b"KERNELBASE.Sleep"));
        let ordinal_forwarder =
            pe_with_export(b"CallOrdinal", 0x1160, Some(b"KERNELBASE.dll.#1"));
        let mut catalog = ModuleCatalog::new();
        catalog
            .register_module(b"kernelbase", &kernelbase, 0x0000_0001_8000_0000)
            .unwrap();
        catalog
            .register_module(b"named.dll", &named_forwarder, 0x0000_0001_9000_0000)
            .unwrap();
        catalog
            .register_module(b"ordinal.dll", &ordinal_forwarder, 0x0000_0001_A000_0000)
            .unwrap();

        let named = catalog
            .resolve(b"NAMED.DLL", ExportLookup::Name(b"CallSleep"))
            .unwrap();
        assert_eq!(named.module_name, b"kernelbase.dll");
        assert_eq!(named.address, 0x0000_0001_8000_1000);
        assert_eq!(named.ordinal, 1);
        assert_eq!(named.forwarder_count, 1);

        let ordinal = catalog
            .resolve(b"ordinal", ExportLookup::Name(b"CallOrdinal"))
            .unwrap();
        assert_eq!(ordinal.module_name, b"kernelbase.dll");
        assert_eq!(ordinal.address, 0x0000_0001_8000_1000);
        assert_eq!(ordinal.forwarder_count, 1);
    }

    #[test]
    fn rejects_module_bases_in_the_reserved_low_user_range() {
        let image = pe_with_export(b"Run", 0x1000, None);
        let mut catalog = ModuleCatalog::new();
        assert_eq!(
            catalog.register_module(b"low.dll", &image, 0),
            Err(ExportResolveError::InvalidLoadBase)
        );
        assert!(catalog.is_empty());
    }

    #[test]
    fn rejects_missing_duplicate_overlapping_and_invalid_modules() {
        let image = pe_with_export(b"Run", 0x1000, None);
        let mut catalog = ModuleCatalog::new();
        assert_eq!(
            catalog.register_module(b"../bad.dll", &image, 0x0000_0001_8000_0000),
            Err(ExportResolveError::InvalidModuleName)
        );

        catalog
            .register_module(b"sample.dll", &image, 0x0000_0001_8000_0000)
            .unwrap();
        assert_eq!(
            catalog.register_module(b"SAMPLE", &image, 0x0000_0001_9000_0000),
            Err(ExportResolveError::DuplicateModule)
        );
        assert_eq!(
            catalog.register_module(b"overlap.dll", &image, 0x0000_0001_8000_0000),
            Err(ExportResolveError::ModuleOverlap)
        );
        assert_eq!(
            catalog.resolve(b"missing.dll", ExportLookup::Name(b"Run")),
            Err(ExportResolveError::ModuleNotFound)
        );
        assert_eq!(
            catalog.resolve(b"sample", ExportLookup::Name(b"Missing")),
            Err(ExportResolveError::ExportNotFound)
        );
        assert_eq!(catalog.module_count(), 1);
    }

    #[test]
    fn caps_forwarder_recursion_and_rejects_malformed_forwarders() {
        let malformed = pe_with_export(b"Bad", 0x1160, Some(b"NoSeparator"));
        let mut malformed_catalog = ModuleCatalog::new();
        malformed_catalog
            .register_module(b"malformed.dll", &malformed, 0x0000_0001_8000_0000)
            .unwrap();
        assert_eq!(
            malformed_catalog.resolve(b"malformed", ExportLookup::Name(b"Bad")),
            Err(ExportResolveError::InvalidForwarder)
        );

        let to_b = pe_with_export(b"ToB", 0x1160, Some(b"B.ToA"));
        let to_a = pe_with_export(b"ToA", 0x1160, Some(b"A.ToB"));
        let mut cyclic_catalog = ModuleCatalog::new();
        cyclic_catalog
            .register_module(b"A", &to_b, 0x0000_0001_8000_0000)
            .unwrap();
        cyclic_catalog
            .register_module(b"B", &to_a, 0x0000_0001_9000_0000)
            .unwrap();
        assert_eq!(
            cyclic_catalog.resolve(b"A", ExportLookup::Name(b"ToB")),
            Err(ExportResolveError::ForwarderDepthExceeded)
        );
    }

    #[test]
    fn maps_headers_and_raw_sections() {
        let file = valid_pe();
        let image = map_pe32_plus(&file, PREFERRED_BASE).unwrap();

        assert_eq!(image.architecture(), PeArchitecture::X86_64);
        assert_eq!(image.entry_point(), Some(PREFERRED_BASE + 0x1000));
        assert_eq!(image.unresolved_import_count(), 0);
        assert_eq!(image.bytes().len(), 0x3000);
        assert_eq!(&image.bytes()[0x1000..0x1010], &[0x90; 16]);
    }

    #[test]
    fn zero_fills_uninitialized_section_tail() {
        let file = valid_pe();
        let image = map_pe32_plus(&file, PREFERRED_BASE).unwrap();

        assert!(image.bytes()[0x1200..0x1300].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn applies_dir64_base_relocations() {
        let file = pe_with_relocations();
        let image = map_pe32_plus(&file, ALTERNATE_BASE).unwrap();

        let value = u64::from_le_bytes(
            image.bytes()[0x1010..0x1018].try_into().unwrap(),
        );
        assert_eq!(value, ALTERNATE_BASE + 0x1234);
    }

    #[test]
    fn allows_preferred_base_without_relocation_table() {
        let file = valid_pe();
        assert!(map_pe32_plus(&file, PREFERRED_BASE).is_ok());
    }

    #[test]
    fn rejects_rebasing_when_relocations_are_missing() {
        let file = valid_pe();
        assert_eq!(
            map_pe32_plus(&file, ALTERNATE_BASE).err(),
            Some(LoaderError::RelocationsRequired)
        );
    }

    #[test]
    fn rejects_unsupported_relocation_types() {
        let mut file = pe_with_relocations();
        put_u16(&mut file, 0x308, 0x3010);
        assert_eq!(
            map_pe32_plus(&file, ALTERNATE_BASE).err(),
            Some(LoaderError::UnsupportedRelocationType(3))
        );
    }

    #[test]
    fn rejects_a_non_executable_entry_point() {
        let mut file = valid_pe();
        put_u32(&mut file, OPTIONAL_OFFSET + 16, 0x2000);
        assert_eq!(
            map_pe32_plus(&file, PREFERRED_BASE).err(),
            Some(LoaderError::InvalidEntryPoint)
        );
    }

    #[test]
    fn rejects_unaligned_load_addresses() {
        let file = valid_pe();
        assert_eq!(
            map_pe32_plus(&file, PREFERRED_BASE + 0x1000).err(),
            Some(LoaderError::InvalidLoadAddress)
        );
    }

    #[test]
    fn rejects_overlapping_virtual_sections() {
        let mut file = valid_pe();
        file.resize(0x800, 0);
        file.copy_within(0x200..0x400, 0x400);
        put_u32(&mut file, OPTIONAL_OFFSET + 60, 0x400);
        put_u16(&mut file, PE_OFFSET + 4 + 2, 2);
        put_u32(&mut file, SECTION_OFFSET + 20, 0x400);

        let second = SECTION_OFFSET + 40;
        file[second..second + 8].copy_from_slice(b".data\0\0\0");
        put_u32(&mut file, second + 8, 0x100);
        put_u32(&mut file, second + 12, 0x1100);
        put_u32(&mut file, second + 16, 0x200);
        put_u32(&mut file, second + 20, 0x600);
        put_u32(&mut file, second + 36, 0xC000_0040);
        assert_eq!(
            map_pe32_plus(&file, PREFERRED_BASE).err(),
            Some(LoaderError::OverlappingSections)
        );
    }

    #[test]
    fn rejects_images_larger_than_the_loader_limit() {
        let mut file = valid_pe();
        put_u32(&mut file, OPTIONAL_OFFSET + 56, 0x1000_0000);
        assert_eq!(
            map_pe32_plus(&file, PREFERRED_BASE).err(),
            Some(LoaderError::ImageTooLarge)
        );
    }
}
