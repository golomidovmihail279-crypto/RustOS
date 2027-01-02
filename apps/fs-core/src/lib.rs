#![no_std]

use core::cmp::min;

pub const SECTOR_SIZE: usize = 512;
const FAT32_MASK: u32 = 0x0FFF_FFFF;
const FAT32_EOC_MIN: u32 = 0x0FFF_FFF8;
const FAT32_BAD_CLUSTER: u32 = 0x0FFF_FFF7;
const FAT32_RESERVED_MIN: u32 = 0x0FFF_FFF0;
const FAT32_MIN_CLUSTER_COUNT: u64 = 65_525;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockIoError { Io, ReadOnly }

pub trait BlockDevice {
    fn sector_count(&self) -> u64;
    fn read_sector(&mut self, lba: u64, output: &mut [u8; SECTOR_SIZE])
        -> Result<(), BlockIoError>;

    /// Writes one logical sector. Devices default to read-only unless their
    /// driver explicitly implements this operation.
    fn write_sector(
        &mut self,
        _lba: u64,
        _input: &[u8; SECTOR_SIZE],
    ) -> Result<(), BlockIoError> {
        Err(BlockIoError::ReadOnly)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsError {
    DeviceIo, InvalidPartition, InvalidBootSector, UnsupportedSectorSize,
    InvalidClusterSize, InvalidFat, InvalidVolume, InvalidCluster, BadCluster,
    PrematureEndOfChain, ClusterChainTooLong, NotFound, NotDirectory,
    IsDirectory, BufferTooSmall, InvalidPath, UnsupportedName,
    ReadOnly, AlreadyExists, DirectoryFull, NoSpace, FileTooLarge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub attributes: u8,
    pub first_cluster: u32,
    pub size: u32,
    short_name: [u8; 11],
}

impl DirectoryEntry {
    pub const fn empty() -> Self {
        Self {
            attributes: 0,
            first_cluster: 0,
            size: 0,
            short_name: [0; 11],
        }
    }

    pub fn is_directory(&self) -> bool { self.attributes & 0x10 != 0 }
    pub fn is_read_only(&self) -> bool { self.attributes & 0x01 != 0 }
    pub fn short_name(&self) -> &[u8; 11] { &self.short_name }
}


/// Result of replacing a file using copy-on-write cluster allocation.
///
/// cleanup_complete is false only when the new directory entry was already
/// committed but reclaiming one or more old clusters failed. The new file is
/// still valid; unreclaimed clusters are leaked rather than reused unsafely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileReplaceReport {
    pub entry: DirectoryEntry,
    pub reclaimed_clusters: usize,
    pub cleanup_complete: bool,
}

/// Result of deleting a FAT32 file after removing its directory entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileDeleteReport {
    pub short_name: [u8; 11],
    pub reclaimed_clusters: usize,
    pub cleanup_complete: bool,
}

enum ClusterLink { End, Next(u32) }

pub struct Fat32<'a, D: BlockDevice> {
    device: &'a mut D,
    partition_start: u64,
    partition_sectors: u64,
    volume_sectors: u64,
    fat_start: u64,
    data_start: u64,
    fat_sectors: u32,
    fat_count: u8,
    mirror_fats: bool,
    active_fat: u8,
    sectors_per_cluster: u8,
    cluster_count: u32,
    root_cluster: u32,
    fs_info_sector: Option<u16>,
    backup_boot_sector: Option<u16>,
}

impl<'a, D: BlockDevice> Fat32<'a, D> {
    pub fn mount(
        device: &'a mut D,
        partition_start: u64,
        partition_sectors: u64,
    ) -> Result<Self, FsError> {
        let partition_end = partition_start.checked_add(partition_sectors)
            .ok_or(FsError::InvalidPartition)?;
        if partition_sectors == 0 || partition_end > device.sector_count() {
            return Err(FsError::InvalidPartition);
        }

        let mut boot = [0_u8; SECTOR_SIZE];
        device.read_sector(partition_start, &mut boot).map_err(|_| FsError::DeviceIo)?;
        if boot[510] != 0x55 || boot[511] != 0xAA {
            return Err(FsError::InvalidBootSector);
        }

        if read_u16(&boot, 11)? as usize != SECTOR_SIZE {
            return Err(FsError::UnsupportedSectorSize);
        }

        let sectors_per_cluster = boot[13];
        if sectors_per_cluster == 0 || !sectors_per_cluster.is_power_of_two()
            || sectors_per_cluster > 128 {
            return Err(FsError::InvalidClusterSize);
        }

        let reserved = read_u16(&boot, 14)? as u64;
        let fat_count = boot[16];
        let total16 = read_u16(&boot, 19)? as u64;
        let total32 = read_u32(&boot, 32)? as u64;
        let volume_sectors = if total16 != 0 { total16 } else { total32 };
        let fat_sectors = read_u32(&boot, 36)?;
        let ext_flags = read_u16(&boot, 40)?;
        let root_cluster = read_u32(&boot, 44)? & FAT32_MASK;
        let fs_info_raw = read_u16(&boot, 48)?;
        let backup_boot_raw = read_u16(&boot, 50)?;
        let mirror_fats = ext_flags & 0x0080 == 0;
        let active_fat = if mirror_fats { 0 } else { (ext_flags & 0x000F) as u8 };

        if reserved == 0 || !(1..=4).contains(&fat_count)
            || volume_sectors == 0 || volume_sectors > partition_sectors
            || fat_sectors == 0 || root_cluster < 2
            || active_fat >= fat_count {
            return Err(FsError::InvalidVolume);
        }

        let fs_info_sector = if fs_info_raw != 0 && fs_info_raw != u16::MAX
            && u64::from(fs_info_raw) < reserved {
            Some(fs_info_raw)
        } else {
            None
        };
        let backup_boot_sector = if backup_boot_raw != 0 && backup_boot_raw != u16::MAX
            && u64::from(backup_boot_raw) < reserved {
            Some(backup_boot_raw)
        } else {
            None
        };

        let fat_area = u64::from(fat_count).checked_mul(u64::from(fat_sectors))
            .ok_or(FsError::InvalidVolume)?;
        let data_start = reserved.checked_add(fat_area).ok_or(FsError::InvalidVolume)?;
        if data_start >= volume_sectors { return Err(FsError::InvalidVolume); }

        let clusters = (volume_sectors - data_start) / u64::from(sectors_per_cluster);
        if clusters < FAT32_MIN_CLUSTER_COUNT || clusters > 0x0FFF_FFED {
            return Err(FsError::InvalidVolume);
        }
        let cluster_count = clusters as u32;

        let fat_capacity = u64::from(fat_sectors) * (SECTOR_SIZE as u64 / 4);
        if fat_capacity < u64::from(cluster_count) + 2 {
            return Err(FsError::InvalidFat);
        }

        let fs = Self {
            device, partition_start, partition_sectors, volume_sectors,
            fat_start: reserved, data_start, fat_sectors,
            fat_count, mirror_fats, active_fat,
            sectors_per_cluster, cluster_count, root_cluster,
            fs_info_sector, backup_boot_sector,
        };
        fs.validate_cluster(root_cluster)?;
        Ok(fs)
    }

    pub const fn root_cluster(&self) -> u32 { self.root_cluster }
    pub const fn cluster_count(&self) -> u32 { self.cluster_count }
    pub const fn sectors_per_cluster(&self) -> u8 { self.sectors_per_cluster }

    /// Resolves an absolute or relative path made of FAT 8.3 short names.
    /// Long file names and parent-directory traversal are not implemented.
    pub fn lookup(&mut self, path: &str) -> Result<DirectoryEntry, FsError> {
        let mut parts = path.split(|ch| ch == '/' || ch == '\\')
            .filter(|part| !part.is_empty() && *part != ".");
        let mut part = parts.next().ok_or(FsError::InvalidPath)?;
        let mut directory = self.root_cluster;

        loop {
            if part == ".." { return Err(FsError::InvalidPath); }
            let entry = self.find_in_directory(directory, part)?.ok_or(FsError::NotFound)?;
            match parts.find(|next| !next.is_empty() && *next != ".") {
                Some(next_part) => {
                    if !entry.is_directory() { return Err(FsError::NotDirectory); }
                    self.validate_cluster(entry.first_cluster)?;
                    directory = entry.first_cluster;
                    part = next_part;
                }
                None => return Ok(entry),
            }
        }
    }

    /// Lists entries in a directory using FAT 8.3 short names.
    ///
    /// An empty path, "/" or "." selects the root directory. Nested paths are
    /// resolved through lookup(). The method never allocates and stops when
    /// the caller's fixed-capacity output slice is full.
    pub fn list_directory(
        &mut self,
        path: &str,
        output: &mut [DirectoryEntry],
    ) -> Result<usize, FsError> {
        let path = path.trim_matches(|character| character == '/' || character == '\\');
        let start_cluster = if path.is_empty() || path == "." {
            self.root_cluster
        } else {
            let entry = self.lookup(path)?;
            if !entry.is_directory() {
                return Err(FsError::NotDirectory);
            }
            self.validate_cluster(entry.first_cluster)?;
            entry.first_cluster
        };

        self.read_directory_entries(start_cluster, output)
    }

    /// Deletes an existing FAT32 8.3 file from an existing directory.
    ///
    /// The complete old cluster chain is validated and collected before any
    /// writes. The directory entry is marked deleted first; only after that
    /// commit point are the old FAT entries released. If cleanup is interrupted,
    /// the file remains deleted and unreclaimed clusters are leaked rather than
    /// reused unsafely.
    ///
    /// Directories and read-only files are rejected. LFN records are not
    /// managed by this implementation.
    pub fn delete_file(
        &mut self,
        path: &str,
        old_cluster_scratch: &mut [u32],
    ) -> Result<FileDeleteReport, FsError> {
        let clean_path = path.trim_matches(|character| character == '/' || character == '\\');
        if clean_path.is_empty() {
            return Err(FsError::InvalidPath);
        }

        let separator = clean_path.rfind(|character| character == '/' || character == '\\');
        let (parent_path, file_name) = match separator {
            Some(index) => (&clean_path[..index], &clean_path[index + 1..]),
            None => ("", clean_path),
        };
        if file_name.is_empty() {
            return Err(FsError::InvalidPath);
        }

        let short_name = encode_short_name(file_name)?;
        let parent_cluster = if parent_path.is_empty() {
            self.root_cluster
        } else {
            let parent = self.lookup(parent_path)?;
            if !parent.is_directory() {
                return Err(FsError::NotDirectory);
            }
            self.validate_cluster(parent.first_cluster)?;
            parent.first_cluster
        };

        let Some((directory_lba, directory_offset, existing)) =
            self.find_directory_entry_location(parent_cluster, &short_name)?
        else {
            return Err(FsError::NotFound);
        };

        if existing.is_directory() {
            return Err(FsError::IsDirectory);
        }
        if existing.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        if existing.first_cluster == 0 && existing.size != 0 {
            return Err(FsError::InvalidCluster);
        }

        let old_cluster_count = if existing.first_cluster == 0 {
            0
        } else {
            self.collect_cluster_chain(
                existing.first_cluster,
                old_cluster_scratch,
            )?
        };

        let cluster_size = usize::from(self.sectors_per_cluster)
            .checked_mul(SECTOR_SIZE)
            .ok_or(FsError::InvalidClusterSize)?;
        let clusters_required = if existing.size == 0 {
            0
        } else {
            (existing.size as usize)
                .checked_add(cluster_size - 1)
                .ok_or(FsError::FileTooLarge)?
                / cluster_size
        };
        if old_cluster_count < clusters_required {
            return Err(FsError::PrematureEndOfChain);
        }

        self.invalidate_fs_info_hints()?;
        self.mark_directory_entry_deleted(
            directory_lba,
            directory_offset,
            &short_name,
        )?;

        let mut reclaimed_clusters = 0usize;
        let mut cleanup_complete = true;
        for old_cluster in old_cluster_scratch[..old_cluster_count].iter().copied() {
            if self.write_fat_entry(old_cluster, 0).is_ok() {
                reclaimed_clusters += 1;
            } else {
                cleanup_complete = false;
                break;
            }
        }

        Ok(FileDeleteReport {
            short_name,
            reclaimed_clusters,
            cleanup_complete,
        })
    }

    /// Replaces an existing FAT32 8.3 file with copy-on-write allocation.
    ///
    /// The old chain is validated and collected into old_cluster_scratch before
    /// any writes. New data and a new FAT chain are written first. Updating the
    /// existing directory entry is the commit point; only after that succeeds
    /// are old FAT entries freed. A failure during old-chain cleanup is
    /// reported in FileReplaceReport and may leak clusters, but the new file
    /// remains valid and visible.
    ///
    /// Existing read-only files, directories, malformed chains and files whose
    /// full old/new cluster lists do not fit their caller-provided scratch
    /// buffers are rejected before metadata changes.
    pub fn replace_file(
        &mut self,
        path: &str,
        input: &[u8],
        old_cluster_scratch: &mut [u32],
        new_cluster_scratch: &mut [u32],
    ) -> Result<FileReplaceReport, FsError> {
        let file_size = u32::try_from(input.len()).map_err(|_| FsError::FileTooLarge)?;
        let clean_path = path.trim_matches(|character| character == '/' || character == '\\');
        if clean_path.is_empty() {
            return Err(FsError::InvalidPath);
        }

        let separator = clean_path.rfind(|character| character == '/' || character == '\\');
        let (parent_path, file_name) = match separator {
            Some(index) => (&clean_path[..index], &clean_path[index + 1..]),
            None => ("", clean_path),
        };
        if file_name.is_empty() {
            return Err(FsError::InvalidPath);
        }

        let short_name = encode_short_name(file_name)?;
        let parent_cluster = if parent_path.is_empty() {
            self.root_cluster
        } else {
            let parent = self.lookup(parent_path)?;
            if !parent.is_directory() {
                return Err(FsError::NotDirectory);
            }
            self.validate_cluster(parent.first_cluster)?;
            parent.first_cluster
        };

        let Some((directory_lba, directory_offset, existing)) =
            self.find_directory_entry_location(parent_cluster, &short_name)?
        else {
            return Err(FsError::NotFound);
        };

        if existing.is_directory() {
            return Err(FsError::IsDirectory);
        }
        if existing.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        if existing.first_cluster == 0 && existing.size != 0 {
            return Err(FsError::InvalidCluster);
        }

        let old_cluster_count = if existing.first_cluster == 0 {
            0
        } else {
            self.collect_cluster_chain(
                existing.first_cluster,
                old_cluster_scratch,
            )?
        };

        let cluster_size = usize::from(self.sectors_per_cluster)
            .checked_mul(SECTOR_SIZE)
            .ok_or(FsError::InvalidClusterSize)?;
        let old_clusters_required = if existing.size == 0 {
            0
        } else {
            (existing.size as usize)
                .checked_add(cluster_size - 1)
                .ok_or(FsError::FileTooLarge)?
                / cluster_size
        };
        if old_cluster_count < old_clusters_required {
            return Err(FsError::PrematureEndOfChain);
        }

        let new_clusters_needed = if input.is_empty() {
            0
        } else {
            input
                .len()
                .checked_add(cluster_size - 1)
                .ok_or(FsError::FileTooLarge)?
                / cluster_size
        };
        if new_clusters_needed > new_cluster_scratch.len() {
            return Err(FsError::BufferTooSmall);
        }

        // Old clusters remain allocated until the replacement entry commits,
        // so the new chain cannot overlap the currently visible file contents.
        self.find_free_clusters(&mut new_cluster_scratch[..new_clusters_needed])?;

        self.invalidate_fs_info_hints()?;

        for (index, cluster) in new_cluster_scratch[..new_clusters_needed]
            .iter()
            .copied()
            .enumerate()
        {
            self.write_cluster_data(cluster, index, input)?;
        }

        for index in 0..new_clusters_needed {
            let next = if index + 1 < new_clusters_needed {
                new_cluster_scratch[index + 1]
            } else {
                0x0FFF_FFFF
            };
            self.write_fat_entry(new_cluster_scratch[index], next)?;
        }

        let first_cluster = if new_clusters_needed == 0 {
            0
        } else {
            new_cluster_scratch[0]
        };

        // This directory-sector write is the visible replacement commit point.
        self.update_directory_entry(
            directory_lba,
            directory_offset,
            &short_name,
            first_cluster,
            file_size,
        )?;

        let mut reclaimed_clusters = 0usize;
        let mut cleanup_complete = true;
        for old_cluster in old_cluster_scratch[..old_cluster_count].iter().copied() {
            if self.write_fat_entry(old_cluster, 0).is_ok() {
                reclaimed_clusters += 1;
            } else {
                cleanup_complete = false;
                break;
            }
        }

        Ok(FileReplaceReport {
            entry: DirectoryEntry {
                attributes: existing.attributes,
                first_cluster,
                size: file_size,
                short_name,
            },
            reclaimed_clusters,
            cleanup_complete,
        })
    }

    /// Creates a new FAT32 8.3 file in an existing directory.
    ///
    /// The caller supplies a scratch slice for the allocated cluster chain.
    /// The file's data sectors are written first, then its FAT chain, and the
    /// directory entry is written last as the visibility/commit point. A power
    /// loss before that final directory-sector update can leak allocated
    /// clusters, but it does not replace or truncate an existing file.
    ///
    /// This initial writer does not create long-file-name entries, replace
    /// existing files, grow a full directory, or provide a journal. The scratch
    /// slice bounds the maximum number of clusters used by one create operation.
    pub fn create_file(
        &mut self,
        path: &str,
        input: &[u8],
        cluster_scratch: &mut [u32],
    ) -> Result<DirectoryEntry, FsError> {
        let file_size = u32::try_from(input.len()).map_err(|_| FsError::FileTooLarge)?;
        let clean_path = path.trim_matches(|character| character == '/' || character == '\\');
        if clean_path.is_empty() {
            return Err(FsError::InvalidPath);
        }

        let separator = clean_path.rfind(|character| character == '/' || character == '\\');
        let (parent_path, file_name) = match separator {
            Some(index) => (&clean_path[..index], &clean_path[index + 1..]),
            None => ("", clean_path),
        };
        if file_name.is_empty() {
            return Err(FsError::InvalidPath);
        }

        let short_name = encode_short_name(file_name)?;
        let parent_cluster = if parent_path.is_empty() {
            self.root_cluster
        } else {
            let parent = self.lookup(parent_path)?;
            if !parent.is_directory() {
                return Err(FsError::NotDirectory);
            }
            self.validate_cluster(parent.first_cluster)?;
            parent.first_cluster
        };

        if self.find_in_directory(parent_cluster, file_name)?.is_some() {
            return Err(FsError::AlreadyExists);
        }

        let (directory_lba, directory_offset, end_marker) =
            self.find_free_directory_slot(parent_cluster)?;

        let cluster_size = usize::from(self.sectors_per_cluster)
            .checked_mul(SECTOR_SIZE)
            .ok_or(FsError::InvalidClusterSize)?;
        let clusters_needed = if input.is_empty() {
            0
        } else {
            input
                .len()
                .checked_add(cluster_size - 1)
                .ok_or(FsError::FileTooLarge)?
                / cluster_size
        };
        if clusters_needed > cluster_scratch.len() {
            return Err(FsError::BufferTooSmall);
        }

        self.find_free_clusters(&mut cluster_scratch[..clusters_needed])?;

        // FSInfo values are hints. Mark valid hints unknown before modifying
        // FAT allocation, so a failed create cannot leave a stale free count.
        self.invalidate_fs_info_hints()?;

        for (index, cluster) in cluster_scratch[..clusters_needed].iter().copied().enumerate() {
            self.write_cluster_data(cluster, index, input)?;
        }

        for index in 0..clusters_needed {
            let next = if index + 1 < clusters_needed {
                cluster_scratch[index + 1]
            } else {
                0x0FFF_FFFF
            };
            self.write_fat_entry(cluster_scratch[index], next)?;
        }

        let first_cluster = if clusters_needed == 0 {
            0
        } else {
            cluster_scratch[0]
        };
        self.write_directory_entry(
            directory_lba,
            directory_offset,
            end_marker,
            short_name,
            first_cluster,
            file_size,
        )?;

        Ok(DirectoryEntry {
            attributes: 0x20,
            first_cluster,
            size: file_size,
            short_name,
        })
    }

    fn read_directory_entries(
        &mut self,
        start_cluster: u32,
        output: &mut [DirectoryEntry],
    ) -> Result<usize, FsError> {
        self.validate_cluster(start_cluster)?;
        if output.is_empty() {
            return Ok(0);
        }

        let mut cluster = start_cluster;
        let mut visited = 0u32;
        let mut count = 0usize;

        loop {
            let first_sector = self.cluster_first_sector(cluster)?;
            for sector_offset in 0..self.sectors_per_cluster {
                let mut sector = [0_u8; SECTOR_SIZE];
                self.read_volume_sector(first_sector + u64::from(sector_offset), &mut sector)?;

                for raw in sector.chunks_exact(32) {
                    if raw[0] == 0 {
                        return Ok(count);
                    }
                    if raw[0] == 0xE5 || raw[0] == b'.' {
                        continue;
                    }

                    let attributes = raw[11];
                    if attributes == 0x0F || attributes & 0x08 != 0 {
                        continue;
                    }

                    if count == output.len() {
                        return Ok(count);
                    }

                    let high = read_u16(raw, 20)? as u32;
                    let low = read_u16(raw, 26)? as u32;
                    let mut short_name = [0_u8; 11];
                    short_name.copy_from_slice(&raw[..11]);

                    output[count] = DirectoryEntry {
                        attributes,
                        first_cluster: ((high << 16) | low) & FAT32_MASK,
                        size: read_u32(raw, 28)?,
                        short_name,
                    };
                    count += 1;
                }
            }

            visited = visited.saturating_add(1);
            if visited > self.cluster_count {
                return Err(FsError::ClusterChainTooLong);
            }

            match self.next_cluster(cluster)? {
                ClusterLink::End => return Ok(count),
                ClusterLink::Next(next) => {
                    if visited >= self.cluster_count {
                        return Err(FsError::ClusterChainTooLong);
                    }
                    cluster = next;
                }
            }
        }
    }

    /// Reads a complete file into the supplied buffer.
    pub fn read_file(&mut self, path: &str, output: &mut [u8]) -> Result<usize, FsError> {
        let entry = self.lookup(path)?;
        if entry.is_directory() { return Err(FsError::IsDirectory); }
        let file_size = entry.size as usize;
        if file_size > output.len() { return Err(FsError::BufferTooSmall); }
        if file_size == 0 { return Ok(0); }
        self.validate_cluster(entry.first_cluster)?;

        let mut cluster = entry.first_cluster;
        let mut copied = 0usize;
        let mut visited = 0u32;

        while copied < file_size {
            visited = visited.saturating_add(1);
            if visited > self.cluster_count {
                return Err(FsError::ClusterChainTooLong);
            }

            let first_sector = self.cluster_first_sector(cluster)?;
            for sector_offset in 0..self.sectors_per_cluster {
                if copied == file_size { break; }
                let mut sector = [0_u8; SECTOR_SIZE];
                self.read_volume_sector(first_sector + u64::from(sector_offset), &mut sector)?;
                let amount = min(SECTOR_SIZE, file_size - copied);
                output[copied..copied + amount].copy_from_slice(&sector[..amount]);
                copied += amount;
            }

            if copied < file_size {
                match self.next_cluster(cluster)? {
                    ClusterLink::End => return Err(FsError::PrematureEndOfChain),
                    ClusterLink::Next(next) => {
                        if visited >= self.cluster_count {
                            return Err(FsError::ClusterChainTooLong);
                        }
                        cluster = next;
                    }
                }
            }
        }
        Ok(copied)
    }

    fn find_directory_entry_location(
        &mut self,
        start_cluster: u32,
        wanted: &[u8; 11],
    ) -> Result<Option<(u64, usize, DirectoryEntry)>, FsError> {
        self.validate_cluster(start_cluster)?;
        let mut cluster = start_cluster;
        let mut visited = 0u32;

        loop {
            let first_sector = self.cluster_first_sector(cluster)?;
            for sector_offset in 0..self.sectors_per_cluster {
                let lba = first_sector + u64::from(sector_offset);
                let mut sector = [0_u8; SECTOR_SIZE];
                self.read_volume_sector(lba, &mut sector)?;

                for (index, raw) in sector.chunks_exact(32).enumerate() {
                    if raw[0] == 0 {
                        return Ok(None);
                    }
                    if raw[0] == 0xE5 {
                        continue;
                    }
                    let attributes = raw[11];
                    if attributes == 0x0F || attributes & 0x08 != 0 {
                        continue;
                    }
                    if &raw[..11] != wanted {
                        continue;
                    }

                    let high = read_u16(raw, 20)? as u32;
                    let low = read_u16(raw, 26)? as u32;
                    return Ok(Some((
                        lba,
                        index * 32,
                        DirectoryEntry {
                            attributes,
                            first_cluster: ((high << 16) | low) & FAT32_MASK,
                            size: read_u32(raw, 28)?,
                            short_name: *wanted,
                        },
                    )));
                }
            }

            visited = visited.saturating_add(1);
            if visited >= self.cluster_count {
                return match self.next_cluster(cluster)? {
                    ClusterLink::End => Ok(None),
                    ClusterLink::Next(_) => Err(FsError::ClusterChainTooLong),
                };
            }
            match self.next_cluster(cluster)? {
                ClusterLink::End => return Ok(None),
                ClusterLink::Next(next) => cluster = next,
            }
        }
    }

    fn collect_cluster_chain(
        &mut self,
        first_cluster: u32,
        output: &mut [u32],
    ) -> Result<usize, FsError> {
        if first_cluster == 0 {
            return Ok(0);
        }

        let mut cluster = first_cluster;
        let mut count = 0usize;
        loop {
            self.validate_cluster(cluster)?;
            if output[..count].contains(&cluster) {
                return Err(FsError::ClusterChainTooLong);
            }
            if count == output.len() {
                return Err(FsError::BufferTooSmall);
            }
            output[count] = cluster;
            count += 1;

            match self.next_cluster(cluster)? {
                ClusterLink::End => return Ok(count),
                ClusterLink::Next(next) => cluster = next,
            }
        }
    }

    fn mark_directory_entry_deleted(
        &mut self,
        lba: u64,
        offset: usize,
        expected_name: &[u8; 11],
    ) -> Result<(), FsError> {
        if offset % 32 != 0 || offset + 32 > SECTOR_SIZE {
            return Err(FsError::InvalidVolume);
        }

        let mut sector = [0_u8; SECTOR_SIZE];
        self.read_volume_sector(lba, &mut sector)?;
        let entry = &mut sector[offset..offset + 32];
        if entry[0] == 0 || entry[0] == 0xE5 || &entry[..11] != expected_name {
            return Err(FsError::NotFound);
        }
        if entry[11] & 0x10 != 0 {
            return Err(FsError::IsDirectory);
        }
        if entry[11] & 0x01 != 0 {
            return Err(FsError::ReadOnly);
        }

        // FAT's 0xE5 first byte is the single-entry deletion marker.
        entry[0] = 0xE5;
        self.write_volume_sector(lba, &sector)
    }

    fn update_directory_entry(
        &mut self,
        lba: u64,
        offset: usize,
        expected_name: &[u8; 11],
        first_cluster: u32,
        file_size: u32,
    ) -> Result<(), FsError> {
        if offset % 32 != 0 || offset + 32 > SECTOR_SIZE {
            return Err(FsError::InvalidVolume);
        }

        let mut sector = [0_u8; SECTOR_SIZE];
        self.read_volume_sector(lba, &mut sector)?;
        let entry = &mut sector[offset..offset + 32];
        if entry[0] == 0 || entry[0] == 0xE5 || &entry[..11] != expected_name {
            return Err(FsError::NotFound);
        }
        if entry[11] & 0x10 != 0 {
            return Err(FsError::IsDirectory);
        }
        if entry[11] & 0x01 != 0 {
            return Err(FsError::ReadOnly);
        }

        put_u16(entry, 20, (first_cluster >> 16) as u16);
        put_u16(entry, 26, first_cluster as u16);
        put_u32(entry, 28, file_size);
        put_u16(entry, 22, 0);
        put_u16(entry, 24, 0x0021);

        self.write_volume_sector(lba, &sector)
    }

    fn find_in_directory(
        &mut self,
        start_cluster: u32,
        name: &str,
    ) -> Result<Option<DirectoryEntry>, FsError> {
        let wanted = encode_short_name(name)?;
        self.validate_cluster(start_cluster)?;
        let mut cluster = start_cluster;
        let mut visited = 0u32;

        loop {
            let first_sector = self.cluster_first_sector(cluster)?;
            for sector_offset in 0..self.sectors_per_cluster {
                let mut sector = [0_u8; SECTOR_SIZE];
                self.read_volume_sector(first_sector + u64::from(sector_offset), &mut sector)?;

                for raw in sector.chunks_exact(32) {
                    if raw[0] == 0 { return Ok(None); }
                    if raw[0] == 0xE5 { continue; }
                    let attributes = raw[11];
                    if attributes == 0x0F || attributes & 0x08 != 0 { continue; }

                    let mut short_name = [0_u8; 11];
                    short_name.copy_from_slice(&raw[..11]);
                    if short_name != wanted { continue; }

                    let high = read_u16(raw, 20)? as u32;
                    let low = read_u16(raw, 26)? as u32;
                    return Ok(Some(DirectoryEntry {
                        attributes,
                        first_cluster: ((high << 16) | low) & FAT32_MASK,
                        size: read_u32(raw, 28)?,
                        short_name,
                    }));
                }
            }

            visited = visited.saturating_add(1);
            if visited >= self.cluster_count {
                match self.next_cluster(cluster)? {
                    ClusterLink::End => return Ok(None),
                    ClusterLink::Next(_) => return Err(FsError::ClusterChainTooLong),
                }
            }
            match self.next_cluster(cluster)? {
                ClusterLink::End => return Ok(None),
                ClusterLink::Next(next) => cluster = next,
            }
        }
    }

    fn validate_cluster(&self, cluster: u32) -> Result<(), FsError> {
        if cluster < 2 || cluster > self.cluster_count.saturating_add(1) {
            return Err(FsError::InvalidCluster);
        }
        Ok(())
    }

    fn cluster_first_sector(&self, cluster: u32) -> Result<u64, FsError> {
        self.validate_cluster(cluster)?;
        let offset = u64::from(cluster - 2)
            .checked_mul(u64::from(self.sectors_per_cluster))
            .ok_or(FsError::InvalidCluster)?;
        let start = self.data_start.checked_add(offset).ok_or(FsError::InvalidVolume)?;
        let end = start.checked_add(u64::from(self.sectors_per_cluster))
            .ok_or(FsError::InvalidVolume)?;
        if end > self.volume_sectors { return Err(FsError::InvalidCluster); }
        Ok(start)
    }

    fn read_fat_entry(&mut self, cluster: u32) -> Result<u32, FsError> {
        let offset = u64::from(cluster).checked_mul(4).ok_or(FsError::InvalidFat)?;
        let sector_offset = offset / SECTOR_SIZE as u64;
        if sector_offset >= u64::from(self.fat_sectors) {
            return Err(FsError::InvalidFat);
        }
        let fat_index = if self.mirror_fats { 0 } else { self.active_fat };
        let fat_base = self.fat_start
            .checked_add(u64::from(fat_index) * u64::from(self.fat_sectors))
            .ok_or(FsError::InvalidFat)?;
        let mut sector = [0_u8; SECTOR_SIZE];
        self.read_volume_sector(fat_base + sector_offset, &mut sector)?;
        read_u32(&sector, (offset % SECTOR_SIZE as u64) as usize)
            .map(|value| value & FAT32_MASK)
            .map_err(|_| FsError::InvalidFat)
    }

    fn find_free_clusters(&mut self, output: &mut [u32]) -> Result<(), FsError> {
        if output.is_empty() {
            return Ok(());
        }

        let fat_index = if self.mirror_fats { 0 } else { self.active_fat };
        let fat_base = self.fat_start
            .checked_add(u64::from(fat_index) * u64::from(self.fat_sectors))
            .ok_or(FsError::InvalidFat)?;
        let mut found = 0usize;

        for sector_offset in 0..u64::from(self.fat_sectors) {
            let mut sector = [0_u8; SECTOR_SIZE];
            self.read_volume_sector(fat_base + sector_offset, &mut sector)?;

            for entry_index in 0..(SECTOR_SIZE / 4) {
                let cluster = sector_offset
                    .checked_mul((SECTOR_SIZE / 4) as u64)
                    .and_then(|base| base.checked_add(entry_index as u64))
                    .ok_or(FsError::InvalidFat)?;
                if cluster < 2 {
                    continue;
                }
                if cluster > u64::from(self.cluster_count) + 1 {
                    // FAT sectors commonly contain padding entries beyond the
                    // volume's final data cluster. They are not corrupt entries.
                    break;
                }

                let offset = entry_index * 4;
                let value = read_u32(&sector, offset)? & FAT32_MASK;
                if value == 0 {
                    output[found] = cluster as u32;
                    found += 1;
                    if found == output.len() {
                        return Ok(());
                    }
                }
            }
        }

        Err(FsError::NoSpace)
    }

    fn write_fat_entry(&mut self, cluster: u32, value: u32) -> Result<(), FsError> {
        self.validate_cluster(cluster)?;
        let offset = u64::from(cluster).checked_mul(4).ok_or(FsError::InvalidFat)?;
        let sector_offset = offset / SECTOR_SIZE as u64;
        if sector_offset >= u64::from(self.fat_sectors) {
            return Err(FsError::InvalidFat);
        }
        let entry_offset = (offset % SECTOR_SIZE as u64) as usize;
        let first_fat = if self.mirror_fats { 0 } else { self.active_fat };
        let copies = if self.mirror_fats { self.fat_count } else { 1 };

        for copy in 0..copies {
            let fat_index = first_fat + copy;
            let fat_base = self.fat_start
                .checked_add(u64::from(fat_index) * u64::from(self.fat_sectors))
                .ok_or(FsError::InvalidFat)?;
            let lba = fat_base.checked_add(sector_offset).ok_or(FsError::InvalidFat)?;
            let mut sector = [0_u8; SECTOR_SIZE];
            self.read_volume_sector(lba, &mut sector)?;
            let previous = read_u32(&sector, entry_offset)?;
            let combined = (previous & 0xF000_0000) | (value & FAT32_MASK);
            put_u32(&mut sector, entry_offset, combined);
            self.write_volume_sector(lba, &sector)?;
        }

        Ok(())
    }

    fn write_cluster_data(
        &mut self,
        cluster: u32,
        cluster_index: usize,
        input: &[u8],
    ) -> Result<(), FsError> {
        let first_sector = self.cluster_first_sector(cluster)?;
        let cluster_size = usize::from(self.sectors_per_cluster) * SECTOR_SIZE;
        let cluster_offset = cluster_index
            .checked_mul(cluster_size)
            .ok_or(FsError::FileTooLarge)?;

        for sector_offset in 0..self.sectors_per_cluster {
            let file_offset = cluster_offset
                .checked_add(usize::from(sector_offset) * SECTOR_SIZE)
                .ok_or(FsError::FileTooLarge)?;
            let mut sector = [0_u8; SECTOR_SIZE];
            if file_offset < input.len() {
                let amount = core::cmp::min(SECTOR_SIZE, input.len() - file_offset);
                sector[..amount].copy_from_slice(&input[file_offset..file_offset + amount]);
            }
            self.write_volume_sector(first_sector + u64::from(sector_offset), &sector)?;
        }

        Ok(())
    }

    fn find_free_directory_slot(
        &mut self,
        start_cluster: u32,
    ) -> Result<(u64, usize, bool), FsError> {
        self.validate_cluster(start_cluster)?;
        let mut cluster = start_cluster;
        let mut visited = 0u32;

        loop {
            let first_sector = self.cluster_first_sector(cluster)?;
            for sector_offset in 0..self.sectors_per_cluster {
                let lba = first_sector + u64::from(sector_offset);
                let mut sector = [0_u8; SECTOR_SIZE];
                self.read_volume_sector(lba, &mut sector)?;

                for (index, raw) in sector.chunks_exact(32).enumerate() {
                    let offset = index * 32;
                    if raw[0] == 0 {
                        // Keep a following end-of-directory marker in this
                        // sector. A full-sector final slot needs directory growth.
                        if offset + 32 >= SECTOR_SIZE {
                            return Err(FsError::DirectoryFull);
                        }
                        return Ok((lba, offset, true));
                    }
                    if raw[0] == 0xE5 && raw[11] != 0x0F {
                        return Ok((lba, offset, false));
                    }
                }
            }

            visited = visited.saturating_add(1);
            if visited > self.cluster_count {
                return Err(FsError::ClusterChainTooLong);
            }
            match self.next_cluster(cluster)? {
                ClusterLink::End => return Err(FsError::DirectoryFull),
                ClusterLink::Next(next) => cluster = next,
            }
        }
    }

    fn write_directory_entry(
        &mut self,
        lba: u64,
        offset: usize,
        end_marker: bool,
        short_name: [u8; 11],
        first_cluster: u32,
        file_size: u32,
    ) -> Result<(), FsError> {
        if offset % 32 != 0 || offset + 32 > SECTOR_SIZE
            || (end_marker && offset + 32 >= SECTOR_SIZE) {
            return Err(FsError::DirectoryFull);
        }

        let mut sector = [0_u8; SECTOR_SIZE];
        self.read_volume_sector(lba, &mut sector)?;
        if sector[offset] != 0 && sector[offset] != 0xE5 {
            return Err(FsError::DirectoryFull);
        }

        let entry = &mut sector[offset..offset + 32];
        entry.fill(0);
        entry[..11].copy_from_slice(&short_name);
        entry[11] = 0x20; // Archive attribute.
        // Valid FAT date epoch: 1980-01-01. Time remains midnight.
        put_u16(entry, 16, 0x0021);
        put_u16(entry, 18, 0x0021);
        put_u16(entry, 24, 0x0021);
        put_u16(entry, 20, (first_cluster >> 16) as u16);
        put_u16(entry, 26, first_cluster as u16);
        put_u32(entry, 28, file_size);

        if end_marker {
            sector[offset + 32..].fill(0);
        }

        self.write_volume_sector(lba, &sector)
    }

    fn invalidate_fs_info_hints(&mut self) -> Result<(), FsError> {
        let Some(fs_info_sector) = self.fs_info_sector else {
            return Ok(());
        };

        let mut sector = [0_u8; SECTOR_SIZE];
        self.read_volume_sector(u64::from(fs_info_sector), &mut sector)?;
        if read_u32(&sector, 0)? != 0x4161_5252
            || read_u32(&sector, 484)? != 0x6141_7272
            || read_u32(&sector, 508)? != 0xAA55_0000 {
            return Ok(());
        }

        put_u32(&mut sector, 488, u32::MAX);
        put_u32(&mut sector, 492, u32::MAX);
        self.write_volume_sector(u64::from(fs_info_sector), &sector)?;

        if let Some(backup_boot_sector) = self.backup_boot_sector {
            let backup_info = u64::from(backup_boot_sector)
                .checked_add(u64::from(fs_info_sector))
                .ok_or(FsError::InvalidVolume)?;
            if backup_info < self.fat_start {
                let mut backup = [0_u8; SECTOR_SIZE];
                self.read_volume_sector(backup_info, &mut backup)?;
                if read_u32(&backup, 0)? == 0x4161_5252
                    && read_u32(&backup, 484)? == 0x6141_7272
                    && read_u32(&backup, 508)? == 0xAA55_0000 {
                    put_u32(&mut backup, 488, u32::MAX);
                    put_u32(&mut backup, 492, u32::MAX);
                    self.write_volume_sector(backup_info, &backup)?;
                }
            }
        }

        Ok(())
    }

    fn next_cluster(&mut self, cluster: u32) -> Result<ClusterLink, FsError> {
        self.validate_cluster(cluster)?;
        let value = self.read_fat_entry(cluster)?;

        if value >= FAT32_EOC_MIN { return Ok(ClusterLink::End); }
        if value == FAT32_BAD_CLUSTER { return Err(FsError::BadCluster); }
        if value == 0 || value == 1 || value >= FAT32_RESERVED_MIN {
            return Err(FsError::InvalidCluster);
        }
        self.validate_cluster(value)?;
        Ok(ClusterLink::Next(value))
    }

    fn read_volume_sector(
        &mut self,
        relative_lba: u64,
        output: &mut [u8; SECTOR_SIZE],
    ) -> Result<(), FsError> {
        if relative_lba >= self.volume_sectors { return Err(FsError::InvalidVolume); }
        let absolute = self.partition_start.checked_add(relative_lba)
            .ok_or(FsError::InvalidPartition)?;
        let partition_end = self.partition_start.checked_add(self.partition_sectors)
            .ok_or(FsError::InvalidPartition)?;
        if absolute >= partition_end { return Err(FsError::InvalidPartition); }
        self.device.read_sector(absolute, output).map_err(|_| FsError::DeviceIo)
    }

    fn write_volume_sector(
        &mut self,
        relative_lba: u64,
        input: &[u8; SECTOR_SIZE],
    ) -> Result<(), FsError> {
        if relative_lba >= self.volume_sectors {
            return Err(FsError::InvalidVolume);
        }
        let absolute = self.partition_start.checked_add(relative_lba)
            .ok_or(FsError::InvalidPartition)?;
        let partition_end = self.partition_start.checked_add(self.partition_sectors)
            .ok_or(FsError::InvalidPartition)?;
        if absolute >= partition_end {
            return Err(FsError::InvalidPartition);
        }

        match self.device.write_sector(absolute, input) {
            Ok(()) => Ok(()),
            Err(BlockIoError::ReadOnly) => Err(FsError::ReadOnly),
            Err(BlockIoError::Io) => Err(FsError::DeviceIo),
        }
    }
}

fn encode_short_name(name: &str) -> Result<[u8; 11], FsError> {
    let (base, extension) = match name.split_once('.') {
        Some((base, extension)) => {
            if extension.contains('.') { return Err(FsError::UnsupportedName); }
            (base, extension)
        }
        None => (name, ""),
    };
    if base.is_empty() || base.len() > 8 || extension.len() > 3 {
        return Err(FsError::UnsupportedName);
    }

    let mut result = [b' '; 11];
    for (index, byte) in base.bytes().enumerate() {
        if !valid_short_name_byte(byte) { return Err(FsError::UnsupportedName); }
        result[index] = byte.to_ascii_uppercase();
    }
    for (index, byte) in extension.bytes().enumerate() {
        if !valid_short_name_byte(byte) { return Err(FsError::UnsupportedName); }
        result[8 + index] = byte.to_ascii_uppercase();
    }
    Ok(result)
}

fn valid_short_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(
        byte,
        b'$' | b'%' | b'\'' | b'-' | b'_' | b'@' | b'~' | 0x60
            | b'!' | b'(' | b')' | b'{' | b'}' | b'^' | b'#' | b'&'
    )
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}
fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, FsError> {
    let pair = bytes.get(offset..offset + 2).ok_or(FsError::InvalidBootSector)?;
    Ok(u16::from_le_bytes([pair[0], pair[1]]))
}
fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, FsError> {
    let word = bytes.get(offset..offset + 4).ok_or(FsError::InvalidBootSector)?;
    Ok(u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::{read_u16, read_u32, BlockDevice, BlockIoError, Fat32, FsError, SECTOR_SIZE};
    use std::vec::Vec;

    struct FakeDisk { sectors: Vec<(u64, [u8; SECTOR_SIZE])>, count: u64 }

    impl FakeDisk {
        fn new() -> Self {
            let mut disk = Self { sectors: Vec::new(), count: 70_000 };
            let mut boot = [0_u8; SECTOR_SIZE];
            put_u16(&mut boot, 11, 512);
            boot[13] = 1;
            put_u16(&mut boot, 14, 32);
            boot[16] = 2;
            put_u32(&mut boot, 32, 70_000);
            put_u32(&mut boot, 36, 600);
            put_u32(&mut boot, 44, 2);
            boot[510] = 0x55;
            boot[511] = 0xAA;
            disk.write(0, boot);
            disk.set_fat(2, 0x0FFF_FFFF);
            disk
        }
        fn write(&mut self, lba: u64, data: [u8; SECTOR_SIZE]) {
            if let Some((_, old)) = self.sectors.iter_mut().find(|(key, _)| *key == lba) {
                *old = data;
            } else {
                self.sectors.push((lba, data));
            }
        }
        fn set_fat(&mut self, cluster: u32, value: u32) {
            let offset = u64::from(cluster) * 4;
            let lba = 32 + offset / SECTOR_SIZE as u64;
            let index = (offset % SECTOR_SIZE as u64) as usize;
            let mut sector = [0_u8; SECTOR_SIZE];
            if let Some((_, old)) = self.sectors.iter().find(|(key, _)| *key == lba) {
                sector = *old;
            }
            put_u32(&mut sector, index, value);
            self.write(lba, sector);
        }
        fn add_entry(&mut self, dir: u32, slot: usize, name: &[u8; 11],
            attr: u8, cluster: u32, size: u32) {
            let lba = 1232 + u64::from(dir - 2);
            let mut sector = [0_u8; SECTOR_SIZE];
            if let Some((_, old)) = self.sectors.iter().find(|(key, _)| *key == lba) {
                sector = *old;
            }
            let offset = slot * 32;
            sector[offset..offset + 11].copy_from_slice(name);
            sector[offset + 11] = attr;
            put_u16(&mut sector, offset + 20, (cluster >> 16) as u16);
            put_u16(&mut sector, offset + 26, cluster as u16);
            put_u32(&mut sector, offset + 28, size);
            self.write(lba, sector);
        }
        fn add_file(&mut self, dir: u32, slot: usize, name: &[u8; 11],
            cluster: u32, data: &[u8]) {
            self.add_entry(dir, slot, name, 0x20, cluster, data.len() as u32);
            for (index, chunk) in data.chunks(SECTOR_SIZE).enumerate() {
                let current = cluster + index as u32;
                let lba = 1232 + u64::from(current - 2);
                let mut sector = [0_u8; SECTOR_SIZE];
                sector[..chunk.len()].copy_from_slice(chunk);
                self.write(lba, sector);
                self.set_fat(current, 0x0FFF_FFFF);
            }
        }
    }

    impl BlockDevice for FakeDisk {
        fn sector_count(&self) -> u64 { self.count }
        fn read_sector(&mut self, lba: u64, output: &mut [u8; SECTOR_SIZE])
            -> Result<(), BlockIoError> {
            if lba >= self.count { return Err(BlockIoError::Io); }
            *output = [0; SECTOR_SIZE];
            if let Some((_, data)) = self.sectors.iter().find(|(key, _)| *key == lba) {
                *output = *data;
            }
            Ok(())
        }
        fn write_sector(&mut self, lba: u64, input: &[u8; SECTOR_SIZE])
            -> Result<(), BlockIoError> {
            if lba >= self.count { return Err(BlockIoError::Io); }
            self.write(lba, *input);
            Ok(())
        }
    }

    fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    const HELLO: [u8; 11] = *b"HELLO   TXT";
    const BIG: [u8; 11] = *b"BIG     BIN";
    const DOCS: [u8; 11] = *b"DOCS       ";
    const NOTE: [u8; 11] = *b"NOTE    TXT";

    struct ReadOnlyDisk;

    impl BlockDevice for ReadOnlyDisk {
        fn sector_count(&self) -> u64 { 1 }
        fn read_sector(&mut self, lba: u64, output: &mut [u8; SECTOR_SIZE])
            -> Result<(), BlockIoError> {
            if lba != 0 { return Err(BlockIoError::Io); }
            *output = [0; SECTOR_SIZE];
            Ok(())
        }
    }

    #[test]
    fn block_device_defaults_to_read_only() {
        let mut disk = ReadOnlyDisk;
        let input = [0x5A_u8; SECTOR_SIZE];
        assert_eq!(
            BlockDevice::write_sector(&mut disk, 0, &input),
            Err(BlockIoError::ReadOnly)
        );
    }

    #[test]
    fn block_device_sector_write_is_visible_to_a_subsequent_read() {
        let mut disk = FakeDisk::new();
        let mut source = [0_u8; SECTOR_SIZE];
        source[..8].copy_from_slice(b"RUSTOSIO");
        BlockDevice::write_sector(&mut disk, 69_999, &source).unwrap();

        let mut output = [0_u8; SECTOR_SIZE];
        BlockDevice::read_sector(&mut disk, 69_999, &mut output).unwrap();
        assert_eq!(output, source);
    }

    #[test]
    fn block_device_rejects_writes_outside_the_device() {
        let mut disk = FakeDisk::new();
        let source = [0xA5_u8; SECTOR_SIZE];
        assert_eq!(
            BlockDevice::write_sector(&mut disk, 70_000, &source),
            Err(BlockIoError::Io)
        );
    }

    #[test]
    fn creates_a_root_file_and_reads_back_its_contents() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"existing file");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut scratch = [0_u32; 4];

        let created = fs
            .create_file("NEW.TXT", b"new file contents", &mut scratch)
            .unwrap();
        assert_eq!(created.short_name(), b"NEW     TXT");
        assert_eq!(created.first_cluster, 4);
        assert_eq!(created.size, b"new file contents".len() as u32);
        let mut directory_sector = [0_u8; SECTOR_SIZE];
        fs.device.read_sector(1232, &mut directory_sector).unwrap();
        assert_eq!(read_u16(&directory_sector, 16 + 32).unwrap(), 0x0021);
        assert_eq!(read_u16(&directory_sector, 18 + 32).unwrap(), 0x0021);
        assert_eq!(read_u16(&directory_sector, 24 + 32).unwrap(), 0x0021);

        let mut output = [0_u8; 64];
        let length = fs.read_file("NEW.TXT", &mut output).unwrap();
        assert_eq!(&output[..length], b"new file contents");

        let mut entries = [super::DirectoryEntry::empty(); 4];
        let count = fs.list_directory("/", &mut entries).unwrap();
        assert_eq!(count, 2);
        assert_eq!(entries[1].short_name(), b"NEW     TXT");
    }

    #[test]
    fn creates_a_multi_cluster_file_and_mirrors_its_fat_chain() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"existing file");
        let input = [0x5A_u8; 600];
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut scratch = [0_u32; 4];

        let created = fs.create_file("BIG.BIN", &input, &mut scratch).unwrap();
        assert_eq!(created.first_cluster, 4);
        assert_eq!(scratch[..2], [4, 5]);

        let mut output = [0_u8; 600];
        assert_eq!(fs.read_file("BIG.BIN", &mut output), Ok(600));
        assert_eq!(output, input);

        let mut primary = [0_u8; SECTOR_SIZE];
        let mut secondary = [0_u8; SECTOR_SIZE];
        fs.device.read_sector(32, &mut primary).unwrap();
        fs.device.read_sector(632, &mut secondary).unwrap();
        assert_eq!(read_u32(&primary, 16).unwrap() & 0x0FFF_FFFF, 5);
        assert_eq!(read_u32(&primary, 20).unwrap() & 0x0FFF_FFFF, 0x0FFF_FFFF);
        assert_eq!(read_u32(&secondary, 16).unwrap() & 0x0FFF_FFFF, 5);
        assert_eq!(read_u32(&secondary, 20).unwrap() & 0x0FFF_FFFF, 0x0FFF_FFFF);
    }

    #[test]
    fn deletes_a_file_then_reclaims_its_cluster_chain() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"delete me");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut old_scratch = [0_u32; 4];

        let report = fs.delete_file("HELLO.TXT", &mut old_scratch).unwrap();
        assert_eq!(report.short_name, *b"HELLO   TXT");
        assert_eq!(report.reclaimed_clusters, 1);
        assert!(report.cleanup_complete);
        assert_eq!(old_scratch[0], 3);
        assert_eq!(fs.read_file("HELLO.TXT", &mut [0_u8; 64]), Err(FsError::NotFound));
        assert_eq!(fs.read_fat_entry(3), Ok(0));
    }

    #[test]
    fn deletes_an_empty_file_without_freeing_clusters() {
        let mut disk = FakeDisk::new();
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut create_scratch = [];
        fs.create_file("EMPTY.TXT", b"", &mut create_scratch).unwrap();

        let mut delete_scratch = [];
        let report = fs.delete_file("EMPTY.TXT", &mut delete_scratch).unwrap();
        assert_eq!(report.reclaimed_clusters, 0);
        assert!(report.cleanup_complete);
        assert_eq!(fs.read_file("EMPTY.TXT", &mut [0_u8; 1]), Err(FsError::NotFound));
    }

    #[test]
    fn insufficient_delete_scratch_preserves_the_original_file() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"keep original bytes");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut scratch = [];

        assert_eq!(
            fs.delete_file("HELLO.TXT", &mut scratch),
            Err(FsError::BufferTooSmall)
        );
        let mut readback = [0_u8; 64];
        let length = fs.read_file("HELLO.TXT", &mut readback).unwrap();
        assert_eq!(&readback[..length], b"keep original bytes");
        assert_eq!(fs.read_fat_entry(3), Ok(0x0FFF_FFFF));
    }

    #[test]
    fn replaces_a_file_with_copy_on_write_and_reclaims_the_old_chain() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"old");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let new_contents = [0x4A_u8; 600];
        let mut old_scratch = [0_u32; 4];
        let mut new_scratch = [0_u32; 4];

        let report = fs
            .replace_file(
                "HELLO.TXT",
                &new_contents,
                &mut old_scratch,
                &mut new_scratch,
            )
            .unwrap();

        assert_eq!(report.entry.first_cluster, 4);
        assert_eq!(report.entry.size, 600);
        assert_eq!(report.reclaimed_clusters, 1);
        assert!(report.cleanup_complete);
        assert_eq!(old_scratch[0], 3);
        assert_eq!(new_scratch[..2], [4, 5]);

        let mut readback = [0_u8; 600];
        assert_eq!(fs.read_file("HELLO.TXT", &mut readback), Ok(600));
        assert_eq!(readback, new_contents);
        assert_eq!(fs.read_fat_entry(3), Ok(0));
        assert_eq!(fs.read_fat_entry(4), Ok(5));
        assert_eq!(fs.read_fat_entry(5), Ok(0x0FFF_FFFF));
    }

    #[test]
    fn replacing_with_an_empty_file_reclaims_the_previous_cluster_chain() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"previous data");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut old_scratch = [0_u32; 2];
        let mut new_scratch = [];

        let report = fs
            .replace_file(
                "HELLO.TXT",
                b"",
                &mut old_scratch,
                &mut new_scratch,
            )
            .unwrap();

        assert_eq!(report.entry.first_cluster, 0);
        assert_eq!(report.entry.size, 0);
        assert_eq!(report.reclaimed_clusters, 1);
        assert!(report.cleanup_complete);
        let mut readback = [0_u8; 16];
        assert_eq!(fs.read_file("HELLO.TXT", &mut readback), Ok(0));
        assert_eq!(fs.read_fat_entry(3), Ok(0));
    }

    #[test]
    fn insufficient_old_chain_scratch_preserves_the_original_file() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"keep original bytes");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut old_scratch = [];
        let mut new_scratch = [0_u32; 4];

        assert_eq!(
            fs.replace_file(
                "HELLO.TXT",
                b"replacement",
                &mut old_scratch,
                &mut new_scratch,
            ),
            Err(FsError::BufferTooSmall)
        );

        let mut readback = [0_u8; 64];
        let length = fs.read_file("HELLO.TXT", &mut readback).unwrap();
        assert_eq!(&readback[..length], b"keep original bytes");
        assert_eq!(fs.read_fat_entry(3), Ok(0x0FFF_FFFF));
        assert_eq!(fs.read_fat_entry(4), Ok(0));
    }

    #[test]
    fn refuses_to_replace_an_existing_file() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"keep existing contents");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut scratch = [0_u32; 2];

        assert_eq!(
            fs.create_file("HELLO.TXT", b"replacement", &mut scratch),
            Err(FsError::AlreadyExists)
        );
        let mut output = [0_u8; 64];
        let length = fs.read_file("HELLO.TXT", &mut output).unwrap();
        assert_eq!(&output[..length], b"keep existing contents");
    }

    #[test]
    fn rejects_insufficient_cluster_scratch_before_allocating() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"existing file");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let input = [0x71_u8; 600];
        let mut scratch = [0_u32; 1];

        assert_eq!(
            fs.create_file("TOOBIG.BIN", &input, &mut scratch),
            Err(FsError::BufferTooSmall)
        );
        assert_eq!(fs.read_fat_entry(4), Ok(0));
        assert_eq!(fs.lookup("TOOBIG.BIN"), Err(FsError::NotFound));
    }

    #[test]
    fn creates_an_empty_file_without_allocating_clusters() {
        let mut disk = FakeDisk::new();
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut scratch = [];
        let created = fs.create_file("EMPTY.TXT", b"", &mut scratch).unwrap();

        assert_eq!(created.first_cluster, 0);
        assert_eq!(created.size, 0);
        let mut output = [0_u8; 1];
        assert_eq!(fs.read_file("EMPTY.TXT", &mut output), Ok(0));
        assert_eq!(fs.read_fat_entry(3), Ok(0));
    }

    #[test]
    fn rejects_unsupported_long_file_names_before_writing() {
        let mut disk = FakeDisk::new();
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut scratch = [0_u32; 2];

        assert_eq!(
            fs.create_file("a very long file name.txt", b"data", &mut scratch),
            Err(FsError::UnsupportedName)
        );
        assert_eq!(fs.read_fat_entry(3), Ok(0));
    }

    #[test]
    fn mounts_a_valid_fat32_volume() {
        let mut disk = FakeDisk::new();
        let fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        assert_eq!(fs.root_cluster(), 2);
        assert_eq!(fs.sectors_per_cluster(), 1);
    }
    #[test]
    fn lists_root_directory_entries_without_volume_labels_or_lfn_records() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"Hello");
        disk.add_entry(2, 1, &DOCS, 0x10, 4, 0);
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut entries = [super::DirectoryEntry::empty(); 4];
        let count = fs.list_directory("/", &mut entries).unwrap();
        assert_eq!(count, 2);
        assert_eq!(entries[0].short_name(), &HELLO);
        assert_eq!(entries[1].short_name(), &DOCS);
        assert!(!entries[0].is_directory());
        assert!(entries[1].is_directory());
    }

    #[test]
    fn lists_nested_directory_entries_and_truncates_to_output_capacity() {
        let mut disk = FakeDisk::new();
        disk.set_fat(4, 0x0FFF_FFFF);
        disk.add_entry(2, 0, &DOCS, 0x10, 4, 0);
        disk.add_file(4, 0, &NOTE, 5, b"nested note");
        disk.add_file(4, 1, &HELLO, 6, b"another note");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut entries = [super::DirectoryEntry::empty(); 1];
        let count = fs.list_directory("docs", &mut entries).unwrap();
        assert_eq!(count, 1);
        assert_eq!(entries[0].short_name(), &NOTE);
    }

    #[test]
    fn refuses_to_list_a_regular_file_as_a_directory() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"Hello");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut entries = [super::DirectoryEntry::empty(); 4];
        assert_eq!(
            fs.list_directory("HELLO.TXT", &mut entries),
            Err(FsError::NotDirectory)
        );
    }

    #[test]
    fn reads_a_root_directory_file() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"Hello from FAT32");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut output = [0_u8; 32];
        let len = fs.read_file("/hello.txt", &mut output).unwrap();
        assert_eq!(&output[..len], b"Hello from FAT32");
    }
    #[test]
    fn resolves_nested_directories() {
        let mut disk = FakeDisk::new();
        disk.set_fat(4, 0x0FFF_FFFF);
        disk.add_entry(2, 0, &DOCS, 0x10, 4, 0);
        disk.add_file(4, 0, &NOTE, 5, b"nested note");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut output = [0_u8; 32];
        let len = fs.read_file("docs/NOTE.TXT", &mut output).unwrap();
        assert_eq!(&output[..len], b"nested note");
    }
    #[test]
    fn reads_files_across_multiple_clusters() {
        let mut disk = FakeDisk::new();
        disk.add_entry(2, 0, &BIG, 0x20, 3, 600);
        disk.write(1233, [b'A'; SECTOR_SIZE]);
        disk.write(1236, [b'B'; SECTOR_SIZE]);
        disk.set_fat(3, 6);
        disk.set_fat(6, 0x0FFF_FFFF);
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        let mut output = [0_u8; 600];
        assert_eq!(fs.read_file("BIG.BIN", &mut output), Ok(600));
        assert!(output[..512].iter().all(|b| *b == b'A'));
        assert!(output[512..].iter().all(|b| *b == b'B'));
    }
    #[test]
    fn rejects_a_too_small_output_buffer() {
        let mut disk = FakeDisk::new();
        disk.add_file(2, 0, &HELLO, 3, b"contents");
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        assert_eq!(fs.read_file("HELLO.TXT", &mut [0_u8; 4]), Err(FsError::BufferTooSmall));
    }
    #[test]
    fn rejects_bad_clusters_in_file_chains() {
        let mut disk = FakeDisk::new();
        disk.add_entry(2, 0, &BIG, 0x20, 3, 600);
        disk.set_fat(3, 0x0FFF_FFF7);
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        assert_eq!(fs.read_file("BIG.BIN", &mut [0_u8; 600]), Err(FsError::BadCluster));
    }
    #[test]
    fn rejects_directory_as_file_and_unsupported_names() {
        let mut disk = FakeDisk::new();
        disk.set_fat(4, 0x0FFF_FFFF);
        disk.add_entry(2, 0, &DOCS, 0x10, 4, 0);
        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        assert_eq!(fs.read_file("DOCS", &mut [0_u8; 16]), Err(FsError::IsDirectory));
        assert_eq!(fs.read_file("long filename.txt", &mut [0_u8; 16]), Err(FsError::UnsupportedName));
    }
    #[test]
    fn rejects_volumes_below_the_fat32_cluster_count_minimum() {
        let mut disk = FakeDisk::new();
        let mut boot = [0_u8; SECTOR_SIZE];
        put_u16(&mut boot, 11, 512);
        boot[13] = 1;
        put_u16(&mut boot, 14, 32);
        boot[16] = 2;
        put_u32(&mut boot, 32, 11_232);
        put_u32(&mut boot, 36, 600);
        put_u32(&mut boot, 44, 2);
        boot[510] = 0x55;
        boot[511] = 0xAA;
        disk.write(0, boot);

        assert_eq!(
            Fat32::mount(&mut disk, 0, 70_000).err(),
            Some(FsError::InvalidVolume)
        );
    }

    #[test]
    fn rejects_a_fat_too_small_for_the_volume_cluster_count() {
        let mut disk = FakeDisk::new();
        let mut boot = [0_u8; SECTOR_SIZE];
        put_u16(&mut boot, 11, 512);
        boot[13] = 1;
        put_u16(&mut boot, 14, 32);
        boot[16] = 2;
        put_u32(&mut boot, 32, 70_000);
        put_u32(&mut boot, 36, 1);
        put_u32(&mut boot, 44, 2);
        boot[510] = 0x55;
        boot[511] = 0xAA;
        disk.write(0, boot);

        assert_eq!(
            Fat32::mount(&mut disk, 0, 70_000).err(),
            Some(FsError::InvalidFat)
        );
    }

    #[test]
    fn reports_premature_end_of_chain_when_a_file_is_truncated() {
        let mut disk = FakeDisk::new();
        disk.add_entry(2, 0, &BIG, 0x20, 3, 600);
        disk.write(1233, [b'A'; SECTOR_SIZE]);
        disk.set_fat(3, 0x0FFF_FFFF);

        let mut fs = Fat32::mount(&mut disk, 0, 70_000).unwrap();
        assert_eq!(
            fs.read_file("BIG.BIN", &mut [0_u8; 600]),
            Err(FsError::PrematureEndOfChain)
        );
    }

    #[test]
    fn validates_partition_bounds_and_boot_sector() {
        let mut disk = FakeDisk::new();
        assert_eq!(Fat32::mount(&mut disk, 69_000, 2_000).err(), Some(FsError::InvalidPartition));
        disk.write(0, [0; SECTOR_SIZE]);
        assert_eq!(Fat32::mount(&mut disk, 0, 70_000).err(), Some(FsError::InvalidBootSector));
    }
}
