# RustOS roadmap

RustOS is an experimental operating system written primarily in Rust. The first hardware target is the ASUS X51RL, which uses a Legacy BIOS-era x86 platform. The exact CPU model, RAM capacity, and device revisions still need to be identified before hardware compatibility can be claimed.

## Milestone 0 — Bootable kernel

- [x] Cargo workspace and kernel crate
- [x] x86_64 freestanding target
- [x] Legacy BIOS image generation through the Rust bootloader
- [x] Kernel entry point
- [x] COM1 serial diagnostics
- [ ] Verify a release build in CI
- [ ] Boot and inspect output in QEMU

## Milestone 1 — Basic hardware

- [ ] Boot information and memory map inspection
- [ ] Physical memory manager
- [ ] Interrupt descriptor table and exception handlers
- [ ] Timer
- [ ] Keyboard input
- [ ] Framebuffer console

## Milestone 2 — Core operating-system services

- [ ] Heap allocator
- [ ] Paging and virtual memory management
- [ ] PCI device discovery
- [ ] Block-device interface
- [ ] Initial read-only filesystem
- [ ] Task scheduling and user/kernel separation

## Milestone 3 — Laptop support

- [ ] Identify the exact X51RL CPU and RAM configuration
- [ ] Identify graphics, audio, Wi-Fi, Ethernet, and touchpad controllers
- [ ] Add drivers only after the hardware IDs are known
- [ ] Power management and battery reporting where hardware permits

## Milestone 4 — User environment

- [ ] Window and input system
- [ ] File manager
- [ ] Terminal
- [ ] Application format and system API
- [ ] Settings application

## Milestone 5 — RustOS Browser

- [ ] Local HTML document viewer
- [ ] HTML parsing
- [ ] Basic CSS layout
- [ ] Network stack integration
- [ ] HTTPS and certificate validation
- [ ] JavaScript engine integration
- [ ] Tabs, history, downloads, and browser settings

## Compatibility policy

The first target is this laptop and QEMU, not every PC. No driver, Wi-Fi support, modern website compatibility, or Windows application compatibility is considered implemented until it has been tested. The initial prototype must be run in QEMU before it is written to a physical disk.
