#![no_std]
#![no_main]
#![feature(alloc_error_handler)]
#![feature(abi_x86_interrupt)]

extern crate alloc;

mod framebuffer;
mod interrupts;
mod keyboard;
mod memory;
mod pci;
mod paging;
mod storage;

use bootloader_api::info::MemoryRegionKind;
use bootloader_api::config::Mapping;
use bootloader_api::{entry_point, BootInfo, BootloaderConfig};
use core::alloc::Layout;
use core::fmt::Write;
use core::panic::PanicInfo;
use rustos_memory_core::{FrameAllocator, MemoryRegion as RustOsMemoryRegion};
use uart_16550::backend::PioBackend;
use uart_16550::{Config, Uart16550Tty};

static BOOTLOADER_CONFIG: BootloaderConfig = {
    let mut config = BootloaderConfig::new_default();
    config.mappings.physical_memory = Some(Mapping::Dynamic);
    config
};

entry_point!(kernel_main, config = &BOOTLOADER_CONFIG);

/// Serial output is optional on physical laptops. A missing COM1 port must
/// never prevent the operating system from reaching its boot loop.
fn serial() -> Option<Uart16550Tty<PioBackend>> {
    unsafe { Uart16550Tty::new_port(0x3F8, Config::default()) }.ok()
}

fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    let usable_memory_bytes = boot_info
        .memory_regions
        .iter()
        .filter(|region| region.kind == MemoryRegionKind::Usable)
        .fold(0_u64, |total, region| {
            total.saturating_add(region.end.saturating_sub(region.start))
        });

    let physical_regions = boot_info
        .memory_regions
        .iter()
        .map(|region| {
            if region.kind == MemoryRegionKind::Usable {
                RustOsMemoryRegion::usable(region.start, region.end)
            } else {
                RustOsMemoryRegion::reserved(region.start, region.end)
            }
        })
        .collect::<alloc::vec::Vec<_>>();

    // This validates the bootloader map and counts complete allocatable frames.
    // Page-table integration and frame reclamation are separate milestones.
    let mut physical_allocator = FrameAllocator::new(&physical_regions).ok();
    let physical_frame_count = physical_allocator
        .as_ref()
        .map(|allocator| allocator.available_frame_count());

    let paging_ready = match (
        boot_info.physical_memory_offset.into_option(),
        physical_allocator.as_mut(),
    ) {
        (Some(offset), Some(allocator)) => paging::initialize(offset, allocator).is_ok(),
        _ => false,
    };

    // Probe the primary IDE slave through ATA PIO, then read a known FAT32 file.
    // Missing physical disks are non-fatal; the QEMU smoke test supplies one.
    let storage_result = storage::verify_ata_fat32();

    // Exercise allocation, release, and reuse in the kernel free-list heap.
    let heap_before_probe = memory::ALLOCATOR.used();
    let heap_probe = alloc::vec![0x52_u8, 0x75, 0x73, 0x74];
    let heap_probe_ok = heap_probe.as_slice() == b"Rust";
    let heap_probe_address = heap_probe.as_ptr() as usize;
    drop(heap_probe);

    let heap_reuse_probe = alloc::vec![0x52_u8, 0x75, 0x73, 0x74];
    let heap_reuse_content_ok = heap_reuse_probe.as_slice() == b"Rust"
        && heap_reuse_probe.as_ptr() as usize == heap_probe_address;
    drop(heap_reuse_probe);

    let heap_reuse_ok = heap_reuse_content_ok
        && memory::ALLOCATOR.used() == heap_before_probe;
    let heap_used = memory::ALLOCATOR.used();

    let framebuffer_info = boot_info.framebuffer.as_ref().map(|buffer| buffer.info());
    let framebuffer_ready = match boot_info.framebuffer.as_mut() {
        Some(buffer) => framebuffer::draw_boot_splash(buffer),
        None => false,
    };

    let keyboard_ready = keyboard::enable_controller();
    interrupts::init(keyboard_ready);

    let mut uart = serial();

    if let Some(output) = uart.as_mut() {
        let _ = writeln!(output);
        let _ = writeln!(output, "================================");
        let _ = writeln!(output, "             RustOS");
        let _ = writeln!(output, "================================");
        let _ = writeln!(output, "Kernel entered successfully.");
        let _ = writeln!(output, "Architecture: x86_64");
        let _ = writeln!(output, "Boot path: Legacy BIOS");
        let _ = writeln!(
            output,
            "Usable memory reported by bootloader: {} MiB",
            usable_memory_bytes / (1024 * 1024)
        );
        match physical_frame_count {
            Some(count) => {
                let _ = writeln!(output, "Physical frame map: {count} available 4KiB frames");
                let _ = writeln!(output, "RUSTOS_FRAME_MAP_READY frames={count}");
            }
            None => {
                let _ = writeln!(output, "Physical frame map: invalid memory map");
            }
        }
        let _ = writeln!(output, "Paging self-test: {}", if paging_ready { "passed" } else { "failed" });
        if paging_ready {
            let _ = writeln!(output, "RUSTOS_PAGING_READY");
        }
        let _ = writeln!(
            output,
            "Free-list heap: {} / 262144 bytes (probe: {}, reuse: {})",
            heap_used,
            heap_probe_ok,
            heap_reuse_ok
        );
        if heap_probe_ok && heap_reuse_ok {
            let _ = writeln!(output, "RUSTOS_HEAP_READY");
        }

        match storage_result {
            Ok(()) => {
                let _ = writeln!(output, "Storage: ATA PIO + FAT32 read test passed");
                let _ = writeln!(output, "RUSTOS_STORAGE_READY");
            }
            Err(error) => {
                let _ = writeln!(output, "Storage: ATA PIO + FAT32 unavailable: {error:?}");
            }
        }

        match framebuffer_info {
            Some(info) => {
                let _ = writeln!(
                    output,
                    "Framebuffer: {}x{} ({} bytes per pixel)",
                    info.width, info.height, info.bytes_per_pixel
                );
                let _ = writeln!(output, "Framebuffer splash: {}", framebuffer_ready);
            }
            None => {
                let _ = writeln!(output, "Framebuffer: unavailable");
            }
        }

        let pci_count = pci::report_devices(output);
        let _ = writeln!(output, "PCI functions found: {}", pci_count);
        let _ = writeln!(
            output,
            "Keyboard: {}",
            if keyboard_ready { "PS/2 IRQ enabled" } else { "controller unavailable" }
        );
        let _ = writeln!(output, "Timer: PIT {} Hz", interrupts::TIMER_FREQUENCY_HZ);
        let _ = writeln!(output, "RUSTOS_READY");
    }

    let mut keyboard = keyboard::Ps2Keyboard::new();
    let mut timer_reported = false;

    loop {
        while let Some(event) = keyboard.poll() {
            if let Some(output) = uart.as_mut() {
                let _ = keyboard::write_key_event(output, event);
            }
        }

        let tick_count = interrupts::ticks();
        if !timer_reported && tick_count >= 10 {
            if let Some(output) = uart.as_mut() {
                let _ = writeln!(output, "RUSTOS_TIMER_READY ticks={tick_count}");
            }
            timer_reported = true;
        }

        interrupts::halt_until_interrupt();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    if let Some(mut output) = serial() {
        let _ = writeln!(output, "RUSTOS KERNEL PANIC: {info}");
    }

    loop {
        x86_64::instructions::hlt();
    }
}

#[alloc_error_handler]
fn allocation_error(layout: Layout) -> ! {
    panic!("RustOS heap exhausted while allocating {} bytes", layout.size());
}
