# RustOS

RustOS is an experimental operating system whose kernel, drivers, desktop, browser, office suite, and Raster compatibility runtime are implemented in Rust. The first target is the ASUS X51RL and compatible x86_64 computers with Legacy BIOS.

**Language rule:** all first-party RustOS implementation code is Rust. No C or C++ components or standalone assembly source files are planned; any required CPU instructions will be expressed inside Rust source. The compiler, linker, emulator, laptop firmware, and device firmware are external platform requirements, not RustOS components.

**Current stage: early kernel prototype. Not suitable as a daily-use operating system.**

## Implemented

- Freestanding x86_64 kernel using no_std and no_main. Early boot requires NX and CR0.WP and enables SMEP/SMAP when supported by the CPU.
- Legacy BIOS disk image generated with the Rust bootloader project.
- Kernel entry point using bootloader_api.
- Allocation-free CPUID inventory at boot, reporting CPU brand, family/model, address width, and optional instruction/security features; the kernel requires only the x86_64 + SSE2 + NX baseline and does not require AVX/AVX2.
- COM1 serial diagnostics, usable-memory-map reporting, a tested Rust 4-KiB physical frame allocator, a coalescing free-list heap with an external-region registration API, an initial page-table mapper, and a boot-time 256-KiB virtual heap extension backed by 64 physical frames. QEMU verifies that simultaneous allocations use both heap regions and can be freed and reused. The kernel also includes a fixed-capacity Rust task scheduling policy core and a read-only FAT32 core behind a block-device interface.
- A framebuffer desktop shell with a wallpaper, top bar, dock, taskbar, Start menu, System Information window, and status windows for Files, Browser, and Writer. Keyboard shortcuts and a PS/2 pointer can open launchers; clicks select apps, the title bar moves the active window, and the close area returns home. These are native Rust drawing routines over the bootloader framebuffer, not a hosted GUI toolkit.
- A fixed-capacity diagnostic terminal available from the desktop; its command buffer provides HELP, INFO, CPU, MEMORY, DEVICES/PCI, GPU, CLEAR, and VERSION without heap allocation. Files, Browser, and Writer windows currently report subsystem status; they are not yet functional applications.
- Read-only PCI device enumeration with class/subclass/programming-interface fields, firmware-assigned I/O and memory BAR addresses (including 64-bit BARs), and interrupt line/pin metadata. The GPU command filters display-class controllers and prints vendor/device IDs. The scanner never writes configuration registers or probes BAR sizes.
- Basic IDT exception handlers with serial diagnostics for CPU exceptions and page faults (CR2 address, error bits, and interrupt frame), a dedicated 16-KiB writable/NX TSS/IST stack for double faults with two unmapped guard pages, and separate guarded kernel stacks with canaries. The GDT contains ring-3 code/data descriptors and TSS.RSP0 uses a guarded kernel stack. The opt-in QEMU smoke path now verifies a real cooperative x86_64 context switch between two kernel stacks, including three yields and canary/guard checks. It is not yet a pre-emptive scheduler, and it does not switch process address spaces or run Raster threads. Legacy 8259 PIC remapping and a 100 Hz PIT timer are also implemented.
- PS/2 keyboard and standard three-byte PS/2 pointing-device IRQ input using bounded lock-free byte queues. The desktop pointer uses a small saved-under buffer so pointer movement does not require redrawing the entire screen; the kernel idles with `sti; hlt`.
- QEMU launcher and Rust-based smoke test that validates boot, injects a real PS/2 keyboard event through the QEMU monitor and verifies it reaches the kernel decoder, checks the reusable heap and physical frame map, verifies a real 4-KiB virtual-to-physical mapping, and tests the PIT interrupt. The same test attaches a second IDE disk with an MBR partition table, places FAT32 at LBA 2048, and requires the kernel to discover the partition, read an exact test file, and list its directory through the ATA PIO driver.
- The QEMU smoke test runs with the older Intel Conroe CPU profile, requiring only x86_64, SSE2, and NX while verifying that AVX/AVX2 and SMEP/SMAP are not required. This is a compatibility check for the Core 2 era, not a substitute for testing the physical ASUS X51RL.
- Initial no_std Rust HTML tokenizer with unit tests.
- A fixed-capacity no_std virtual address-space manager connected to the kernel page-table layer. QEMU checks real supervisor mappings with writable/NX permissions, unmapped guard pages, volatile read/write verification, and physical-frame ownership. A separate PML4 bootstrap address space also verifies supervisor-only kernel mappings, a private USER+WRITABLE+NX page, page-by-page effective permissions, and SMAP-aware validated memory-copy helpers. Kernel and ring-3 GDT descriptors are installed, and TSS.RSP0 points to the guarded kernel task stack. The opt-in QEMU smoke test first exercises a real cooperative x86_64 stack switch between two kernel contexts, saving/restoring callee-saved registers across three yields and checking stack canaries and guard pages. It then maps one RX user-code page, one RW/NX stack, and an unmapped guard page, enters ring 3 with IRETQ, executes INT 0x80, returns to user mode, and triggers INT3. This verifies cooperative stack switching and privilege transitions, but not pre-emptive scheduling, process switching, a syscall-number/argument ABI, or Windows NT service dispatch. Per-thread RSP0 switching, process lifecycle integration, and real syscalls remain unimplemented; the probe is opt-in via the ring3-smoke Cargo feature.
- A standalone no_std capability policy core with opaque generation handles bound to principals, per-resource permissions, subset-only cross-principal delegation, stale-handle rejection, per-process revocation, and resource-wide revocation. The task scheduling policy maps non-reused TaskIds to security principals and revokes task-owned capabilities on its explicit termination path. Kernel syscall and service integration is still pending.
- Initial no_std Rust document model, UTF-8 text editing, and approximate Writer page pagination.
- A no_std framebuffer core with clipped, row-oriented pixel fills and unit tests for RGB, BGR, indexed, custom channel layouts, clipping, and malformed buffers.
- Raster's no_std NT policy core: fixed-capacity 64-bit generation-checked object handles, process lifecycle transitions, W^X-checked user address-space metadata, and a bounded thread registry. Thread creation validates executable start addresses, writable stacks, and TEB mappings; per-process termination and stack/TEB separation are unit-tested. These remain policy foundations, not a complete Windows NT implementation. RustOS separately has an opt-in one-instruction Ring-3 smoke test; the thread registry is not yet attached to real CPU contexts.
- Raster's bounded x86_64 PE export catalog resolves exports by exact name or ordinal, normalizes DLL module names, validates non-overlapping image ranges, and follows forwarded exports. The loader can stage and bind all x64 imports into the mapped image's IAT transactionally; a missing DLL or symbol leaves the image unchanged. This still does not execute code or supply Windows APIs.
- Raster's `raster-nt` crate defines a versioned private syscall ABI, typed syscall IDs, fixed 88-byte/16-byte C-layout user-frame/return records, NTSTATUS/value results plus an explicit non-returning thread-exit disposition, CPL3 frame validation (selector RPL, user-range RIP/RSP, reserved fields, and IOPL rejection), and an allocation-free dispatcher for ABI version, close-object, yield, exit-thread, and current-process-ID requests. Kernel service hooks default to `STATUS_NOT_IMPLEMENTED`; the dispatcher is not yet connected to the Ring-3 IDT gate or real kernel objects.
- GitHub Actions build, unit-test, and QEMU boot-test workflow.

## Security status

The kernel now enables NX and supervisor write-protect at early boot, and turns on SMEP/SMAP when the CPU supports them. These are foundational CPU protections, not complete system hardening. RustOS still lacks private user processes, a secure boot chain, signed updates, disk encryption, privilege-separated drivers, and a complete security audit. See [SECURITY.md](SECURITY.md) for the threat model and security roadmap.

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

    cargo run --release --package rustos --bin qemu-smoke --features ring3-smoke

Run unit tests for the RustOS application and Raster compatibility foundations:

    cargo test --package rustos-browser-core --package rustos-office-core --package rustos-sheets-core --package rustos-input-core --package rustos-memory-core --package rustos-vm-core --package rustos-security-core --package rustos-heap-core --package rustos-task-core --package rustos-fat32-core --package raster-pe --package raster-loader --package raster-nt

GitHub Actions runs the build, tests, and QEMU check on pushes and pull requests. A successful run uploads the BIOS image as a short-lived workflow artifact.

## Raster compatibility runtime

Raster is RustOS's Rust-native Windows compatibility layer, inspired by the role Proton Experimental plays for Windows games on Linux. It is not a Proton/Wine port and does not depend on Linux: Raster and its supported Windows API implementations are written in Rust for RustOS. Current foundations include safe PE32/PE32+ inspection, bounded PE32+ image mapping, a bounded x86_64 module export catalog with name/ordinal lookup and forwarded-export resolution, transactional x64 IAT binding, and a no_std NT policy core for handles, process/thread lifecycle metadata, W^X-checked user address-space policy, and a validated Windows x64 initial thread register image (RIP/RSP, RCX argument, ring-3 selectors, and restricted RFLAGS). This context remains metadata and is not connected to the kernel context switcher. IAT binding only connects imports to already registered module exports; Rust-native Windows APIs and process execution are not implemented. Raster is not yet able to launch Windows programs: kernel process isolation, ring-3 execution, implemented Win32/NT APIs, files, graphics, audio, and networking remain incomplete. See [docs/RASTER.md](docs/RASTER.md).

## Current limitations

The current kernel has an initial keyboard- and PS/2-pointer-driven framebuffer desktop shell, but not a full multi-window manager, USB HID support, or user-mode applications. Standard PS/2 relative packets are supported; vendor-specific absolute touchpad protocols are not. FAT32 supports 8.3 file/directory reads, create-only file creation and copy-on-write replacement of existing files in existing directories. Replacement preflights both old and new cluster chains, writes the new data and FAT chain first, switches the directory entry, then reclaims old clusters. The shell exposes DISKS, CREATE DISK FILE.TXT [TEXT] and WRITE DISK FILE.TXT TEXT; writes require an explicitly selected IDE disk that advertises FLUSH CACHE support. WRITE replaces an existing file copy-on-write and refuses files whose old or new chain exceeds its eight-cluster scratch bound. QEMU verifies create/readback and replacement/readback/old-chain cleanup on a temporary sentinel-gated disk. Deletion, rename, append, directory growth, LFN, journaling and crash recovery are not implemented. There is still no graphical file manager or file editor. The low-level ATA driver enables single-sector writes only when IDENTIFY confirms FLUSH CACHE support. The diagnostic shell exposes bounded LS and CAT commands (24 directory entries and 1024 file bytes maximum), but there is no writable filesystem or full file manager. AHCI, NVMe, secondary IDE channels, GPT, network stack, Wi-Fi, sound, ACPI APIC activation, laptop power management, and user-mode process runtime are not implemented. Firmware ACPI RSDP, RSDT/XSDT, FADT and MADT tables are discovered and checksum-validated read-only at boot; the discovered topology is diagnostic only. The shell is still fixed-capacity and is not a general-purpose terminal. The physical frame allocator supports a bounded recycle list. The kernel uses the bootloader's physical-memory mapping and an OffsetPageTable to verify a kernel-owned mapping, then maps a separate 256-KiB heap extension and registers it with the global allocator at boot. QEMU verifies allocations across both heap regions and their subsequent release and reuse. Virtual memory is still limited to kernel-owned regions in the single active boot page table. A first isolated PML4 root is created and tested in QEMU with supervisor-only shared kernel mappings and a private USER+WRITABLE+NX probe page. The no_std user-access core validates process bounds and every page touched by a user buffer; the kernel walker checks effective permissions across all paging levels, including huge pages. Interrupt-serialized, SMAP-aware copy_from_user/copy_to_user helpers are tested in QEMU, including rejection of an unmapped cross-page buffer. These helpers are currently single-CPU bootstrap primitives, not a complete process runtime: ring-3 entry, per-process scheduling and lifetime, page-fault handling, SMP-safe page-table synchronization, and syscall boundaries remain unimplemented. The heap currently has one static 256-KiB region and one boot-time mapped 256-KiB extension; automatic growth beyond this extension and safe removal of regions containing live allocations are not implemented. Interrupt support is currently limited to the legacy PIC/PIT and PS/2 keyboard/pointing-device input; APIC and USB input are not implemented. A fixed-capacity round-robin policy is connected to real x86_64 context switching. QEMU verifies two guarded kernel tasks with cooperative yields, exit/reap, and a separate PIT-driven pre-emption run: two CPU-bound tasks make progress without calling yield, the timer switches between their saved interrupt frames, and control returns to the boot context after both exit. The test verifies repeated switches, both progress counters, and checks both task stacks' canaries and unmapped guard pages on every PIT scheduling point. This is a bounded, single-CPU kernel-task proof, not a general-purpose user scheduler. SMP, FPU/XSAVE task-state ownership, ring-3 pre-emption, per-task RSP0 switching, per-switch canary enforcement, and general-purpose user stacks are not implemented. The browser core currently tokenizes a small HTML subset, builds a lightweight DOM, and applies a small subset of CSS; it is not a usable browser. The office core currently provides an editable document model; it is not a full word processor, spreadsheet, or presentation editor.

Do not install this prototype on the laptop's internal drive or use it as your main operating system. First test it in QEMU and then boot from a USB drive without touching the existing Linux Mint installation. Internal-disk installation is a separate later milestone.

See docs/ARCHITECTURE.md, docs/APPLICATIONS.md, docs/ROADMAP.md, and docs/RASTER.md.
