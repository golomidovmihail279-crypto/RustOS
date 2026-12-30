use rustos_ata_pio::{AtaChannel, AtaDrive, AtaError, AtaPioDisk};
use rustos_fat32_core::{Fat32, FsError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageTestError {
    Ata(AtaError),
    FileSystem(FsError),
    UnexpectedContents,
}

/// Verifies the primary IDE slave by reading a known file from its FAT32 volume.
///
/// This is a startup diagnostic, not yet a general volume manager. A missing
/// disk is reported to serial but never prevents RustOS from booting.
pub fn verify_ata_fat32() -> Result<(), StorageTestError> {
    // SAFETY: this is called only by the ring-0 kernel during single-threaded
    // startup, before any other ATA channel user exists.
    let mut disk = unsafe {
        AtaPioDisk::identify(AtaChannel::Primary, AtaDrive::Slave)
    }
    .map_err(StorageTestError::Ata)?;

    let sector_count = disk.sector_count();
    let mut filesystem = Fat32::mount(&mut disk, 0, sector_count)
        .map_err(StorageTestError::FileSystem)?;

    let mut contents = [0_u8; 32];
    let length = filesystem.read_file("RUSTOS.TXT", &mut contents)
        .map_err(StorageTestError::FileSystem)?;

    if &contents[..length] != b"RustOS ATA" {
        return Err(StorageTestError::UnexpectedContents);
    }

    Ok(())
}
