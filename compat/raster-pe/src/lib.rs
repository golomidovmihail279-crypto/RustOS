#![no_std]

extern crate alloc;

use alloc::vec::Vec;

/// CPU architecture declared by a supported Windows PE image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeArchitecture {
    X86,
    X86_64,
}

/// One entry from the PE Optional Header data-directory table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeDataDirectory {
    pub virtual_address: u32,
    pub size: u32,
}

/// One imported DLL referenced by a PE import descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeImportDescriptor<'a> {
    pub dll_name: &'a [u8],
    pub original_first_thunk: u32,
    pub first_thunk: u32,
    pub timestamp: u32,
    pub forwarder_chain: u32,
}

/// A function imported from a Windows DLL by name or ordinal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeImportSymbol<'a> {
    Name { hint: u16, name: &'a [u8] },
    Ordinal(u16),
}

/// An imported function together with the DLL that provides it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeImportedSymbol<'a> {
    pub dll_name: &'a [u8],
    pub symbol: PeImportSymbol<'a>,
}

/// One imported function together with the RVA of its Import Address Table slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeImportBinding<'a> {
    pub dll_name: &'a [u8],
    pub iat_rva: u32,
    pub symbol: PeImportSymbol<'a>,
}

/// Destination of an exported function in a PE image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeExportTarget<'a> {
    /// RVA of the function's code inside the image.
    Address(u32),
    /// Forwarded export string stored inside the export directory.
    Forwarder(&'a [u8]),
}

/// One exported function, named or addressable by ordinal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeExportSymbol<'a> {
    pub ordinal: u32,
    pub name: Option<&'a [u8]>,
    pub target: PeExportTarget<'a>,
}

/// One non-absolute base-relocation entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeBaseRelocation {
    pub page_rva: u32,
    pub target_rva: u32,
    pub relocation_type: u8,
}

/// A checked view of one PE section's metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionHeader {
    pub name: [u8; 8],
    pub virtual_size: u32,
    pub virtual_address: u32,
    pub raw_size: u32,
    pub raw_offset: u32,
    pub characteristics: u32,
}

impl SectionHeader {
    /// Returns the section name without trailing NUL bytes.
    pub fn name_bytes(&self) -> &[u8] {
        let end = self
            .name
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(self.name.len());
        &self.name[..end]
    }

    /// Returns the file bytes belonging to this section, after validating bounds.
    pub fn raw_data<'a>(&self, file: &'a [u8]) -> Result<&'a [u8], PeError> {
        let start = usize::try_from(self.raw_offset).map_err(|_| PeError::InvalidSectionData)?;
        let size = usize::try_from(self.raw_size).map_err(|_| PeError::InvalidSectionData)?;
        let end = start.checked_add(size).ok_or(PeError::InvalidSectionData)?;
        file.get(start..end).ok_or(PeError::InvalidSectionData)
    }

    pub const fn is_executable(&self) -> bool {
        self.characteristics & 0x2000_0000 != 0
    }

    pub const fn is_writable(&self) -> bool {
        self.characteristics & 0x8000_0000 != 0
    }

    pub const fn is_readable(&self) -> bool {
        self.characteristics & 0x4000_0000 != 0
    }
}

/// Validated metadata from a PE32 or PE32+ file.
///
/// Parsing does not execute the file, map it into memory, bind imported
/// functions to RustOS APIs, or assume Windows API availability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeImage {
    pub architecture: PeArchitecture,
    pub image_base: u64,
    pub entry_point_rva: u32,
    pub section_alignment: u32,
    pub file_alignment: u32,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub subsystem: u16,
    pub data_directories: Vec<PeDataDirectory>,
    pub sections: Vec<SectionHeader>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeError {
    Truncated,
    InvalidDosSignature,
    InvalidHeaderOffset,
    InvalidPeSignature,
    UnsupportedMachine,
    MachineHeaderMismatch,
    UnsupportedOptionalHeader,
    InvalidOptionalHeader,
    InvalidSectionCount,
    InvalidSectionTable,
    InvalidSectionData,
    InvalidRva,
    InvalidImportTable,
    InvalidImportThunk,
    InvalidExportTable,
    InvalidRelocationTable,
    InvalidAlignment,
    InvalidImageSize,
}

impl PeImage {
    /// Maps an RVA to the remaining file-backed bytes in its header or section.
    pub fn rva_to_file_slice<'a>(
        &self,
        file: &'a [u8],
        rva: u32,
    ) -> Result<&'a [u8], PeError> {
        let rva = usize::try_from(rva).map_err(|_| PeError::InvalidRva)?;
        let header_size =
            usize::try_from(self.size_of_headers).map_err(|_| PeError::InvalidRva)?;

        if rva < header_size {
            return file.get(rva..header_size).ok_or(PeError::InvalidRva);
        }

        for section in &self.sections {
            let section_start = usize::try_from(section.virtual_address)
                .map_err(|_| PeError::InvalidRva)?;
            let raw_size =
                usize::try_from(section.raw_size).map_err(|_| PeError::InvalidRva)?;

            let Some(relative) = rva.checked_sub(section_start) else {
                continue;
            };
            if relative >= raw_size {
                continue;
            }

            let raw_start =
                usize::try_from(section.raw_offset).map_err(|_| PeError::InvalidRva)?;
            let file_start = raw_start
                .checked_add(relative)
                .ok_or(PeError::InvalidRva)?;
            let file_end = raw_start
                .checked_add(raw_size)
                .ok_or(PeError::InvalidRva)?;
            return file.get(file_start..file_end).ok_or(PeError::InvalidRva);
        }

        Err(PeError::InvalidRva)
    }

    /// Reads the import descriptor table and its DLL names without executing code.
    ///
    /// The returned names borrow directly from the input PE file.
    pub fn import_descriptors<'a>(
        &self,
        file: &'a [u8],
    ) -> Result<Vec<PeImportDescriptor<'a>>, PeError> {
        const IMPORT_DIRECTORY_INDEX: usize = 1;
        const IMPORT_DESCRIPTOR_SIZE: usize = 20;
        const MAX_IMPORT_DESCRIPTORS: usize = 1024;
        const MAX_DLL_NAME_BYTES: usize = 4096;

        let Some(directory) = self.data_directories.get(IMPORT_DIRECTORY_INDEX) else {
            return Ok(Vec::new());
        };

        if directory.virtual_address == 0 && directory.size == 0 {
            return Ok(Vec::new());
        }
        if directory.virtual_address == 0
            || directory.size == 0
            || directory.size % IMPORT_DESCRIPTOR_SIZE as u32 != 0
        {
            return Err(PeError::InvalidImportTable);
        }

        let descriptor_count = usize::try_from(directory.size)
            .map_err(|_| PeError::InvalidImportTable)?
            / IMPORT_DESCRIPTOR_SIZE;
        if descriptor_count > MAX_IMPORT_DESCRIPTORS {
            return Err(PeError::InvalidImportTable);
        }

        let table = self
            .rva_to_file_slice(file, directory.virtual_address)?
            .get(..usize::try_from(directory.size).map_err(|_| PeError::InvalidImportTable)?)
            .ok_or(PeError::InvalidImportTable)?;

        let mut imports = Vec::with_capacity(descriptor_count.saturating_sub(1));
        let mut terminated = false;

        for descriptor in table.chunks_exact(IMPORT_DESCRIPTOR_SIZE) {
            let original_first_thunk = read_u32(descriptor, 0)?;
            let timestamp = read_u32(descriptor, 4)?;
            let forwarder_chain = read_u32(descriptor, 8)?;
            let name_rva = read_u32(descriptor, 12)?;
            let first_thunk = read_u32(descriptor, 16)?;

            if original_first_thunk == 0
                && timestamp == 0
                && forwarder_chain == 0
                && name_rva == 0
                && first_thunk == 0
            {
                terminated = true;
                break;
            }

            if name_rva == 0 || first_thunk == 0 {
                return Err(PeError::InvalidImportTable);
            }

            let name_region = self.rva_to_file_slice(file, name_rva)?;
            let name_end = name_region
                .iter()
                .take(MAX_DLL_NAME_BYTES + 1)
                .position(|byte| *byte == 0)
                .ok_or(PeError::InvalidImportTable)?;
            if name_end == 0 {
                return Err(PeError::InvalidImportTable);
            }

            imports.push(PeImportDescriptor {
                dll_name: &name_region[..name_end],
                original_first_thunk,
                first_thunk,
                timestamp,
                forwarder_chain,
            });
        }

        if !terminated {
            return Err(PeError::InvalidImportTable);
        }

        Ok(imports)
    }

    /// Reads imported function names and ordinals from the PE thunk tables.
    ///
    /// The parser is bounded to 4096 entries per DLL and 16384 entries total.
    /// It does not resolve or call any imported function.
    pub fn imported_symbols<'a>(
        &self,
        file: &'a [u8],
    ) -> Result<Vec<PeImportedSymbol<'a>>, PeError> {
        const MAX_SYMBOLS_PER_DLL: usize = 4096;
        const MAX_TOTAL_SYMBOLS: usize = 16384;
        const MAX_IMPORT_NAME_BYTES: usize = 4096;

        let descriptors = self.import_descriptors(file)?;
        let mut symbols = Vec::new();

        for descriptor in descriptors {
            let lookup_rva = if descriptor.original_first_thunk != 0 {
                descriptor.original_first_thunk
            } else {
                descriptor.first_thunk
            };
            let table = self.rva_to_file_slice(file, lookup_rva)?;
            let entry_width = match self.architecture {
                PeArchitecture::X86 => 4,
                PeArchitecture::X86_64 => 8,
            };
            let available_entries = table.len() / entry_width;
            let entries_to_check = available_entries.min(MAX_SYMBOLS_PER_DLL + 1);
            let mut terminated = false;

            for index in 0..entries_to_check {
                let offset = index
                    .checked_mul(entry_width)
                    .ok_or(PeError::InvalidImportThunk)?;
                let value = match self.architecture {
                    PeArchitecture::X86 => u64::from(read_u32(table, offset)?),
                    PeArchitecture::X86_64 => read_u64(table, offset)?,
                };

                if value == 0 {
                    terminated = true;
                    break;
                }

                let ordinal_flag = match self.architecture {
                    PeArchitecture::X86 => 0x8000_0000_u64,
                    PeArchitecture::X86_64 => 0x8000_0000_0000_0000_u64,
                };

                let symbol = if value & ordinal_flag != 0 {
                    let reserved_mask = match self.architecture {
                        PeArchitecture::X86 => 0x7FFF_0000_u64,
                        PeArchitecture::X86_64 => 0x7FFF_FFFF_FFFF_0000_u64,
                    };
                    if value & reserved_mask != 0 {
                        return Err(PeError::InvalidImportThunk);
                    }
                    PeImportSymbol::Ordinal((value & 0xFFFF) as u16)
                } else {
                    let name_rva =
                        u32::try_from(value).map_err(|_| PeError::InvalidImportThunk)?;
                    let import_by_name = self.rva_to_file_slice(file, name_rva)?;
                    let hint = read_u16(import_by_name, 0)
                        .map_err(|_| PeError::InvalidImportThunk)?;
                    let name_region = import_by_name
                        .get(2..)
                        .ok_or(PeError::InvalidImportThunk)?;
                    let name_end = name_region
                        .iter()
                        .take(MAX_IMPORT_NAME_BYTES + 1)
                        .position(|byte| *byte == 0)
                        .ok_or(PeError::InvalidImportThunk)?;
                    if name_end == 0 {
                        return Err(PeError::InvalidImportThunk);
                    }

                    PeImportSymbol::Name {
                        hint,
                        name: &name_region[..name_end],
                    }
                };

                if symbols.len() >= MAX_TOTAL_SYMBOLS {
                    return Err(PeError::InvalidImportThunk);
                }
                symbols.push(PeImportedSymbol {
                    dll_name: descriptor.dll_name,
                    symbol,
                });
            }

            if !terminated {
                return Err(PeError::InvalidImportThunk);
            }
        }

        Ok(symbols)
    }

    /// Reads imported symbols and the exact RVA of each destination IAT slot.
    ///
    /// The IAT slot is calculated from IMAGE_IMPORT_DESCRIPTOR.FirstThunk and
    /// the pointer-size of the image architecture. Every slot is checked for
    /// alignment, overflow, in-image bounds, and overlap with earlier slots.
    /// This method only reports metadata; it never writes to the PE image.
    pub fn import_bindings<'a>(
        &self,
        file: &'a [u8],
    ) -> Result<Vec<PeImportBinding<'a>>, PeError> {
        const MAX_SYMBOLS_PER_DLL: usize = 4096;
        const MAX_TOTAL_SYMBOLS: usize = 16_384;
        const MAX_IMPORT_NAME_BYTES: usize = 4096;

        let descriptors = self.import_descriptors(file)?;
        let entry_width = match self.architecture {
            PeArchitecture::X86 => 4_usize,
            PeArchitecture::X86_64 => 8_usize,
        };
        let entry_width_u32 =
            u32::try_from(entry_width).map_err(|_| PeError::InvalidImportThunk)?;
        let mut bindings = Vec::new();

        for descriptor in descriptors {
            let lookup_rva = if descriptor.original_first_thunk != 0 {
                descriptor.original_first_thunk
            } else {
                descriptor.first_thunk
            };
            let table = self.rva_to_file_slice(file, lookup_rva)?;
            let available_entries = table.len() / entry_width;
            let entries_to_check = available_entries.min(MAX_SYMBOLS_PER_DLL + 1);
            let mut terminated = false;

            for index in 0..entries_to_check {
                let offset = index
                    .checked_mul(entry_width)
                    .ok_or(PeError::InvalidImportThunk)?;
                let value = match self.architecture {
                    PeArchitecture::X86 => u64::from(read_u32(table, offset)?),
                    PeArchitecture::X86_64 => read_u64(table, offset)?,
                };

                if value == 0 {
                    terminated = true;
                    break;
                }

                let ordinal_flag = match self.architecture {
                    PeArchitecture::X86 => 0x8000_0000_u64,
                    PeArchitecture::X86_64 => 0x8000_0000_0000_0000_u64,
                };

                let symbol = if value & ordinal_flag != 0 {
                    let reserved_mask = match self.architecture {
                        PeArchitecture::X86 => 0x7FFF_0000_u64,
                        PeArchitecture::X86_64 => 0x7FFF_FFFF_FFFF_0000_u64,
                    };
                    if value & reserved_mask != 0 {
                        return Err(PeError::InvalidImportThunk);
                    }
                    PeImportSymbol::Ordinal((value & 0xFFFF) as u16)
                } else {
                    let name_rva =
                        u32::try_from(value).map_err(|_| PeError::InvalidImportThunk)?;
                    let import_by_name = self.rva_to_file_slice(file, name_rva)?;
                    let hint = read_u16(import_by_name, 0)
                        .map_err(|_| PeError::InvalidImportThunk)?;
                    let name_region = import_by_name
                        .get(2..)
                        .ok_or(PeError::InvalidImportThunk)?;
                    let name_end = name_region
                        .iter()
                        .take(MAX_IMPORT_NAME_BYTES + 1)
                        .position(|byte| *byte == 0)
                        .ok_or(PeError::InvalidImportThunk)?;
                    if name_end == 0 {
                        return Err(PeError::InvalidImportThunk);
                    }

                    PeImportSymbol::Name {
                        hint,
                        name: &name_region[..name_end],
                    }
                };

                if bindings.len() >= MAX_TOTAL_SYMBOLS {
                    return Err(PeError::InvalidImportThunk);
                }

                let iat_offset = u32::try_from(offset)
                    .map_err(|_| PeError::InvalidImportThunk)?;
                let iat_rva = descriptor
                    .first_thunk
                    .checked_add(iat_offset)
                    .ok_or(PeError::InvalidImportThunk)?;
                let iat_end = iat_rva
                    .checked_add(entry_width_u32)
                    .ok_or(PeError::InvalidImportThunk)?;

                if iat_rva % entry_width_u32 != 0 || iat_end > self.size_of_image {
                    return Err(PeError::InvalidImportThunk);
                }
                if bindings.iter().any(|binding: &PeImportBinding<'_>| {
                    binding.iat_rva == iat_rva
                }) {
                    return Err(PeError::InvalidImportThunk);
                }

                bindings.push(PeImportBinding {
                    dll_name: descriptor.dll_name,
                    iat_rva,
                    symbol,
                });
            }

            if !terminated {
                return Err(PeError::InvalidImportThunk);
            }
        }

        Ok(bindings)
    }

    /// Reads PE exports by name and ordinal without resolving or executing them.
    ///
    /// The parser permits aliases (multiple names for one ordinal) and reports
    /// forwarded exports separately from code RVAs.
    pub fn export_symbols<'a>(
        &self,
        file: &'a [u8],
    ) -> Result<Vec<PeExportSymbol<'a>>, PeError> {
        const EXPORT_DIRECTORY_INDEX: usize = 0;
        const EXPORT_DIRECTORY_SIZE: usize = 40;
        const MAX_EXPORT_SYMBOLS: usize = 65_536;
        const MAX_EXPORT_NAME_BYTES: usize = 4096;

        let Some(directory) = self.data_directories.get(EXPORT_DIRECTORY_INDEX) else {
            return Ok(Vec::new());
        };
        if directory.virtual_address == 0 && directory.size == 0 {
            return Ok(Vec::new());
        }
        if directory.virtual_address == 0 || directory.size < EXPORT_DIRECTORY_SIZE as u32 {
            return Err(PeError::InvalidExportTable);
        }

        let export_end = directory
            .virtual_address
            .checked_add(directory.size)
            .ok_or(PeError::InvalidExportTable)?;
        if export_end > self.size_of_image {
            return Err(PeError::InvalidExportTable);
        }

        let export_header = self
            .rva_to_file_slice(file, directory.virtual_address)?
            .get(..EXPORT_DIRECTORY_SIZE)
            .ok_or(PeError::InvalidExportTable)?;

        let ordinal_base = read_u32(export_header, 16)
            .map_err(|_| PeError::InvalidExportTable)?;
        let function_count = usize::try_from(
            read_u32(export_header, 20).map_err(|_| PeError::InvalidExportTable)?,
        )
        .map_err(|_| PeError::InvalidExportTable)?;
        let name_count = usize::try_from(
            read_u32(export_header, 24).map_err(|_| PeError::InvalidExportTable)?,
        )
        .map_err(|_| PeError::InvalidExportTable)?;
        let functions_rva =
            read_u32(export_header, 28).map_err(|_| PeError::InvalidExportTable)?;
        let names_rva =
            read_u32(export_header, 32).map_err(|_| PeError::InvalidExportTable)?;
        let name_ordinals_rva =
            read_u32(export_header, 36).map_err(|_| PeError::InvalidExportTable)?;

        let total_symbols = function_count
            .checked_add(name_count)
            .ok_or(PeError::InvalidExportTable)?;
        if function_count > MAX_EXPORT_SYMBOLS
            || name_count > MAX_EXPORT_SYMBOLS
            || total_symbols > MAX_EXPORT_SYMBOLS
        {
            return Err(PeError::InvalidExportTable);
        }
        if function_count == 0 {
            if name_count != 0 {
                return Err(PeError::InvalidExportTable);
            }
            return Ok(Vec::new());
        }
        if functions_rva == 0 || (name_count != 0 && (names_rva == 0 || name_ordinals_rva == 0)) {
            return Err(PeError::InvalidExportTable);
        }

        let function_table_size = function_count
            .checked_mul(4)
            .ok_or(PeError::InvalidExportTable)?;
        let function_table = self
            .rva_to_file_slice(file, functions_rva)?
            .get(..function_table_size)
            .ok_or(PeError::InvalidExportTable)?;

        let mut named_functions = Vec::with_capacity(function_count);
        named_functions.resize(function_count, false);

        let mut exports = Vec::with_capacity(total_symbols);
        if name_count != 0 {
            let names_table_size = name_count
                .checked_mul(4)
                .ok_or(PeError::InvalidExportTable)?;
            let ordinals_table_size = name_count
                .checked_mul(2)
                .ok_or(PeError::InvalidExportTable)?;
            let names_table = self
                .rva_to_file_slice(file, names_rva)?
                .get(..names_table_size)
                .ok_or(PeError::InvalidExportTable)?;
            let ordinals_table = self
                .rva_to_file_slice(file, name_ordinals_rva)?
                .get(..ordinals_table_size)
                .ok_or(PeError::InvalidExportTable)?;

            for index in 0..name_count {
                let name_offset = index
                    .checked_mul(4)
                    .ok_or(PeError::InvalidExportTable)?;
                let ordinal_offset = index
                    .checked_mul(2)
                    .ok_or(PeError::InvalidExportTable)?;
                let name_rva =
                    read_u32(names_table, name_offset).map_err(|_| PeError::InvalidExportTable)?;
                let function_index = usize::from(
                    read_u16(ordinals_table, ordinal_offset)
                        .map_err(|_| PeError::InvalidExportTable)?,
                );
                if function_index >= function_count || name_rva == 0 {
                    return Err(PeError::InvalidExportTable);
                }

                let name_region = self.rva_to_file_slice(file, name_rva)?;
                let name_end = name_region
                    .iter()
                    .take(MAX_EXPORT_NAME_BYTES + 1)
                    .position(|byte| *byte == 0)
                    .ok_or(PeError::InvalidExportTable)?;
                if name_end == 0 {
                    return Err(PeError::InvalidExportTable);
                }

                let function_offset = function_index
                    .checked_mul(4)
                    .ok_or(PeError::InvalidExportTable)?;
                let function_rva = read_u32(function_table, function_offset)
                    .map_err(|_| PeError::InvalidExportTable)?;
                if function_rva == 0 {
                    return Err(PeError::InvalidExportTable);
                }
                let ordinal = ordinal_base
                    .checked_add(u32::try_from(function_index).map_err(|_| PeError::InvalidExportTable)?)
                    .ok_or(PeError::InvalidExportTable)?;

                exports.push(PeExportSymbol {
                    ordinal,
                    name: Some(&name_region[..name_end]),
                    target: export_target(
                        self,
                        file,
                        function_rva,
                        directory.virtual_address,
                        export_end,
                    )?,
                });
                named_functions[function_index] = true;
            }
        }

        for function_index in 0..function_count {
            if named_functions[function_index] {
                continue;
            }

            let function_offset = function_index
                .checked_mul(4)
                .ok_or(PeError::InvalidExportTable)?;
            let function_rva = read_u32(function_table, function_offset)
                .map_err(|_| PeError::InvalidExportTable)?;
            if function_rva == 0 {
                continue;
            }

            let ordinal = ordinal_base
                .checked_add(u32::try_from(function_index).map_err(|_| PeError::InvalidExportTable)?)
                .ok_or(PeError::InvalidExportTable)?;

            exports.push(PeExportSymbol {
                ordinal,
                name: None,
                target: export_target(
                    self,
                    file,
                    function_rva,
                    directory.virtual_address,
                    export_end,
                )?,
            });
        }

        Ok(exports)
    }

    /// Reads base-relocation blocks. ABSOLUTE padding entries are omitted.
    ///
    /// The relocation type is returned unchanged for the future architecture-
    /// and image-type-specific loader to interpret.
    pub fn base_relocations(
        &self,
        file: &[u8],
    ) -> Result<Vec<PeBaseRelocation>, PeError> {
        const BASE_RELOCATION_DIRECTORY_INDEX: usize = 5;
        const RELOCATION_BLOCK_HEADER_SIZE: usize = 8;
        const MAX_RELOCATIONS: usize = 65_536;
        const MAX_RELOCATION_BLOCKS: usize = 8192;

        let Some(directory) = self.data_directories.get(BASE_RELOCATION_DIRECTORY_INDEX) else {
            return Ok(Vec::new());
        };
        if directory.virtual_address == 0 && directory.size == 0 {
            return Ok(Vec::new());
        }
        if directory.virtual_address == 0 || directory.size < RELOCATION_BLOCK_HEADER_SIZE as u32 {
            return Err(PeError::InvalidRelocationTable);
        }

        let table = self
            .rva_to_file_slice(file, directory.virtual_address)?
            .get(..usize::try_from(directory.size).map_err(|_| PeError::InvalidRelocationTable)?)
            .ok_or(PeError::InvalidRelocationTable)?;

        let mut relocations = Vec::new();
        let mut cursor = 0_usize;
        let mut block_count = 0_usize;

        while cursor < table.len() {
            block_count = block_count
                .checked_add(1)
                .ok_or(PeError::InvalidRelocationTable)?;
            if block_count > MAX_RELOCATION_BLOCKS {
                return Err(PeError::InvalidRelocationTable);
            }

            let remaining = table.len() - cursor;
            if remaining < RELOCATION_BLOCK_HEADER_SIZE {
                return Err(PeError::InvalidRelocationTable);
            }

            let page_rva =
                read_u32(table, cursor).map_err(|_| PeError::InvalidRelocationTable)?;
            let block_size = usize::try_from(
                read_u32(table, cursor + 4).map_err(|_| PeError::InvalidRelocationTable)?,
            )
            .map_err(|_| PeError::InvalidRelocationTable)?;

            if page_rva % 0x1000 != 0
                || page_rva >= self.size_of_image
                || block_size < RELOCATION_BLOCK_HEADER_SIZE
                || block_size % 2 != 0
                || block_size > remaining
            {
                return Err(PeError::InvalidRelocationTable);
            }

            let entry_count = (block_size - RELOCATION_BLOCK_HEADER_SIZE) / 2;
            for index in 0..entry_count {
                let entry_offset = cursor
                    .checked_add(RELOCATION_BLOCK_HEADER_SIZE)
                    .and_then(|offset| offset.checked_add(index.checked_mul(2)?))
                    .ok_or(PeError::InvalidRelocationTable)?;
                let entry =
                    read_u16(table, entry_offset).map_err(|_| PeError::InvalidRelocationTable)?;
                let relocation_type = (entry >> 12) as u8;
                if relocation_type == 0 {
                    continue;
                }

                let offset = u32::from(entry & 0x0FFF);
                let target_rva = page_rva
                    .checked_add(offset)
                    .ok_or(PeError::InvalidRelocationTable)?;
                if target_rva >= self.size_of_image || relocations.len() >= MAX_RELOCATIONS {
                    return Err(PeError::InvalidRelocationTable);
                }

                relocations.push(PeBaseRelocation {
                    page_rva,
                    target_rva,
                    relocation_type,
                });
            }

            cursor = cursor
                .checked_add(block_size)
                .ok_or(PeError::InvalidRelocationTable)?;
        }

        Ok(relocations)
    }
}

fn export_target<'a>(
    image: &PeImage,
    file: &'a [u8],
    function_rva: u32,
    export_start: u32,
    export_end: u32,
) -> Result<PeExportTarget<'a>, PeError> {
    const MAX_FORWARDER_BYTES: usize = 4096;

    if function_rva == 0 || function_rva >= image.size_of_image {
        return Err(PeError::InvalidExportTable);
    }

    if function_rva >= export_start && function_rva < export_end {
        let forwarder_region = image.rva_to_file_slice(file, function_rva)?;
        let max_length = usize::try_from(export_end - function_rva)
            .map_err(|_| PeError::InvalidExportTable)?;
        let forwarder_end = forwarder_region
            .iter()
            .take(max_length.min(MAX_FORWARDER_BYTES + 1))
            .position(|byte| *byte == 0)
            .ok_or(PeError::InvalidExportTable)?;
        if forwarder_end == 0 {
            return Err(PeError::InvalidExportTable);
        }
        let forwarder = forwarder_region
            .get(..forwarder_end)
            .ok_or(PeError::InvalidExportTable)?;
        Ok(PeExportTarget::Forwarder(forwarder))
    } else {
        image.rva_to_file_slice(file, function_rva)?;
        Ok(PeExportTarget::Address(function_rva))
    }
}

const DOS_HEADER_SIZE: usize = 64;
const COFF_HEADER_SIZE: usize = 20;
const SECTION_HEADER_SIZE: usize = 40;
const MAX_SECTIONS: usize = 96;
const IMAGE_FILE_MACHINE_I386: u16 = 0x014C;
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const PE32_MAGIC: u16 = 0x010B;
const PE32_PLUS_MAGIC: u16 = 0x020B;

pub fn parse_pe(file: &[u8]) -> Result<PeImage, PeError> {
    if file.len() < DOS_HEADER_SIZE {
        return Err(PeError::Truncated);
    }

    if read_u16(file, 0)? != 0x5A4D {
        return Err(PeError::InvalidDosSignature);
    }

    let pe_offset = usize::try_from(read_u32(file, 0x3C)?)
        .map_err(|_| PeError::InvalidHeaderOffset)?;

    if pe_offset < DOS_HEADER_SIZE {
        return Err(PeError::InvalidHeaderOffset);
    }

    let signature_end = pe_offset
        .checked_add(4)
        .ok_or(PeError::InvalidHeaderOffset)?;
    if signature_end > file.len() {
        return Err(PeError::InvalidHeaderOffset);
    }
    if file.get(pe_offset..signature_end) != Some(b"PE\0\0") {
        return Err(PeError::InvalidPeSignature);
    }

    let coff_offset = signature_end;
    let coff_end = coff_offset
        .checked_add(COFF_HEADER_SIZE)
        .ok_or(PeError::InvalidHeaderOffset)?;
    if coff_end > file.len() {
        return Err(PeError::Truncated);
    }

    let machine = read_u16(file, coff_offset)?;
    let section_count = usize::from(read_u16(file, coff_offset + 2)?);
    let optional_header_size = usize::from(read_u16(file, coff_offset + 16)?);

    if section_count == 0 || section_count > MAX_SECTIONS {
        return Err(PeError::InvalidSectionCount);
    }

    let architecture = match machine {
        IMAGE_FILE_MACHINE_I386 => PeArchitecture::X86,
        IMAGE_FILE_MACHINE_AMD64 => PeArchitecture::X86_64,
        _ => return Err(PeError::UnsupportedMachine),
    };

    let optional_offset = coff_end;
    let optional_end = optional_offset
        .checked_add(optional_header_size)
        .ok_or(PeError::InvalidOptionalHeader)?;
    if optional_end > file.len() {
        return Err(PeError::Truncated);
    }

    if optional_header_size < 2 {
        return Err(PeError::InvalidOptionalHeader);
    }
    let optional_header = file
        .get(optional_offset..optional_end)
        .ok_or(PeError::Truncated)?;
    let optional_magic = read_u16(optional_header, 0)?;

    let (directory_count_offset, directory_table_offset, minimum_optional_size) =
        match optional_magic {
            PE32_MAGIC => (92_usize, 96_usize, 96_usize),
            PE32_PLUS_MAGIC => (108_usize, 112_usize, 112_usize),
            _ => return Err(PeError::UnsupportedOptionalHeader),
        };

    let expected_magic = match architecture {
        PeArchitecture::X86 => PE32_MAGIC,
        PeArchitecture::X86_64 => PE32_PLUS_MAGIC,
    };
    if optional_magic != expected_magic {
        return Err(PeError::MachineHeaderMismatch);
    }

    if optional_header_size < minimum_optional_size {
        return Err(PeError::InvalidOptionalHeader);
    }

    let image_base = match optional_magic {
        PE32_MAGIC => u64::from(read_u32(optional_header, 28)?),
        PE32_PLUS_MAGIC => read_u64(optional_header, 24)?,
        _ => return Err(PeError::UnsupportedOptionalHeader),
    };
    let entry_point_rva = read_u32(optional_header, 16)?;
    let section_alignment = read_u32(optional_header, 32)?;
    let file_alignment = read_u32(optional_header, 36)?;
    let size_of_image = read_u32(optional_header, 56)?;
    let size_of_headers = read_u32(optional_header, 60)?;
    let subsystem = read_u16(optional_header, 68)?;
    let directory_count = usize::try_from(read_u32(optional_header, directory_count_offset)?)
        .map_err(|_| PeError::InvalidOptionalHeader)?;

    // PE defines sixteen standard data-directory entries. The declared count
    // must also fit inside the Optional Header supplied by the file.
    let available_directories = (optional_header_size - directory_table_offset) / 8;
    if directory_count > 16 || directory_count > available_directories {
        return Err(PeError::InvalidOptionalHeader);
    }

    let mut data_directories = Vec::with_capacity(directory_count);
    for index in 0..directory_count {
        let entry_offset = directory_table_offset
            .checked_add(index.checked_mul(8).ok_or(PeError::InvalidOptionalHeader)?)
            .ok_or(PeError::InvalidOptionalHeader)?;
        data_directories.push(PeDataDirectory {
            virtual_address: read_u32(optional_header, entry_offset)?,
            size: read_u32(optional_header, entry_offset + 4)?,
        });
    }

    if section_alignment == 0
        || file_alignment == 0
        || !section_alignment.is_power_of_two()
        || !file_alignment.is_power_of_two()
        || file_alignment > 0x1_0000
    {
        return Err(PeError::InvalidAlignment);
    }

    if size_of_image == 0
        || (entry_point_rva != 0 && entry_point_rva >= size_of_image)
        || size_of_image % section_alignment != 0
        || size_of_headers == 0
        || size_of_headers % file_alignment != 0
    {
        return Err(PeError::InvalidImageSize);
    }

    let section_table_size = section_count
        .checked_mul(SECTION_HEADER_SIZE)
        .ok_or(PeError::InvalidSectionTable)?;
    let section_table_end = optional_end
        .checked_add(section_table_size)
        .ok_or(PeError::InvalidSectionTable)?;

    let headers_size = usize::try_from(size_of_headers)
        .map_err(|_| PeError::InvalidImageSize)?;
    if section_table_end > file.len()
        || section_table_end > headers_size
        || headers_size > file.len()
        || headers_size > usize::try_from(size_of_image).unwrap_or(usize::MAX)
    {
        return Err(PeError::InvalidSectionTable);
    }

    let image_size = u64::from(size_of_image);
    let mut sections = Vec::with_capacity(section_count);

    for index in 0..section_count {
        let offset = optional_end
            .checked_add(
                index
                    .checked_mul(SECTION_HEADER_SIZE)
                    .ok_or(PeError::InvalidSectionTable)?,
            )
            .ok_or(PeError::InvalidSectionTable)?;

        let mut name = [0_u8; 8];
        name.copy_from_slice(
            file.get(offset..offset + 8)
                .ok_or(PeError::InvalidSectionTable)?,
        );

        let virtual_size = read_u32(file, offset + 8)?;
        let virtual_address = read_u32(file, offset + 12)?;
        let raw_size = read_u32(file, offset + 16)?;
        let raw_offset = read_u32(file, offset + 20)?;
        let characteristics = read_u32(file, offset + 36)?;

        let virtual_extent = u64::from(virtual_size.max(raw_size));
        let virtual_end = u64::from(virtual_address)
            .checked_add(virtual_extent)
            .ok_or(PeError::InvalidSectionData)?;

        if virtual_extent != 0 && virtual_end > image_size {
            return Err(PeError::InvalidSectionData);
        }

        if raw_size != 0 {
            let raw_start = usize::try_from(raw_offset)
                .map_err(|_| PeError::InvalidSectionData)?;
            let raw_length = usize::try_from(raw_size)
                .map_err(|_| PeError::InvalidSectionData)?;
            let raw_end = raw_start
                .checked_add(raw_length)
                .ok_or(PeError::InvalidSectionData)?;

            if raw_start < headers_size || raw_end > file.len() {
                return Err(PeError::InvalidSectionData);
            }
        }

        sections.push(SectionHeader {
            name,
            virtual_size,
            virtual_address,
            raw_size,
            raw_offset,
            characteristics,
        });
    }

    Ok(PeImage {
        architecture,
        image_base,
        entry_point_rva,
        section_alignment,
        file_alignment,
        size_of_image,
        size_of_headers,
        subsystem,
        data_directories,
        sections,
    })
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, PeError> {
    let end = offset.checked_add(2).ok_or(PeError::Truncated)?;
    let slice = bytes.get(offset..end).ok_or(PeError::Truncated)?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, PeError> {
    let end = offset.checked_add(4).ok_or(PeError::Truncated)?;
    let slice = bytes.get(offset..end).ok_or(PeError::Truncated)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, PeError> {
    let end = offset.checked_add(8).ok_or(PeError::Truncated)?;
    let slice = bytes.get(offset..end).ok_or(PeError::Truncated)?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3],
        slice[4], slice[5], slice[6], slice[7],
    ]))
}

#[cfg(test)]
mod tests {
    use super::{parse_pe, PeArchitecture, PeError};

    const PE_OFFSET: usize = 0x80;
    const OPTIONAL_OFFSET: usize = PE_OFFSET + 4 + 20;
    const SECTION_OFFSET: usize = OPTIONAL_OFFSET + 0xF0;
    const SECTION32_OFFSET: usize = OPTIONAL_OFFSET + 0xE0;

    fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn pe_with_imports() -> alloc::vec::Vec<u8> {
        let mut file = valid_x64_pe();
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 8, 0x1000);
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 12, 40);

        // One IMAGE_IMPORT_DESCRIPTOR followed by its null terminator.
        put_u32(&mut file, 0x200, 0x1040);
        put_u32(&mut file, 0x20C, 0x1030);
        put_u32(&mut file, 0x210, 0x1050);
        file[0x230..0x23D].copy_from_slice(b"KERNEL32.dll\0");
        put_u64(&mut file, 0x240, 0x1060);
        put_u64(&mut file, 0x248, 0);
        put_u16(&mut file, 0x260, 7);
        file[0x262..0x267].copy_from_slice(b"Beep\0");
        file
    }

    fn pe32_with_imports() -> alloc::vec::Vec<u8> {
        let mut file = valid_x64_pe();
        let section_header = file[SECTION_OFFSET..SECTION_OFFSET + 40].to_vec();
        file[SECTION32_OFFSET..SECTION32_OFFSET + 40].copy_from_slice(&section_header);

        put_u16(&mut file, PE_OFFSET + 4, 0x014C);
        put_u16(&mut file, PE_OFFSET + 4 + 16, 0xE0);
        put_u16(&mut file, OPTIONAL_OFFSET, 0x010B);
        put_u32(&mut file, OPTIONAL_OFFSET + 28, 0x0040_0000);
        put_u32(&mut file, OPTIONAL_OFFSET + 92, 16);

        put_u32(&mut file, OPTIONAL_OFFSET + 96 + 8, 0x1000);
        put_u32(&mut file, OPTIONAL_OFFSET + 96 + 12, 40);
        put_u32(&mut file, 0x200, 0x1040);
        put_u32(&mut file, 0x20C, 0x1030);
        put_u32(&mut file, 0x210, 0x1050);
        file[0x230..0x23D].copy_from_slice(b"KERNEL32.dll\0");
        put_u32(&mut file, 0x240, 0x1060);
        put_u32(&mut file, 0x244, 0);
        put_u16(&mut file, 0x260, 7);
        file[0x262..0x267].copy_from_slice(b"Beep\0");
        file
    }

    fn pe_with_exports() -> alloc::vec::Vec<u8> {
        let mut file = valid_x64_pe();

        put_u32(&mut file, OPTIONAL_OFFSET + 112, 0x1000);
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 4, 0x100);

        // IMAGE_EXPORT_DIRECTORY at RVA 0x1000.
        put_u32(&mut file, 0x210, 5);
        put_u32(&mut file, 0x214, 1);
        put_u32(&mut file, 0x218, 1);
        put_u32(&mut file, 0x21C, 0x1040);
        put_u32(&mut file, 0x220, 0x1044);
        put_u32(&mut file, 0x224, 0x1050);

        put_u32(&mut file, 0x240, 0x1180);
        put_u32(&mut file, 0x244, 0x1060);
        put_u16(&mut file, 0x250, 0);
        file[0x260..0x267].copy_from_slice(b"RustFn\0");
        file
    }

    fn pe_with_forwarded_exports() -> alloc::vec::Vec<u8> {
        let mut file = pe_with_exports();
        put_u32(&mut file, 0x240, 0x1080);
        file[0x280..0x28E].copy_from_slice(b"KERNEL32.Beep\0");
        file
    }

    fn pe_with_ordinal_only_exports() -> alloc::vec::Vec<u8> {
        let mut file = pe_with_exports();
        put_u32(&mut file, 0x210, 7);
        put_u32(&mut file, 0x218, 0);
        put_u32(&mut file, 0x220, 0);
        put_u32(&mut file, 0x224, 0);
        file
    }

    fn pe32_with_exports() -> alloc::vec::Vec<u8> {
        let mut file = pe_with_exports();
        let section_header = file[SECTION_OFFSET..SECTION_OFFSET + 40].to_vec();
        file[SECTION32_OFFSET..SECTION32_OFFSET + 40].copy_from_slice(&section_header);

        put_u16(&mut file, PE_OFFSET + 4, 0x014C);
        put_u16(&mut file, PE_OFFSET + 4 + 16, 0xE0);
        put_u16(&mut file, OPTIONAL_OFFSET, 0x010B);
        put_u32(&mut file, OPTIONAL_OFFSET + 28, 0x0040_0000);
        put_u32(&mut file, OPTIONAL_OFFSET + 92, 16);

        // PE32 data directories start at Optional Header offset 96.
        put_u32(&mut file, OPTIONAL_OFFSET + 96, 0x1000);
        put_u32(&mut file, OPTIONAL_OFFSET + 96 + 4, 0x100);
        file
    }

    fn pe_with_relocations() -> alloc::vec::Vec<u8> {
        let mut file = valid_x64_pe();

        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 5 * 8, 0x1000);
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 5 * 8 + 4, 12);

        // One IMAGE_BASE_RELOCATION block with HIGHLOW and DIR64 entries.
        put_u32(&mut file, 0x200, 0x1000);
        put_u32(&mut file, 0x204, 12);
        put_u16(&mut file, 0x208, 0x3001);
        put_u16(&mut file, 0x20A, 0xA010);
        file
    }

    fn valid_x64_pe() -> alloc::vec::Vec<u8> {
        let mut bytes = alloc::vec![0_u8; 0x400];

        put_u16(&mut bytes, 0, 0x5A4D);
        put_u32(&mut bytes, 0x3C, PE_OFFSET as u32);
        bytes[PE_OFFSET..PE_OFFSET + 4].copy_from_slice(b"PE\0\0");

        let coff = PE_OFFSET + 4;
        put_u16(&mut bytes, coff, 0x8664);
        put_u16(&mut bytes, coff + 2, 1);
        put_u16(&mut bytes, coff + 16, 0xF0);
        put_u16(&mut bytes, coff + 18, 0x0022);

        put_u16(&mut bytes, OPTIONAL_OFFSET, 0x020B);
        put_u64(&mut bytes, OPTIONAL_OFFSET + 24, 0x0000_0001_4000_0000);
        put_u32(&mut bytes, OPTIONAL_OFFSET + 16, 0x1000);
        put_u32(&mut bytes, OPTIONAL_OFFSET + 32, 0x1000);
        put_u32(&mut bytes, OPTIONAL_OFFSET + 36, 0x200);
        put_u32(&mut bytes, OPTIONAL_OFFSET + 56, 0x2000);
        put_u32(&mut bytes, OPTIONAL_OFFSET + 60, 0x200);
        put_u16(&mut bytes, OPTIONAL_OFFSET + 68, 3);
        put_u32(&mut bytes, OPTIONAL_OFFSET + 108, 16);

        bytes[SECTION_OFFSET..SECTION_OFFSET + 5].copy_from_slice(b".text");
        put_u32(&mut bytes, SECTION_OFFSET + 8, 0x20);
        put_u32(&mut bytes, SECTION_OFFSET + 12, 0x1000);
        put_u32(&mut bytes, SECTION_OFFSET + 16, 0x200);
        put_u32(&mut bytes, SECTION_OFFSET + 20, 0x200);
        put_u32(&mut bytes, SECTION_OFFSET + 36, 0x6000_0020);

        bytes
    }

    #[test]
    fn reads_named_exports_and_ordinals() {
        let file = pe_with_exports();
        let image = parse_pe(&file).unwrap();
        let exports = image.export_symbols(&file).unwrap();

        assert_eq!(exports.len(), 1);
        assert_eq!(exports[0].ordinal, 5);
        assert_eq!(exports[0].name, Some(&b"RustFn"[..]));
        assert_eq!(exports[0].target, super::PeExportTarget::Address(0x1180));
    }

    #[test]
    fn reads_multiple_export_names_for_the_same_ordinal() {
        let mut file = pe_with_exports();
        put_u32(&mut file, 0x218, 2);
        put_u32(&mut file, 0x244, 0x1060);
        put_u32(&mut file, 0x248, 0x1068);
        put_u16(&mut file, 0x250, 0);
        put_u16(&mut file, 0x252, 0);
        file[0x268..0x272].copy_from_slice(b"RustAlias\0");

        let image = parse_pe(&file).unwrap();
        let exports = image.export_symbols(&file).unwrap();

        assert_eq!(exports.len(), 2);
        assert_eq!(exports[0].ordinal, 5);
        assert_eq!(exports[1].ordinal, 5);
        assert_eq!(exports[0].name, Some(&b"RustFn"[..]));
        assert_eq!(exports[1].name, Some(&b"RustAlias"[..]));
    }

    #[test]
    fn reads_forwarded_exports() {
        let file = pe_with_forwarded_exports();
        let image = parse_pe(&file).unwrap();
        let exports = image.export_symbols(&file).unwrap();

        assert_eq!(
            exports[0].target,
            super::PeExportTarget::Forwarder(&b"KERNEL32.Beep"[..])
        );
    }

    #[test]
    fn reads_ordinal_only_exports() {
        let file = pe_with_ordinal_only_exports();
        let image = parse_pe(&file).unwrap();
        let exports = image.export_symbols(&file).unwrap();

        assert_eq!(exports.len(), 1);
        assert_eq!(exports[0].ordinal, 7);
        assert_eq!(exports[0].name, None);
        assert_eq!(exports[0].target, super::PeExportTarget::Address(0x1180));
    }

    #[test]
    fn reads_pe32_exports() {
        let file = pe32_with_exports();
        let image = parse_pe(&file).unwrap();

        assert_eq!(image.architecture, PeArchitecture::X86);
        assert_eq!(image.export_symbols(&file).unwrap().len(), 1);
    }

    #[test]
    fn rejects_export_name_ordinals_outside_the_function_table() {
        let mut file = pe_with_exports();
        put_u16(&mut file, 0x250, 1);
        let image = parse_pe(&file).unwrap();

        assert_eq!(
            image.export_symbols(&file),
            Err(PeError::InvalidExportTable)
        );
    }

    #[test]
    fn rejects_an_export_name_without_a_bounded_terminator() {
        let mut file = pe_with_exports();
        file[0x260..0x400].fill(b'A');
        let image = parse_pe(&file).unwrap();

        assert_eq!(
            image.export_symbols(&file),
            Err(PeError::InvalidExportTable)
        );
    }

    #[test]
    fn returns_empty_exports_when_the_directory_is_absent() {
        let file = valid_x64_pe();
        let image = parse_pe(&file).unwrap();

        assert!(image.export_symbols(&file).unwrap().is_empty());
    }

    #[test]
    fn reads_base_relocation_entries() {
        let file = pe_with_relocations();
        let image = parse_pe(&file).unwrap();
        let relocations = image.base_relocations(&file).unwrap();

        assert_eq!(relocations.len(), 2);
        assert_eq!(
            relocations[0],
            super::PeBaseRelocation {
                page_rva: 0x1000,
                target_rva: 0x1001,
                relocation_type: 3,
            }
        );
        assert_eq!(
            relocations[1],
            super::PeBaseRelocation {
                page_rva: 0x1000,
                target_rva: 0x1010,
                relocation_type: 10,
            }
        );
    }

    #[test]
    fn skips_absolute_relocation_padding_entries() {
        let mut file = pe_with_relocations();
        put_u16(&mut file, 0x208, 0);
        let image = parse_pe(&file).unwrap();
        let relocations = image.base_relocations(&file).unwrap();

        assert_eq!(relocations.len(), 1);
        assert_eq!(relocations[0].relocation_type, 10);
    }

    #[test]
    fn rejects_a_relocation_block_with_an_invalid_size() {
        let mut file = pe_with_relocations();
        put_u32(&mut file, 0x204, 6);
        let image = parse_pe(&file).unwrap();

        assert_eq!(
            image.base_relocations(&file),
            Err(PeError::InvalidRelocationTable)
        );
    }

    #[test]
    fn rejects_a_relocation_table_that_exceeds_its_directory() {
        let mut file = pe_with_relocations();
        put_u32(&mut file, 0x204, 16);
        let image = parse_pe(&file).unwrap();

        assert_eq!(
            image.base_relocations(&file),
            Err(PeError::InvalidRelocationTable)
        );
    }

    #[test]
    fn rejects_a_relocation_target_outside_the_image() {
        let mut file = pe_with_relocations();
        put_u32(&mut file, 0x200, 0x2000);
        let image = parse_pe(&file).unwrap();

        assert_eq!(
            image.base_relocations(&file),
            Err(PeError::InvalidRelocationTable)
        );
    }

    #[test]
    fn returns_empty_relocations_when_the_directory_is_absent() {
        let file = valid_x64_pe();
        let image = parse_pe(&file).unwrap();

        assert!(image.base_relocations(&file).unwrap().is_empty());
    }

    #[test]
    fn parses_a_valid_x64_image_and_its_section() {
        let file = valid_x64_pe();
        let image = parse_pe(&file).expect("valid PE should parse");

        assert_eq!(image.architecture, PeArchitecture::X86_64);
        assert_eq!(image.image_base, 0x0000_0001_4000_0000);
        assert_eq!(image.entry_point_rva, 0x1000);
        assert_eq!(image.subsystem, 3);
        assert_eq!(image.data_directories.len(), 16);
        assert_eq!(image.sections.len(), 1);
        assert_eq!(image.sections[0].name_bytes(), b".text");
        assert!(image.sections[0].is_executable());
        assert!(image.sections[0].is_readable());
        assert!(!image.sections[0].is_writable());
        assert_eq!(image.sections[0].raw_data(&file).unwrap().len(), 0x200);
    }

    #[test]
    fn reads_import_descriptors_and_bounded_dll_names() {
        let file = pe_with_imports();
        let image = parse_pe(&file).unwrap();
        let imports = image.import_descriptors(&file).unwrap();

        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0].dll_name, b"KERNEL32.dll");
        assert_eq!(imports[0].original_first_thunk, 0x1040);
        assert_eq!(imports[0].first_thunk, 0x1050);
    }

    #[test]
    fn reads_imported_function_names_and_hints() {
        let file = pe_with_imports();
        let image = parse_pe(&file).unwrap();
        let symbols = image.imported_symbols(&file).unwrap();

        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].dll_name, b"KERNEL32.dll");
        assert_eq!(
            symbols[0].symbol,
            super::PeImportSymbol::Name {
                hint: 7,
                name: b"Beep"
            }
        );
    }

    #[test]
    fn reads_named_import_bindings_and_iat_rvas() {
        let file = pe_with_imports();
        let image = parse_pe(&file).unwrap();
        let bindings = image.import_bindings(&file).unwrap();

        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].dll_name, b"KERNEL32.dll");
        assert_eq!(bindings[0].iat_rva, 0x1050);
        assert_eq!(
            bindings[0].symbol,
            super::PeImportSymbol::Name {
                hint: 7,
                name: b"Beep"
            }
        );
    }

    #[test]
    fn reads_ordinal_import_bindings() {
        let mut file = pe_with_imports();
        put_u64(&mut file, 0x240, 0x8000_0000_0000_002A);
        let image = parse_pe(&file).unwrap();
        let bindings = image.import_bindings(&file).unwrap();

        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].iat_rva, 0x1050);
        assert_eq!(bindings[0].symbol, super::PeImportSymbol::Ordinal(42));
    }

    #[test]
    fn reads_32_bit_import_bindings_with_four_byte_slots() {
        let file = pe32_with_imports();
        let image = parse_pe(&file).unwrap();
        let bindings = image.import_bindings(&file).unwrap();

        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].iat_rva, 0x1050);
        assert_eq!(
            bindings[0].symbol,
            super::PeImportSymbol::Name {
                hint: 7,
                name: b"Beep"
            }
        );
    }

    #[test]
    fn rejects_iat_slots_outside_the_image_or_misaligned() {
        let mut out_of_range = pe_with_imports();
        put_u32(&mut out_of_range, 0x210, 0x1FF8);
        let image = parse_pe(&out_of_range).unwrap();
        assert_eq!(
            image.import_bindings(&out_of_range),
            Err(PeError::InvalidImportThunk)
        );

        let mut misaligned = pe_with_imports();
        put_u32(&mut misaligned, 0x210, 0x1054);
        let image = parse_pe(&misaligned).unwrap();
        assert_eq!(
            image.import_bindings(&misaligned),
            Err(PeError::InvalidImportThunk)
        );
    }

    #[test]
    fn reads_ordinal_imports() {
        let mut file = pe_with_imports();
        put_u64(&mut file, 0x240, 0x8000_0000_0000_002A);
        let image = parse_pe(&file).unwrap();
        let symbols = image.imported_symbols(&file).unwrap();

        assert_eq!(symbols[0].symbol, super::PeImportSymbol::Ordinal(42));
    }

    #[test]
    fn uses_first_thunk_when_original_first_thunk_is_zero() {
        let mut file = pe_with_imports();
        put_u32(&mut file, 0x200, 0);
        put_u32(&mut file, 0x210, 0x1040);
        let image = parse_pe(&file).unwrap();

        assert_eq!(image.imported_symbols(&file).unwrap().len(), 1);
    }

    #[test]
    fn rejects_an_import_symbol_outside_file_backed_sections() {
        let mut file = pe_with_imports();
        put_u64(&mut file, 0x240, 0x3000);
        let image = parse_pe(&file).unwrap();

        assert_eq!(
            image.imported_symbols(&file),
            Err(PeError::InvalidRva)
        );
    }

    #[test]
    fn reads_32_bit_name_imports() {
        let file = pe32_with_imports();
        let image = parse_pe(&file).unwrap();
        assert_eq!(image.architecture, PeArchitecture::X86);

        let symbols = image.imported_symbols(&file).unwrap();
        assert_eq!(symbols.len(), 1);
        assert_eq!(
            symbols[0].symbol,
            super::PeImportSymbol::Name {
                hint: 7,
                name: b"Beep"
            }
        );
    }

    #[test]
    fn reads_32_bit_ordinal_imports() {
        let mut file = pe32_with_imports();
        put_u32(&mut file, 0x240, 0x8000_002A);
        let image = parse_pe(&file).unwrap();

        assert_eq!(
            image.imported_symbols(&file).unwrap()[0].symbol,
            super::PeImportSymbol::Ordinal(42)
        );
    }

    #[test]
    fn rejects_more_import_descriptors_than_the_parser_limit() {
        let mut file = valid_x64_pe();
        file.resize(0x5200, 0);

        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 8, 0x1000);
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 12, 20 * 1025);
        put_u32(&mut file, OPTIONAL_OFFSET + 56, 0x6000);
        put_u32(&mut file, SECTION_OFFSET + 8, 0x5000);
        put_u32(&mut file, SECTION_OFFSET + 16, 0x5000);

        let image = parse_pe(&file).unwrap();
        assert_eq!(
            image.import_descriptors(&file),
            Err(PeError::InvalidImportTable)
        );
    }

    #[test]
    fn rejects_an_import_table_without_a_terminator() {
        let mut file = pe_with_imports();
        put_u32(&mut file, OPTIONAL_OFFSET + 112 + 12, 20);
        let image = parse_pe(&file).unwrap();

        assert_eq!(
            image.import_descriptors(&file),
            Err(PeError::InvalidImportTable)
        );
    }

    #[test]
    fn rejects_an_import_name_outside_file_backed_sections() {
        let mut file = pe_with_imports();
        put_u32(&mut file, 0x20C, 0x3000);
        let image = parse_pe(&file).unwrap();

        assert_eq!(image.import_descriptors(&file), Err(PeError::InvalidRva));
    }

    #[test]
    fn rejects_a_truncated_dos_header() {
        assert_eq!(parse_pe(&[0x4D, 0x5A]), Err(PeError::Truncated));
    }

    #[test]
    fn rejects_an_invalid_dos_signature() {
        let mut file = valid_x64_pe();
        file[0] = 0;
        assert_eq!(parse_pe(&file), Err(PeError::InvalidDosSignature));
    }

    #[test]
    fn rejects_an_invalid_pe_signature() {
        let mut file = valid_x64_pe();
        file[PE_OFFSET] = 0;
        assert_eq!(parse_pe(&file), Err(PeError::InvalidPeSignature));
    }

    #[test]
    fn rejects_an_out_of_bounds_pe_header() {
        let mut file = valid_x64_pe();
        put_u32(&mut file, 0x3C, u32::MAX);
        assert_eq!(parse_pe(&file), Err(PeError::InvalidHeaderOffset));
    }

    #[test]
    fn rejects_a_truncated_optional_header_before_reading_fields() {
        let mut file = valid_x64_pe();
        put_u16(&mut file, PE_OFFSET + 4 + 16, 2);
        assert_eq!(parse_pe(&file), Err(PeError::InvalidOptionalHeader));
    }

    #[test]
    fn rejects_a_data_directory_count_larger_than_the_standard_table() {
        let mut file = valid_x64_pe();
        put_u32(&mut file, OPTIONAL_OFFSET + 108, 17);
        assert_eq!(parse_pe(&file), Err(PeError::InvalidOptionalHeader));
    }

    #[test]
    fn rejects_a_machine_and_optional_header_mismatch() {
        let mut file = valid_x64_pe();
        put_u16(&mut file, PE_OFFSET + 4, 0x014C);
        assert_eq!(parse_pe(&file), Err(PeError::MachineHeaderMismatch));
    }

    #[test]
    fn rejects_more_than_the_supported_section_limit() {
        let mut file = valid_x64_pe();
        put_u16(&mut file, PE_OFFSET + 4 + 2, 97);
        assert_eq!(parse_pe(&file), Err(PeError::InvalidSectionCount));
    }

    #[test]
    fn rejects_section_data_outside_the_file() {
        let mut file = valid_x64_pe();
        put_u32(&mut file, SECTION_OFFSET + 20, 0xFFFF_FF00);
        assert_eq!(parse_pe(&file), Err(PeError::InvalidSectionData));
    }

    #[test]
    fn rejects_a_section_which_exceeds_the_image_size() {
        let mut file = valid_x64_pe();
        put_u32(&mut file, SECTION_OFFSET + 12, 0x1FFF);
        assert_eq!(parse_pe(&file), Err(PeError::InvalidSectionData));
    }

    #[test]
    fn parses_a_valid_x86_pe32_header() {
        let mut file = valid_x64_pe();

        put_u16(&mut file, PE_OFFSET + 4, 0x014C);
        put_u16(&mut file, OPTIONAL_OFFSET, 0x010B);
        put_u32(&mut file, OPTIONAL_OFFSET + 28, 0x0040_0000);
        put_u32(&mut file, OPTIONAL_OFFSET + 92, 16);

        let image = parse_pe(&file).expect("valid x86 PE32 header should parse");
        assert_eq!(image.architecture, PeArchitecture::X86);
        assert_eq!(image.image_base, 0x0040_0000);
    }
}
