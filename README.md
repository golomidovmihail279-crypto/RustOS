# RustOS

RustOS is an experimental operating system written primarily in Rust. The first target is the ASUS X51RL and compatible x86_64 computers with Legacy BIOS.

**Current stage: early kernel prototype. This is not a daily-use operating system.**

## Current implementation

- Freestanding x86_64 kernel using no_std and no_main.
- Legacy BIOS boot image generated with the Rust bootloader project.
- Kernel entry point using bootloader_api.
- Basic diagnostics over the COM1 serial port.
- QEMU development runner.

## Build and run

Requirements:

- Rust nightly toolchain (the repository pins it in rust-toolchain.toml).
- QEMU with qemu-system-x86_64.
- Cargo artifact dependencies support (enabled in .cargo/config.toml).

Run:

    cargo run

This builds the kernel, creates a Legacy BIOS disk image, and launches it in QEMU. Kernel messages are sent to the serial console in the terminal.

To build without launching QEMU:

    cargo build --release

## Important limitations

The current kernel has no graphical desktop, storage drivers, network stack, Wi-Fi, sound, laptop power management, or application runtime. The browser directory documents the planned Rust browser; no browser engine is implemented yet.

Do not install this prototype on the laptop's internal drive or use it as your main operating system. First verify each milestone in QEMU, then test on spare hardware or removable media when hardware support is ready.

See docs/ROADMAP.md for planned milestones.
