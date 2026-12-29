# RustOS

RustOS is an experimental operating system written primarily in Rust. The first target is the ASUS X51RL and compatible x86_64 computers with Legacy BIOS.

**Current stage: early kernel prototype. Not suitable as a daily-use operating system.**

## Implemented in the prototype

- Freestanding x86_64 kernel using no_std and no_main.
- Legacy BIOS disk image generated with the Rust bootloader project.
- Kernel entry point using bootloader_api.
- COM1 serial diagnostics.
- Usable-memory-map reporting.
- Simple startup splash drawn through the bootloader framebuffer.
- Read-only PCI device enumeration.
- QEMU launcher and Rust-based QEMU boot smoke test.
- GitHub Actions build and boot-test workflow.

## Build and run

Requirements:

- Rust nightly toolchain (pinned in rust-toolchain.toml).
- QEMU with qemu-system-x86_64.

Build the BIOS image:

    cargo build --release --package rustos

The raw bootable disk image is exported to:

    target/rustos-bios.img

Run with the QEMU graphical window:

    cargo run --release --package rustos

Run without the QEMU display:

    cargo run --release --package rustos -- --headless

Run the automated boot check (QEMU must be installed):

    cargo run --release --package rustos --bin qemu-smoke

The smoke test waits for the kernel's RUSTOS_READY serial marker and then shuts QEMU down. GitHub Actions runs this check on pushes and pull requests and uploads the BIOS image as a short-lived workflow artifact.

## Current limitations

This prototype does not yet have a desktop, storage drivers, a filesystem, networking, Wi-Fi, sound, laptop power management, user-mode processes, or a browser/office suite. The browser and office are planned as first-party Rust applications; they are not implemented yet.

Do not install this prototype on the laptop's internal drive or use it as your main operating system. First test it in QEMU and then boot from a USB drive without touching the existing Linux Mint installation. Internal-disk installation is a separate later milestone.

See docs/ARCHITECTURE.md, docs/APPLICATIONS.md, and docs/ROADMAP.md.
