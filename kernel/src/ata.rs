use rustos_fat32_core::{BlockDevice, BlockIoError, DirectoryEntry, Fat32, FileReplaceReport, FsError, SECTOR_SIZE};
use x86_64::instructions::port::Port;

const PRIMARY_COMMAND_BASE: u16 = 0x1F0;
const PRIMARY_CONTROL_PORT: u16 = 0x3F6;
const DATA_REGISTER: u16 = 0;
const SECTOR_COUNT_REGISTER: u16 = 2;
const LBA_LOW_REGISTER: u16 = 3;
const LBA_MID_REGISTER: u16 = 4;
const LBA_HIGH_REGISTER: u16 = 5;
const DRIVE_HEAD_REGISTER: u16 = 6;
const STATUS_COMMAND_REGISTER: u16 = 7;

const STATUS_ERROR: u8 = 1 << 0;
const STATUS_DEVICE_FAULT: u8 = 1 << 5;
const STATUS_DRQ: u8 = 1 << 3;
const STATUS_BUSY: u8 = 1 << 7;
const COMMAND_WRITE_SECTORS: u8 = 0x30;
const COMMAND_FLUSH_CACHE: u8 = 0xE7;
const MAX_POLL_ITERATIONS: usize = 1_000_000;
const LBA28_LIMIT: u64 = 1 << 28;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtaError {
    NoDevice,
    UnsupportedDevice,
    UnsupportedCapacity,
    FlushCacheUnsupported,
    Timeout,
    DeviceError,
    DeviceFault,
    OutOfRange,
}

/// One identified ATA disk on the primary IDE channel.
///
/// This driver supports 512-byte logical sectors and LBA28 reads only.
/// It never writes to the device and does not enable ATA IRQs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtaPioDisk {
    drive: u8,
    sectors: u64,
    flush_cache_supported: bool,
}

impl AtaPioDisk {
    /// Identifies primary-channel master (0) or slave (1).
    pub fn identify_primary(drive: u8) -> Result<Self, AtaError> {
        if drive > 1 {
            return Err(AtaError::UnsupportedDevice);
        }

        unsafe {
            let mut control = Port::<u8>::new(PRIMARY_CONTROL_PORT);
            let mut drive_head = Port::<u8>::new(PRIMARY_COMMAND_BASE + DRIVE_HEAD_REGISTER);
            let mut sector_count = Port::<u8>::new(PRIMARY_COMMAND_BASE + SECTOR_COUNT_REGISTER);
            let mut lba_low = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_LOW_REGISTER);
            let mut lba_mid = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_MID_REGISTER);
            let mut lba_high = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_HIGH_REGISTER);
            let mut command = Port::<u8>::new(PRIMARY_COMMAND_BASE + STATUS_COMMAND_REGISTER);

            // Disable device interrupts: this driver is deliberately polled.
            control.write(0x02);
            drive_head.write(0xA0 | (drive << 4));
            delay_400ns();
            sector_count.write(0);
            lba_low.write(0);
            lba_mid.write(0);
            lba_high.write(0);
            command.write(0xEC); // IDENTIFY DEVICE
        }

        let initial_status = read_status();
        if initial_status == 0 || initial_status == 0xFF {
            return Err(AtaError::NoDevice);
        }

        wait_not_busy()?;

        let (lba_mid, lba_high) = unsafe {
            let mut mid = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_MID_REGISTER);
            let mut high = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_HIGH_REGISTER);
            (mid.read(), high.read())
        };
        if lba_mid != 0 || lba_high != 0 {
            return Err(AtaError::UnsupportedDevice);
        }

        wait_for_data_request()?;

        let (lba_supported, flush_cache_supported, sectors_28) = unsafe {
            let mut data = Port::<u16>::new(PRIMARY_COMMAND_BASE + DATA_REGISTER);
            let mut lba_supported = false;
            let mut flush_cache_supported = false;
            let mut capacity_low = 0_u16;
            let mut capacity_high = 0_u16;

            for index in 0..256 {
                let word = data.read();
                match index {
                    49 => lba_supported = word & (1 << 9) != 0,
                    83 => {
                        let valid = word & 0xC000 == 0x4000;
                        flush_cache_supported = valid && word & (1 << 12) != 0;
                    },
                    60 => capacity_low = word,
                    61 => capacity_high = word,
                    _ => {}
                }
            }

            (
                lba_supported,
                flush_cache_supported,
                u32::from(capacity_low) | (u32::from(capacity_high) << 16),
            )
        };

        if !lba_supported {
            return Err(AtaError::UnsupportedDevice);
        }

        let sectors = u64::from(sectors_28);
        if sectors == 0 || sectors > LBA28_LIMIT {
            return Err(AtaError::UnsupportedCapacity);
        }

        wait_not_busy()?;
        Ok(Self { drive, sectors, flush_cache_supported })
    }

    /// Probes primary IDE master and slave; an empty bay is non-fatal.
    pub fn probe_primary() -> [Option<Self>; 2] {
        [
            Self::identify_primary(0).ok(),
            Self::identify_primary(1).ok(),
        ]
    }

    pub const fn capacity_sectors(&self) -> u64 {
        self.sectors
    }

    pub const fn write_supported(&self) -> bool {
        self.flush_cache_supported
    }

    /// Reads one 512-byte sector using ATA READ SECTORS (28-bit LBA).
    pub fn read_sector(
        &mut self,
        lba: u64,
        output: &mut [u8; SECTOR_SIZE],
    ) -> Result<(), AtaError> {
        if lba >= self.sectors || lba >= LBA28_LIMIT {
            return Err(AtaError::OutOfRange);
        }

        unsafe {
            let mut control = Port::<u8>::new(PRIMARY_CONTROL_PORT);
            let mut drive_head = Port::<u8>::new(PRIMARY_COMMAND_BASE + DRIVE_HEAD_REGISTER);
            let mut sector_count = Port::<u8>::new(PRIMARY_COMMAND_BASE + SECTOR_COUNT_REGISTER);
            let mut lba_low = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_LOW_REGISTER);
            let mut lba_mid = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_MID_REGISTER);
            let mut lba_high = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_HIGH_REGISTER);
            let mut command = Port::<u8>::new(PRIMARY_COMMAND_BASE + STATUS_COMMAND_REGISTER);

            control.write(0x02);
            drive_head.write(
                0xE0 | (self.drive << 4) | (((lba >> 24) as u8) & 0x0F),
            );
            delay_400ns();
            sector_count.write(1);
            lba_low.write(lba as u8);
            lba_mid.write((lba >> 8) as u8);
            lba_high.write((lba >> 16) as u8);
            command.write(0x20); // READ SECTORS
        }

        wait_for_data_request()?;

        unsafe {
            let mut data = Port::<u16>::new(PRIMARY_COMMAND_BASE + DATA_REGISTER);
            for bytes in output.chunks_exact_mut(2) {
                let word = data.read().to_le_bytes();
                bytes[0] = word[0];
                bytes[1] = word[1];
            }
        }

        wait_not_busy()
    }

    /// Writes one 512-byte sector using ATA WRITE SECTORS (28-bit LBA).
    ///
    /// The driver rejects devices that do not advertise FLUSH CACHE support.
    /// The data transfer is followed by FLUSH CACHE (E7h), so success means the
    /// device acknowledged both the sector write and its cache flush.
    pub fn write_sector(
        &mut self,
        lba: u64,
        input: &[u8; SECTOR_SIZE],
    ) -> Result<(), AtaError> {
        if lba >= self.sectors || lba >= LBA28_LIMIT {
            return Err(AtaError::OutOfRange);
        }
        if !self.flush_cache_supported {
            return Err(AtaError::FlushCacheUnsupported);
        }

        wait_not_busy()?;

        unsafe {
            let mut control = Port::<u8>::new(PRIMARY_CONTROL_PORT);
            let mut drive_head = Port::<u8>::new(PRIMARY_COMMAND_BASE + DRIVE_HEAD_REGISTER);
            let mut sector_count = Port::<u8>::new(PRIMARY_COMMAND_BASE + SECTOR_COUNT_REGISTER);
            let mut lba_low = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_LOW_REGISTER);
            let mut lba_mid = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_MID_REGISTER);
            let mut lba_high = Port::<u8>::new(PRIMARY_COMMAND_BASE + LBA_HIGH_REGISTER);
            let mut command = Port::<u8>::new(PRIMARY_COMMAND_BASE + STATUS_COMMAND_REGISTER);

            control.write(0x02);
            drive_head.write(
                0xE0 | (self.drive << 4) | (((lba >> 24) as u8) & 0x0F),
            );
            delay_400ns();
            sector_count.write(1);
            lba_low.write(lba as u8);
            lba_mid.write((lba >> 8) as u8);
            lba_high.write((lba >> 16) as u8);
            command.write(COMMAND_WRITE_SECTORS);
        }

        wait_for_data_request()?;

        unsafe {
            let mut data = Port::<u16>::new(PRIMARY_COMMAND_BASE + DATA_REGISTER);
            for bytes in input.chunks_exact(2) {
                data.write(u16::from_le_bytes([bytes[0], bytes[1]]));
            }
        }

        wait_not_busy()?;

        // Force volatile write cache contents to stable media before success.
        unsafe {
            let mut command = Port::<u8>::new(PRIMARY_COMMAND_BASE + STATUS_COMMAND_REGISTER);
            command.write(COMMAND_FLUSH_CACHE);
        }
        wait_not_busy()
    }
}

impl BlockDevice for AtaPioDisk {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn read_sector(
        &mut self,
        lba: u64,
        output: &mut [u8; SECTOR_SIZE],
    ) -> Result<(), BlockIoError> {
        AtaPioDisk::read_sector(self, lba, output).map_err(|_| BlockIoError::Io)
    }

    fn write_sector(
        &mut self,
        lba: u64,
        input: &[u8; SECTOR_SIZE],
    ) -> Result<(), BlockIoError> {
        if !self.flush_cache_supported {
            return Err(BlockIoError::ReadOnly);
        }
        AtaPioDisk::write_sector(self, lba, input).map_err(|_| BlockIoError::Io)
    }
}

/// Finds a supported FAT32 superfloppy or primary MBR partition.
///
/// This helper deliberately ignores GPT, extended partitions and unsupported
/// partition types. Every candidate is validated by the bounded FAT32 parser.
fn find_fat32_volume<D: BlockDevice>(device: &mut D) -> Result<(u64, u64), FsError> {
    let total_sectors = device.sector_count();
    if total_sectors == 0 {
        return Err(FsError::InvalidPartition);
    }

    if Fat32::mount(&mut *device, 0, total_sectors).is_ok() {
        return Ok((0, total_sectors));
    }

    let mut mbr = [0_u8; SECTOR_SIZE];
    device.read_sector(0, &mut mbr).map_err(|_| FsError::DeviceIo)?;
    if mbr[510] != 0x55 || mbr[511] != 0xAA {
        return Err(FsError::InvalidPartition);
    }

    let mut last_error = FsError::NotFound;
    for index in 0..4 {
        let start = 446 + index * 16;
        let entry = &mbr[start..start + 16];
        if !matches!(entry[4], 0x0B | 0x0C | 0x1B | 0x1C) {
            continue;
        }

        let first_lba = u64::from(u32::from_le_bytes([
            entry[8], entry[9], entry[10], entry[11],
        ]));
        let sectors = u64::from(u32::from_le_bytes([
            entry[12], entry[13], entry[14], entry[15],
        ]));
        let Some(end) = first_lba.checked_add(sectors) else {
            last_error = FsError::InvalidPartition;
            continue;
        };
        if first_lba == 0 || sectors == 0 || end > total_sectors {
            last_error = FsError::InvalidPartition;
            continue;
        }

        match Fat32::mount(&mut *device, first_lba, sectors) {
            Ok(_) => return Ok((first_lba, sectors)),
            Err(error) => last_error = error,
        }
    }

    Err(last_error)
}

/// Reads a file from the first supported FAT32 volume on this disk.
///
/// FAT paths use 8.3 short names. The caller supplies the complete fixed-size
/// output buffer; larger files are rejected instead of partially copied.
pub fn read_fat32_file<D: BlockDevice>(
    device: &mut D,
    path: &str,
    output: &mut [u8],
) -> Result<usize, FsError> {
    let (partition_start, partition_sectors) = find_fat32_volume(device)?;
    let mut filesystem = Fat32::mount(device, partition_start, partition_sectors)?;
    filesystem.read_file(path, output)
}

/// Lists a directory from the first supported FAT32 volume on this disk.
///
/// The caller controls the maximum entry count through the output slice.
pub fn list_fat32_directory<D: BlockDevice>(
    device: &mut D,
    path: &str,
    output: &mut [DirectoryEntry],
) -> Result<usize, FsError> {
    let (partition_start, partition_sectors) = find_fat32_volume(device)?;
    let mut filesystem = Fat32::mount(device, partition_start, partition_sectors)?;
    filesystem.list_directory(path, output)
}

/// Creates a new FAT32 8.3 file in an existing directory on this disk.
///
/// The caller controls the maximum allocation through the scratch cluster slice.
/// This remains a create-only operation: existing files are not replaced.
pub fn create_fat32_file<D: BlockDevice>(
    device: &mut D,
    path: &str,
    input: &[u8],
    cluster_scratch: &mut [u32],
) -> Result<DirectoryEntry, FsError> {
    let (partition_start, partition_sectors) = find_fat32_volume(device)?;
    let mut filesystem = Fat32::mount(device, partition_start, partition_sectors)?;
    filesystem.create_file(path, input, cluster_scratch)
}

/// Replaces an existing FAT32 8.3 file using bounded copy-on-write allocation.
pub fn replace_fat32_file<D: BlockDevice>(
    device: &mut D,
    path: &str,
    input: &[u8],
    old_cluster_scratch: &mut [u32],
    new_cluster_scratch: &mut [u32],
) -> Result<FileReplaceReport, FsError> {
    let (partition_start, partition_sectors) = find_fat32_volume(device)?;
    let mut filesystem = Fat32::mount(device, partition_start, partition_sectors)?;
    filesystem.replace_file(
        path,
        input,
        old_cluster_scratch,
        new_cluster_scratch,
    )
}

/// Compatibility helper retained for the QEMU storage smoke test.
pub fn read_rustos_txt<D: BlockDevice>(
    device: &mut D,
    output: &mut [u8],
) -> Result<usize, FsError> {
    read_fat32_file(device, "RUSTOS.TXT", output)
}

fn read_status() -> u8 {
    let mut status = Port::<u8>::new(PRIMARY_COMMAND_BASE + STATUS_COMMAND_REGISTER);
    unsafe { status.read() }
}

fn delay_400ns() {
    let mut alternate_status = Port::<u8>::new(PRIMARY_CONTROL_PORT);
    unsafe {
        let _ = alternate_status.read();
        let _ = alternate_status.read();
        let _ = alternate_status.read();
        let _ = alternate_status.read();
    }
}

fn wait_not_busy() -> Result<(), AtaError> {
    for _ in 0..MAX_POLL_ITERATIONS {
        let status = read_status();
        if status == 0 || status == 0xFF {
            return Err(AtaError::NoDevice);
        }
        if status & STATUS_BUSY == 0 {
            if status & STATUS_ERROR != 0 {
                return Err(AtaError::DeviceError);
            }
            if status & STATUS_DEVICE_FAULT != 0 {
                return Err(AtaError::DeviceFault);
            }
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(AtaError::Timeout)
}

fn wait_for_data_request() -> Result<(), AtaError> {
    for _ in 0..MAX_POLL_ITERATIONS {
        let status = read_status();
        if status == 0 || status == 0xFF {
            return Err(AtaError::NoDevice);
        }
        if status & STATUS_ERROR != 0 {
            return Err(AtaError::DeviceError);
        }
        if status & STATUS_DEVICE_FAULT != 0 {
            return Err(AtaError::DeviceFault);
        }
        if status & STATUS_BUSY == 0 && status & STATUS_DRQ != 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(AtaError::Timeout)
}

#[cfg(test)]
mod tests {
    use super::{AtaError, AtaPioDisk};

    #[test]
    fn rejects_invalid_primary_drive_numbers() {
        assert_eq!(
            AtaPioDisk::identify_primary(2),
            Err(AtaError::UnsupportedDevice)
        );
    }
}
