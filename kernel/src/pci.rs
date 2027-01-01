use core::fmt::Write;
use x86_64::instructions::port::Port;

/// Enumerates PCI functions using the legacy PCI configuration mechanism.
///
/// The scanner is deliberately read-only. BARs and interrupt routing are
/// reported as assigned by firmware; RustOS never probes BAR sizes or writes
/// configuration registers during this diagnostic pass.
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
                let class_data = unsafe { read_config(bus as u8, device, function, 0x08) };
                let programming_interface = (class_data >> 8) as u8;
                let subclass = (class_data >> 16) as u8;
                let class_code = (class_data >> 24) as u8;
                let function_header = if function == 0 {
                    header_type & 0x7F
                } else {
                    let value = unsafe { read_config(bus as u8, device, function, 0x0C) };
                    ((value >> 16) & 0x7F) as u8
                };

                let interrupt = unsafe { read_config(bus as u8, device, function, 0x3C) };
                let interrupt_line = (interrupt & 0xFF) as u8;
                let interrupt_pin = ((interrupt >> 8) & 0xFF) as u8;

                let _ = writeln!(
                    output,
                    "PCI {:02X}:{:02X}.{} {:04X}:{:04X} class {:02X}:{:02X} prog-if {:02X} ({})",
                    bus,
                    device,
                    function,
                    vendor,
                    device_id,
                    class_code,
                    subclass,
                    programming_interface,
                    class_name(class_code)
                );

                if interrupt_pin != 0 && interrupt_line != 0xFF {
                    let _ = writeln!(
                        output,
                        "  IRQ line={} pin={}",
                        interrupt_line,
                        interrupt_pin
                    );
                }

                report_bars(
                    output,
                    bus as u8,
                    device,
                    function,
                    function_header,
                );

                found += 1;
            }
        }
    }

    found
}


/// Reports PCI display-class functions without touching device configuration.
///
/// PCI identity is only an inventory hint: it does not prove that a usable
/// graphics driver or a particular OpenGL/Vulkan version is available.
pub fn report_graphics_devices(output: &mut impl Write) -> usize {
    let mut found = 0usize;

    for bus in 0_u16..=255 {
        for device in 0_u8..32 {
            let function_zero = unsafe { read_config(bus as u8, device, 0, 0x00) };
            if (function_zero & 0xFFFF) as u16 == 0xFFFF {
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
                let class_data = unsafe { read_config(bus as u8, device, function, 0x08) };
                let class_code = (class_data >> 24) as u8;
                if class_code != 0x03 {
                    continue;
                }

                let subclass = (class_data >> 16) as u8;
                let programming_interface = (class_data >> 8) as u8;
                let _ = writeln!(
                    output,
                    "GPU {:02X}:{:02X}.{} {:04X}:{:04X} {} class {:02X}:{:02X} prog-if {:02X} ({})",
                    bus,
                    device,
                    function,
                    vendor,
                    device_id,
                    vendor_name(vendor),
                    class_code,
                    subclass,
                    programming_interface,
                    display_class_name(subclass)
                );
                found += 1;
            }
        }
    }

    if found == 0 {
        let _ = writeln!(output, "NO PCI DISPLAY CONTROLLER FOUND");
    }

    found
}

fn vendor_name(vendor: u16) -> &'static str {
    match vendor {
        0x1002 => "AMD/ATI",
        0x8086 => "INTEL",
        0x10DE => "NVIDIA",
        0x1234 => "QEMU",
        0x15AD => "VMWARE",
        _ => "UNKNOWN VENDOR",
    }
}

fn display_class_name(subclass: u8) -> &'static str {
    match subclass {
        0x00 => "VGA COMPATIBLE",
        0x01 => "XGA",
        0x02 => "3D CONTROLLER",
        0x80 => "OTHER DISPLAY",
        _ => "UNKNOWN DISPLAY CLASS",
    }
}

fn report_bars(
    output: &mut impl Write,
    bus: u8,
    device: u8,
    function: u8,
    header_type: u8,
) {
    let bar_count = match header_type {
        0x00 => 6, // Standard endpoint.
        0x01 => 2, // PCI-to-PCI bridge.
        0x02 => 1, // CardBus bridge.
        _ => 0,
    };

    let mut index = 0_u8;
    while index < bar_count {
        let offset = 0x10 + index * 4;
        let low = unsafe { read_config(bus, device, function, offset) };

        if low == 0 || low == u32::MAX {
            index += 1;
            continue;
        }

        if low & 1 != 0 {
            let base = low & !0x3;
            let _ = writeln!(output, "  BAR{} IO base={:#010X}", index, base);
            index += 1;
            continue;
        }

        let memory_type = (low >> 1) & 0x3;
        let prefetchable = (low & 0x8) != 0;
        match memory_type {
            0x00 | 0x01 => {
                let base = low & !0xF;
                let _ = writeln!(
                    output,
                    "  BAR{} MEM32 base={:#010X} prefetch={}",
                    index,
                    base,
                    prefetchable
                );
                index += 1;
            }
            0x02 if index + 1 < bar_count => {
                let high = unsafe { read_config(bus, device, function, offset + 4) };
                let base = (u64::from(high) << 32) | u64::from(low & !0xF);
                let _ = writeln!(
                    output,
                    "  BAR{} MEM64 base={:#018X} prefetch={}",
                    index,
                    base,
                    prefetchable
                );
                index += 2;
            }
            _ => {
                let _ = writeln!(output, "  BAR{} reserved/invalid encoding", index);
                index += 1;
            }
        }
    }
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
