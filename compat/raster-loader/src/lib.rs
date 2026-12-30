#![no_std]

extern crate alloc;

use alloc::vec::Vec;
use raster_pe::{parse_pe, PeArchitecture, PeBaseRelocation, PeError, PeImage};

/// Upper bound for an image mapped by the early Raster loader.
pub const MAX_IMAGE_SIZE_BYTES: usize = 128 * 1024 * 1024;
/// Windows x86_64 user address space must remain in the lower canonical half.
const MAX_USER_ADDRESS: u64 = 0x0000_8000_0000_0000;
const WINDOWS_ALLOCATION_GRANULARITY: u64 = 0x1_0000;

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
    load_base: u64,
    entry_point: Option<u64>,
    bytes: Vec<u8>,
    unresolved_import_count: usize,
}

impl LoadedImage {
    pub const fn architecture(&self) -> PeArchitecture {
        self.architecture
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
        load_base,
        entry_point,
        bytes,
        unresolved_import_count,
    })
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
    use super::{map_pe32_plus, LoaderError};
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
