use core::fmt::Write;
use x86_64::instructions::port::Port;

/// Enumerates PCI functions using the legacy PCI configuration mechanism.
///
/// This is intentionally read-only: RustOS does not modify device configuration.
pub fn report_devices(output: &mut impl Write) -> usize {
    let mut found = 0usize;

    for bus in 0_u16..=255 {
        for device in 0_u8..32 {
            let function_zero = unsafe { read_config(bus as u8, device, 0, 0x00) };
            let vendor_zero = (function_zero & 0xFFFF) as u16;

            if vendor_zero == 0xFFFF {
                continue;
            }

            let header = unsafe { read_config(bus as u8, device, 0, 0x0C) };
            let header_type = ((header >> 16) & 0xFF) as u8;
            let function_count = if header_type & 0x80 != 0 { 8 } else { 1 };

            for function in 0..function_count {
                let identity = if function == 0 {
                    function_zero
                } else {
                    unsafe { read_config(bus as u8, device, function, 0x00) }
                };

                let vendor = (identity & 0xFFFF) as u16;
                if vendor == 0xFFFF {
                    continue;
                }

                let device_id = (identity >> 16) as u16;
                let class_data = unsafe {
                    read_config(bus as u8, device, function, 0x08)
                };
                let class_code = (class_data >> 24) as u8;
                let subclass = (class_data >> 16) as u8;

                let _ = writeln!(
                    output,
                    "PCI {:02X}:{:02X}.{} {:04X}:{:04X} class {:02X}:{:02X} ({})",
                    bus,
                    device,
                    function,
                    vendor,
                    device_id,
                    class_code,
                    subclass,
                    class_name(class_code)
                );

                found += 1;
            }
        }
    }

    found
}

fn class_name(class_code: u8) -> &'static str {
    match class_code {
        0x01 => "storage",
        0x02 => "network",
        0x03 => "display",
        0x04 => "multimedia",
        0x06 => "bridge",
        0x0C => "serial bus",
        0x0D => "wireless controller",
        0x0E => "intelligent I/O",
        _ => "other",
    }
}

unsafe fn read_config(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    let address = 0x8000_0000
        | (u32::from(bus) << 16)
        | (u32::from(device) << 11)
        | (u32::from(function) << 8)
        | (u32::from(offset) & 0xFC);

    unsafe {
        let mut address_port: Port<u32> = Port::new(0xCF8);
        let mut data_port: Port<u32> = Port::new(0xCFC);

        address_port.write(address);
        data_port.read()
    }
}
