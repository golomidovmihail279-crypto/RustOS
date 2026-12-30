#![no_std]

use core::arch::asm;
use core::hint::spin_loop;
use rustos_fat32_core::{BlockDevice, BlockIoError, SECTOR_SIZE};

const STATUS_ERROR: u8 = 0x01;
const STATUS_DEVICE_FAULT: u8 = 0x20;
const STATUS_DATA_REQUEST: u8 = 0x08;
const STATUS_BUSY: u8 = 0x80;
const COMMAND_IDENTIFY: u8 = 0xEC;
const COMMAND_READ_SECTORS: u8 = 0x20;
const CONTROL_DISABLE_INTERRUPTS: u8 = 0x02;
const MAX_POLL_ITERATIONS: usize = 1_000_000;
pub const LBA28_SECTOR_LIMIT: u64 = 1 << 28;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtaChannel { Primary, Secondary }

impl AtaChannel {
    const fn ports(self) -> (u16, u16) {
        match self {
            Self::Primary => (0x1F0, 0x3F6),
            Self::Secondary => (0x170, 0x376),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtaDrive { Master, Slave }

impl AtaDrive {
    const fn select_bit(self) -> u8 {
        match self { Self::Master => 0x00, Self::Slave => 0x10 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtaError {
    NoDevice,
    UnsupportedDevice,
    NotLbaCapable,
    InvalidCapacity,
    SectorOutOfRange,
    Timeout,
    DeviceFault,
    DeviceError(u8),
}

/// Legacy ATA PIO disk using 28-bit LBA commands.
///
/// # Safety
/// Construction performs privileged x86 port I/O. The identify operation must
/// only run in ring 0 with exclusive ownership of the selected ATA channel.
pub struct AtaPioDisk {
    io_base: u16,
    control_port: u16,
    drive_select: u8,
    sectors: u64,
}

impl AtaPioDisk {
    /// Identifies one ATA device on a legacy primary or secondary IDE channel.
    ///
    /// The device must be a PATA-compatible ATA disk, not ATAPI or AHCI-only.
    ///
    /// # Safety
    /// The caller must guarantee ring-0 execution and exclusive access to all
    /// ports on the selected channel while this device is in use.
    pub unsafe fn identify(channel: AtaChannel, drive: AtaDrive) -> Result<Self, AtaError> {
        let (io_base, control_port) = channel.ports();
        let mut disk = Self {
            io_base,
            control_port,
            drive_select: drive.select_bit(),
            sectors: 0,
        };

        // This early driver uses bounded polling, so device IRQs stay disabled.
        unsafe {
            outb(control_port, CONTROL_DISABLE_INTERRUPTS);
            outb(io_base + 6, 0xA0 | disk.drive_select);
        }
        disk.delay_400ns();

        let initial_status = unsafe { inb(io_base + 7) };
        if initial_status == 0 || initial_status == 0xFF {
            return Err(AtaError::NoDevice);
        }

        unsafe {
            outb(io_base + 2, 0);
            outb(io_base + 3, 0);
            outb(io_base + 4, 0);
            outb(io_base + 5, 0);
            outb(io_base + 7, COMMAND_IDENTIFY);
        }

        let command_status = unsafe { inb(io_base + 7) };
        if command_status == 0 || command_status == 0xFF {
            return Err(AtaError::NoDevice);
        }

        disk.wait_not_busy()?;
        let signature_mid = unsafe { inb(io_base + 4) };
        let signature_high = unsafe { inb(io_base + 5) };
        if signature_mid != 0 || signature_high != 0 {
            return Err(AtaError::UnsupportedDevice);
        }

        disk.wait_data_request()?;
        let mut identify_words = [0_u16; 256];
        for word in &mut identify_words {
            *word = unsafe { inw(io_base) };
        }

        if identify_words[49] & (1 << 9) == 0 {
            return Err(AtaError::NotLbaCapable);
        }

        let reported_sectors =
            u64::from(identify_words[60]) | (u64::from(identify_words[61]) << 16);
        let sectors = reported_sectors.min(LBA28_SECTOR_LIMIT);
        if sectors == 0 {
            return Err(AtaError::InvalidCapacity);
        }

        disk.sectors = sectors;
        Ok(disk)
    }

    pub const fn sector_count(&self) -> u64 { self.sectors }

    /// Reads one sector while preserving ATA-specific errors for diagnostics.
    pub fn read_sector_checked(
        &mut self,
        lba: u64,
        output: &mut [u8; SECTOR_SIZE],
    ) -> Result<(), AtaError> {
        if lba >= self.sectors || lba >= LBA28_SECTOR_LIMIT {
            return Err(AtaError::SectorOutOfRange);
        }

        let registers = lba28_registers(lba as u32, self.drive_select)?;
        self.wait_not_busy()?;

        unsafe {
            outb(self.control_port, CONTROL_DISABLE_INTERRUPTS);
            outb(self.io_base + 6, registers[3]);
        }
        self.delay_400ns();

        unsafe {
            outb(self.io_base + 2, 1);
            outb(self.io_base + 3, registers[0]);
            outb(self.io_base + 4, registers[1]);
            outb(self.io_base + 5, registers[2]);
            outb(self.io_base + 7, COMMAND_READ_SECTORS);
        }

        self.wait_data_request()?;
        for index in 0..(SECTOR_SIZE / 2) {
            let word = unsafe { inw(self.io_base) };
            output[index * 2] = word as u8;
            output[index * 2 + 1] = (word >> 8) as u8;
        }

        self.wait_not_busy()?;
        Ok(())
    }

    fn wait_not_busy(&self) -> Result<u8, AtaError> {
        for _ in 0..MAX_POLL_ITERATIONS {
            let status = unsafe { inb(self.io_base + 7) };
            if status == 0 || status == 0xFF {
                return Err(AtaError::NoDevice);
            }
            if status & STATUS_BUSY == 0 {
                self.check_status(status)?;
                return Ok(status);
            }
            spin_loop();
        }
        Err(AtaError::Timeout)
    }

    fn wait_data_request(&self) -> Result<(), AtaError> {
        for _ in 0..MAX_POLL_ITERATIONS {
            let status = unsafe { inb(self.io_base + 7) };
            if status == 0 || status == 0xFF {
                return Err(AtaError::NoDevice);
            }
            if status & STATUS_BUSY == 0 {
                self.check_status(status)?;
                if status & STATUS_DATA_REQUEST != 0 {
                    return Ok(());
                }
            }
            spin_loop();
        }
        Err(AtaError::Timeout)
    }

    fn check_status(&self, status: u8) -> Result<(), AtaError> {
        if status & STATUS_DEVICE_FAULT != 0 {
            return Err(AtaError::DeviceFault);
        }
        if status & STATUS_ERROR != 0 {
            return Err(AtaError::DeviceError(unsafe { inb(self.io_base + 1) }));
        }
        Ok(())
    }

    fn delay_400ns(&self) {
        for _ in 0..4 {
            let _ = unsafe { inb(self.control_port) };
        }
    }
}

impl BlockDevice for AtaPioDisk {
    fn sector_count(&self) -> u64 { self.sectors }

    fn read_sector(
        &mut self,
        lba: u64,
        output: &mut [u8; SECTOR_SIZE],
    ) -> Result<(), BlockIoError> {
        self.read_sector_checked(lba, output).map_err(|_| BlockIoError::Io)
    }
}

fn lba28_registers(lba: u32, drive_select: u8) -> Result<[u8; 4], AtaError> {
    if u64::from(lba) >= LBA28_SECTOR_LIMIT {
        return Err(AtaError::SectorOutOfRange);
    }
    let head = 0xE0 | drive_select | ((lba >> 24) as u8 & 0x0F);
    Ok([lba as u8, (lba >> 8) as u8, (lba >> 16) as u8, head])
}

#[inline(always)]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    unsafe {
        asm!("in al, dx", in("dx") port, lateout("al") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

#[inline(always)]
unsafe fn inw(port: u16) -> u16 {
    let value: u16;
    unsafe {
        asm!("in ax, dx", in("dx") port, lateout("ax") value,
            options(nomem, nostack, preserves_flags));
    }
    value
}

#[inline(always)]
unsafe fn outb(port: u16, value: u8) {
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value,
            options(nomem, nostack, preserves_flags));
    }
}

#[cfg(test)]
mod tests {
    use super::{lba28_registers, AtaChannel, AtaDrive, AtaError, LBA28_SECTOR_LIMIT};

    #[test]
    fn maps_primary_and_secondary_ports() {
        assert_eq!(AtaChannel::Primary.ports(), (0x1F0, 0x3F6));
        assert_eq!(AtaChannel::Secondary.ports(), (0x170, 0x376));
    }

    #[test]
    fn encodes_lba28_bytes_for_master() {
        assert_eq!(
            lba28_registers(0x0123_4567, AtaDrive::Master.select_bit()),
            Ok([0x67, 0x45, 0x23, 0xE1])
        );
    }

    #[test]
    fn sets_the_slave_select_bit() {
        assert_eq!(
            lba28_registers(0x0123_4567, AtaDrive::Slave.select_bit()),
            Ok([0x67, 0x45, 0x23, 0xF1])
        );
    }

    #[test]
    fn rejects_lba28_address_space_overflow() {
        assert_eq!(
            lba28_registers(LBA28_SECTOR_LIMIT as u32, 0),
            Err(AtaError::SectorOutOfRange)
        );
    }
}
