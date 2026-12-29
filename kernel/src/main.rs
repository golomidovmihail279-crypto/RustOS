#![no_std]
#![no_main]
#![feature(alloc_error_handler)]

extern crate alloc;

mod framebuffer;
mod keyboard;
mod memory;
mod pci;

use bootloader_api::info::MemoryRegionKind;
use bootloader_api::{entry_point, BootInfo};
use core::fmt::Write;
use core::alloc::Layout;
use core::panic::PanicInfo;
use uart_16550::backend::PioBackend;
use uart_16550::{Config, Uart16550Tty};

entry_point!(kernel_main);

fn serial() -> Uart16550Tty<PioBackend> {
    // COM1 is the conventional first PC serial port.
    unsafe { Uart16550Tty::new_port(0x3F8, Config::default()) }
        .expect("failed to initialize COM1")
}

fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    let usable_memory_bytes = boot_info
        .memory_regions
        .iter()
        .filter(|region| region.kind == MemoryRegionKind::Usable)
        .fold(0_u64, |total, region| {
            total.saturating_add(region.end.saturating_sub(region.start))
        });

    // Exercise the bootstrap heap with a small allocation.
    let heap_probe = alloc::vec![0x52_u8, 0x75, 0x73, 0x74];
    let heap_probe_ok = heap_probe.as_slice() == b"Rust";
    let heap_used = memory::ALLOCATOR.used();

    let framebuffer_info = boot_info.framebuffer.as_ref().map(|buffer| buffer.info());
    let framebuffer_ready = match boot_info.framebuffer.as_mut() {
        Some(buffer) => framebuffer::draw_boot_splash(buffer),
        None => false,
    };

    let mut uart = serial();

    let _ = writeln!(uart);
    let _ = writeln!(uart, "================================");
    let _ = writeln!(uart, "             RustOS");
    let _ = writeln!(uart, "================================");
    let _ = writeln!(uart, "Kernel entered successfully.");
    let _ = writeln!(uart, "Architecture: x86_64");
    let _ = writeln!(uart, "Boot path: Legacy BIOS");
    let _ = writeln!(
        uart,
        "Usable memory reported by bootloader: {} MiB",
        usable_memory_bytes / (1024 * 1024)
    );
    let _ = writeln!(
        uart,
        "Bootstrap heap: {} / 262144 bytes (probe: {})",
        heap_used,
        heap_probe_ok
    );

    match framebuffer_info {
        Some(info) => {
            let _ = writeln!(
                uart,
                "Framebuffer: {}x{} ({} bytes per pixel)",
                info.width, info.height, info.bytes_per_pixel
            );
            let _ = writeln!(uart, "Framebuffer splash: {}", framebuffer_ready);
        }
        None => {
            let _ = writeln!(uart, "Framebuffer: unavailable");
        }
    }

    let pci_count = pci::report_devices(&mut uart);
    let _ = writeln!(uart, "PCI functions found: {}", pci_count);
    let _ = writeln!(uart, "Keyboard: PS/2 polling enabled");
    let _ = writeln!(uart, "RUSTOS_READY");

    let mut keyboard = keyboard::Ps2Keyboard::new();
    loop {
        if let Some(event) = keyboard.poll() {
            let _ = keyboard::write_key_event(&mut uart, event);
        } else {
            core::hint::spin_loop();
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    let mut uart = serial();
    let _ = writeln!(uart, "RUSTOS KERNEL PANIC: {info}");

    loop {
        x86_64::instructions::hlt();
    }
}


#[alloc_error_handler]
fn allocation_error(layout: Layout) -> ! {
    panic!("RustOS heap exhausted while allocating {} bytes", layout.size());
}
