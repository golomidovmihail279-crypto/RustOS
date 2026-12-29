#![no_std]
#![no_main]

use bootloader_api::{entry_point, BootInfo};
use core::fmt::Write;
use core::panic::PanicInfo;
use uart_16550::backend::PioBackend;
use uart_16550::{Config, Uart16550Tty};

entry_point!(kernel_main);

fn serial() -> Uart16550Tty<PioBackend> {
    // COM1 is the conventional first PC serial port.
    unsafe { Uart16550Tty::new_port(0x3F8, Config::default()) }
        .expect("failed to initialize COM1")
}

fn kernel_main(_boot_info: &'static mut BootInfo) -> ! {
    let mut uart = serial();

    let _ = writeln!(uart);
    let _ = writeln!(uart, "================================");
    let _ = writeln!(uart, "             RustOS");
    let _ = writeln!(uart, "================================");
    let _ = writeln!(uart, "Kernel entered successfully.");
    let _ = writeln!(uart, "Architecture: x86_64");
    let _ = writeln!(uart, "Boot path: Legacy BIOS");
    let _ = writeln!(uart, "Output: COM1 serial console");
    let _ = writeln!(uart, "Milestone: initial kernel bootstrap");
    let _ = writeln!(uart, "The kernel is now idle.");

    loop {
        x86_64::instructions::hlt();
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
