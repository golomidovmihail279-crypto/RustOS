# RustOS architecture

## Target machine

The first target is the ASUS X51RL, a Legacy BIOS-era x86 laptop. The CPU family is reported as Intel Core 2 Duo, but the exact SKU and installed RAM have not yet been confirmed. RustOS targets x86_64 and must be tested against the actual machine before installation.

The initial CPU baseline is x86_64 with SSE2 and NX. AVX/AVX2, SMEP, and SMAP are optional and must never be assumed; the kernel reports the processor brand and CPUID feature set during boot. AVX is not required for the desktop, browser, office tools, or Raster. Core 2 Duo compatibility is a design target, not a claim that every X51RL configuration has been tested. QEMU CI also boots with the Conroe CPU model (the Conroe/Merom-era Core 2 class) and checks that AVX/AVX2 and SMEP/SMAP can be absent.

## Rust-only project rule

Every first-party RustOS component is implemented in Rust: the kernel, drivers, system services, desktop, browser, office suite, and Raster. We will not add C, C++, or standalone assembly source files, and will not embed Chromium, WebKit, Gecko, Wine, Proton, or LibreOffice as a shortcut. Low-level CPU instructions may use inline assembly inside Rust source when the architecture requires it.

Build tools and firmware remain external requirements: Rust compiler/linker tooling, QEMU for tests, laptop firmware, and device firmware are not part of RustOS application code. Hardware protocols, drivers, parsers, and application logic that we implement will be Rust.

## Security model

RustOS follows defense in depth and a default-deny policy. The kernel requires NX and supervisor write-protect (CR0.WP) before continuing. SMEP and SMAP are enabled when the CPU advertises support; their availability is reported rather than assumed. Writable kernel data mappings are non-executable. User mappings are currently limited to isolated bootstrap probes and are accessed only through validated, single-CPU copy helpers; general user processes are not enabled.

Security is a release gate, not a claim that the prototype is already hardened. The complete policy and threat boundaries are tracked in [SECURITY.md](SECURITY.md). Legacy BIOS and unverified firmware do not provide a hardware root of trust, and unsupported CPU protections cannot be emulated safely in software.

## Layers

1. **Boot:** Legacy BIOS boot image using the Rust bootloader project.
2. **Kernel:** no_std x86_64 kernel, coalescing free-list heap with external-region support, fixed-capacity task scheduling policy core, validated 4-KiB physical frame allocator, initial OffsetPageTable integration with tested kernel mappings, kernel and ring-3 GDT code/data descriptors, a TSS with a guarded double-fault IST stack and a configured RSP0 privilege-transition stack, plus IDT exception diagnostics, a guarded 32-KiB kernel task stack with a canary, legacy PIC/PIT timer, and bounded PS/2 keyboard/pointing-device queues. QEMU verifies ring-3 selector RPL values and the configured RSP0 address. The opt-in smoke test maps user RX code and RW/NX stack pages, enters ring 3, and exercises an INT 0x80 gate. The separate Raster syscall ABI core is not yet wired to that gate. No register-preserving syscall entry stub, CPU context switching, or per-thread RSP0 switching is implemented yet.
3. **Hardware:** Read-only PCI enumeration (including display-controller vendor/device IDs), framebuffer, legacy 8259 PIC/PIT interrupts, PS/2 keyboard and standard relative pointing-device input, storage, network, audio, ACPI, and power management.
4. **Desktop and console:** a framebuffer desktop shell with wallpaper, top bar, dock, taskbar, Start menu, System Information window, and initial status windows for Files, Browser, and Writer. Keyboard shortcuts and a standard PS/2 pointer can open launchers; clicks select views, title-bar dragging moves the active window, and a close region returns home. The terminal window hosts the fixed-capacity diagnostic command buffer (HELP, INFO, CPU, MEMORY, DEVICES/PCI, GPU, CLEAR, VERSION). Rendering uses allocation-free software drawing and row-oriented clipped rectangle fills. This remains an early desktop shell, not a full compositor or user-mode application host. DEVICES performs a read-only PCI scan and reports device IDs, class/interface, firmware-assigned BAR addresses, and interrupt metadata without changing device configuration. GPU filters display-class PCI functions; PCI identity alone does not establish graphics API or driver support.
5. **Virtual memory:** no_std fixed-capacity address-space metadata connected to the kernel paging layer. The kernel VM manager allocates physical frames, installs supervisor mappings with writable/NX permission handling, reserves unmapped guard pages, and can unmap/recycle kernel-owned regions. The kernel can clone a separate PML4 root with supervisor-only shared kernel mappings and a private USER+WRITABLE+NX page. A no_std user-access core checks process bounds and every page touched by a buffer; the kernel walker combines effective USER/WRITABLE/NX permissions across paging levels. Interrupt-serialized, SMAP-aware copy_from_user/copy_to_user helpers are tested in QEMU and are explicitly single-CPU only. Ring-3 GDT descriptors and a guarded TSS.RSP0 stack are configured. QEMU maps an RX user-code page and an RW/NX stack with an unmapped guard, enters ring 3 through IRETQ, executes a test-only `INT 0x80` software-interrupt gate, returns to user mode, and then triggers INT3. Both handlers run at ring 0 on TSS.RSP0. This validates privilege transitions and interrupt return, and a separate `raster-nt` crate now defines a versioned private syscall ABI with fixed C layouts and a unit-tested dispatcher core. The `INT 0x80` IDT gate is still only a smoke-test handler: it does not save the full register frame or call that dispatcher. The probe is enabled only by the opt-in `ring3-smoke` Cargo feature; default boots continue to the desktop. General process entry, per-process lifecycle, CPU context switching, per-thread RSP0 switching, SMP-safe page-table synchronization, syscall boundaries, and page-fault-driven demand allocation remain unimplemented.
6. **System services:** read-only FAT32 parsing core behind a block-device interface; physical storage drivers, write support, networking, time, process isolation, IPC, and application loading remain planned.
7. **Desktop:** initial keyboard- and PS/2-pointer-driven framebuffer shell is implemented; full window manager, USB HID, file manager, settings service, and user-mode application hosting remain planned.
8. **Compatibility runtime:** Raster, an early-development Rust-native Windows compatibility layer. Its initial crates inspect/map PE images and model NT handles, process and thread lifecycle transitions, and user address-space policy, including entry/stack/TEB validation. It does not yet execute ring-3 programs, save/restore thread contexts, or provide a Windows API implementation, and does not embed Proton, Wine, or a Linux kernel. `raster-nt` includes a versioned private syscall ABI and safe dispatcher core, but the kernel entry gate does not yet invoke it and its service hooks are not connected to live kernel objects.
9. **Applications:** Rust browser, Rust office suite, and supported Windows programs through Raster.

## Security policy

A standalone no_std capability core provides opaque generation-checked handles bound to a principal, per-resource rights, subset-only cross-principal delegation, per-principal revocation, and resource-wide revocation. The task scheduling policy maps non-reused task IDs to principal identities and exposes an exit path that revokes task-owned capabilities. These policy APIs are not yet enforced by kernel object or system-call entry points; no user-mode process is allowed to access resources until that integration is complete. See [SECURITY.md](../SECURITY.md).

## Resource policy

The hardware is old and the RAM capacity is unknown. The first UI, browser renderer, and Raster graphics backend will use software rendering. GPU acceleration is optional, not required. The system should stay usable with little RAM and must avoid starting a browser background process until the user opens it.

## Safety and compatibility

The bootable USB will be tested without formatting or installing over the existing Linux Mint system. Disk installation is a separate milestone and must not be offered until storage detection, filesystem support, and a recovery path are tested.
