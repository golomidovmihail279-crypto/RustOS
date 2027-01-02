# RustOS roadmap

RustOS is an experimental operating system with all first-party system and application code implemented in Rust. The first target is the ASUS X51RL and compatible x86_64 computers with Legacy BIOS.

**Current stage: early kernel prototype. Not suitable as a daily-use OS.**

## Milestone 0 — Bootable kernel

- [x] Cargo workspace and kernel crate
- [x] x86_64 freestanding target
- [x] Legacy BIOS image generation through the Rust bootloader
- [x] Kernel entry point
- [x] COM1 serial diagnostics
- [x] Read usable memory map from boot information
- [x] Draw a simple RustOS splash on a supported framebuffer
- [x] Export target/rustos-bios.img
- [x] Add read-only PCI device enumeration with class/ProgIF, firmware-assigned BAR addresses, and interrupt metadata
- [x] Add QEMU boot smoke test
- [x] Add GitHub Actions build and QEMU test workflow
- [ ] Verify first successful CI run on the latest commit
- [x] Run the QEMU boot smoke test with the Conroe CPU profile to check the Core 2-era baseline

## Security baseline

- [x] Require NX support and enable EFER.NXE before kernel paging setup
- [x] Enable supervisor write-protect (CR0.WP) before kernel allocations
- [x] Enable SMEP and SMAP when the CPU advertises support
- [x] Add a dedicated 16-KiB double-fault interrupt stack through the TSS/IST, allocated as writable/NX VM pages with unmapped guard pages on both sides
- [x] Add a VM-backed 32-KiB kernel task stack allocator with unmapped guard pages and a canary check, including a boot-time corruption-detection test
- [x] Add ring-3 GDT code/data descriptors and configure TSS.RSP0 to the guarded kernel task stack; verify selector RPL values and the stack address in QEMU
- [x] Add an opt-in (`ring3-smoke`) controlled IRETQ ring-3 test with an RX user-code page, RW/NX stack, and unmapped guard; QEMU verifies a test-only INT 0x80 gate returns to user mode before the final INT3 trap through TSS.RSP0. This does not implement a syscall ABI or service dispatcher.
- [x] Check both guarded kernel test-task stacks' canaries and unmapped guard pages at every PIT scheduling point
- [ ] Enforce live stack-canary checks for every general kernel task and guarded user stacks
- [ ] Enforce W^X across every kernel and user mapping through one page-permission API
- [x] Create a separate PML4 root with supervisor-only shared kernel mappings and a private lower-half user mapping; verify CR3 switching, kernel PML4 permissions, and restoration in QEMU
- [x] Add a no_std user-buffer range validator with process bounds, null/zero-length rejection, overflow checks, and kernel-range exclusion
- [x] Add page-by-page effective page-table permission checks, including upper-level restrictions and huge-page mappings
- [x] Add interrupt-serialized, SMAP-aware copy_from_user/copy_to_user helpers with QEMU positive and negative probes (single-CPU only)
- [x] Define a versioned private Raster syscall ABI with typed IDs, fixed 88-byte/16-byte C-layout frame/return records, explicit reserved fields, CPL3/IOPL validation, allocation-free dispatch, and a distinct non-returning thread-exit disposition with unit tests
- [x] Define a validated Windows x64 initial thread register image with RCX argument, ABI-aligned RSP/home-space layout, ring-3 selectors, restricted RFLAGS, and executable return-trampoline validation
- [ ] Attach the validated user register image to the kernel's saved context and add a ring-3 restore path
- [ ] Add a register-preserving kernel entry stub that captures GPRs, builds the Raster syscall frame, invokes the dispatcher, and restores return registers
- [ ] Connect syscall service callbacks to real process/thread/object tables, capabilities, and user-memory copy helpers
- [x] Add an x86_64 cooperative kernel context-switch primitive that saves/restores callee-saved registers and RSP; verify repeated stack yields, canary integrity, and unmapped guards in the opt-in QEMU smoke test
- [x] Connect the round-robin policy to real cooperative kernel contexts with two guarded stacks, repeated yields, task exit/reap, and QEMU verification
- [x] Add single-CPU PIT IRQ0 pre-emption for two guarded kernel tasks; preserve RFLAGS and resume suspended interrupt frames; QEMU verifies repeated switches, progress, exit/reap, and return to the boot context
- [ ] Generalize pre-emption to a long-running kernel scheduler with SMP, FPU/XSAVE ownership, ring-3 tasks, per-task RSP0, and live stack-canary enforcement
- [ ] Generalize the one-off ring-3 probe into reusable process/thread entry contexts and per-thread kernel-stack/RSP0 switching
- [ ] Add per-process address-space ownership/lifetime, SMP-safe page-table synchronization, and strict syscall validation
- [ ] Audit every unsafe block and low-level CPU instruction; document its invariants
- [ ] Add fuzzing for parsers, filesystem metadata, image loader, and system-call input
- [ ] Add signed boot/update manifests and rollback protection where the boot platform permits
- [x] Implement a no_std capability policy core with default-deny access, principal-bound handles, subset-only cross-principal delegation, generation checks, per-process revocation, and resource-wide revocation
- [x] Bind task scheduler IDs to stable security principals and revoke task-owned capabilities on policy-layer termination
- [ ] Connect capability checks to process handles, syscalls, filesystem objects, devices, and IPC
- [ ] Add disk encryption and secure key handling before storing user data
- [ ] Add a security regression suite to CI and publish limitations for each supported CPU

## Milestone 1 — Basic hardware

- [ ] Validate framebuffer output in QEMU and on X51RL
- [x] Tested 4-KiB physical frame allocator core and boot memory-map validation
- [x] Enable bootloader physical-memory mapping and construct an OffsetPageTable
- [x] Map, read/write, unmap, and recycle one kernel-owned 4-KiB page with TLB invalidation
- [x] Add a no_std address-space region core with fixed-capacity first-fit allocation, overlap checks, guard reservations, and W^X permission validation
- [x] Connect the address-space region manager to active kernel page-table operations; allocate/release supervisor pages with physical frames and NX permissions
- [x] Create and QEMU-test a separate PML4 root with supervisor-only shared kernel mappings and a private user probe page
- [ ] Add per-process address-space ownership/destruction, general user-page mapping, page-fault handling, and SMP-safe permission enforcement
- [ ] Complete virtual-memory management: address spaces, page faults, general mapping APIs, and user mappings
- [x] Basic interrupt descriptor table and common exception handlers
- [x] Print page-fault CR2, error flags, and CPU interrupt frame before fail-stop
- [x] PIT timer at 100 Hz on the legacy 8259 PIC
- [x] PS/2 keyboard IRQ input with a bounded lock-free scancode queue
- [x] Standard PS/2 pointing-device IRQ12 input with a bounded lock-free packet queue
- [x] Basic allocation-free framebuffer text console with scrolling and PS/2 keyboard echo
- [x] Initial interactive fixed-capacity diagnostic shell with bounded LS/CAT access to read-only FAT32
- [x] Initial read-only PCI device discovery and hardware ID report
- [x] PCI display-controller inventory with vendor/device IDs and QEMU smoke coverage
- [x] Read-only ACPI RSDP and RSDT/XSDT discovery with length/checksum validation for SDTs
- [x] Validate MADT record bounds and report LAPIC/I/O-APIC topology plus FADT presence in QEMU; leave APIC activation and power registers untouched
- [ ] Add guarded I/O APIC routing, local APIC timer, and interrupt-controller mode switching after physical-hardware validation

## Milestone 2 — Core operating-system services

- [x] Tested no_std free-list heap allocator with split, free, coalescing, and reuse
- [x] Add an allocator API for registering additional writable mapped memory regions
- [x] Map 64 physical frames into a dedicated virtual range and register a 256-KiB heap extension at boot; verify cross-region allocation and reuse in QEMU
- [ ] Complete virtual-memory management: private address spaces, demand paging, and user mappings
- [x] 512-byte block-device interface connected to the FAT32 reader
- [x] Read-only no_std FAT32 parser core with 8.3 lookup, bounded file reads, and bounded root/nested directory listing
- [x] Read-only ATA PIO driver for primary IDE master/slave devices with bounded polling and LBA28 validation
- [x] Add bounded single-sector ATA PIO writes when IDENTIFY confirms FLUSH CACHE support; QEMU verifies write, flush and readback only on a sentinel-marked scratch sector
- [x] QEMU end-to-end test that discovers an MBR primary FAT32 partition at LBA 2048, reads an exact file, and enumerates its root-directory entry
- [x] Add FAT32 create-only 8.3 file support in existing directories with bounded free-cluster preflight, FAT mirroring/active-FAT handling, FSInfo hint invalidation, data/FAT-before-directory commit ordering and unit tests
- [x] Verify ATA-backed FAT32 file creation, readback and directory enumeration in QEMU using only the dedicated sentinel-marked temporary disk
- [x] Expose explicit-disk DISKS and create-only CREATE DISK FILE.TXT [TEXT] commands in the diagnostic shell; reject disks without verified FLUSH CACHE support
- [x] Add copy-on-write FAT32 replacement for existing 8.3 files; commit new directory metadata before reclaiming old clusters
- [x] Expose explicit-disk WRITE DISK FILE.TXT TEXT in the diagnostic shell, with bounded old/new chain scratch and flush-capability checks
- [x] Verify QEMU replacement readback, directory entry and old-chain reclamation on the sentinel-marked disk
- [x] Add copy-on-write replacement for existing FAT32 8.3 files; validate old chain, preflight new clusters, switch directory entry, then reclaim old clusters
- [x] Expose explicit-disk WRITE DISK FILE.TXT TEXT in the diagnostic shell with bounded old/new cluster scratch and FLUSH CACHE capability checks
- [x] Verify FAT32 replacement readback and old-chain reclamation on the sentinel-marked QEMU disk
- [ ] Add file editing, append, rename/delete, graphical file manager, and safe directory growth
- [ ] Add directory growth, file replacement/deletion, LFN, crash recovery and journaling before exposing general filesystem writes
- [x] Primary MBR FAT32 partition probing and FAT32 superfloppy detection
- [ ] Secondary IDE channels, AHCI, NVMe, SATA-native mode, GPT and extended partition support
- [ ] FAT long-file-name support and broader filesystem validation
- [ ] FAT32 writes and a crash-safe writable filesystem
- [x] Fixed-capacity no_std round-robin task policy core (ready, running, blocked, exited, reap)
- [x] Cooperative kernel context switching with guarded task stacks, round-robin dispatch, and exit/reap verification in QEMU
- [x] QEMU-verified single-CPU PIT-driven pre-emption between two bounded kernel tasks
- [ ] General-purpose task scheduler with per-task address spaces, ring-3 execution, SMP, and FPU/XSAVE state management
- [ ] System call and IPC interfaces

## Milestone 3 — Laptop support

- [ ] Confirm exact CPU SKU and RAM capacity
- [ ] Identify graphics, audio, Wi-Fi, Ethernet, and touchpad controllers
- [ ] Add drivers based on detected PCI/ACPI hardware IDs
- [ ] Battery and power reporting where hardware permits
- [ ] Suspend and resume where hardware permits

## Milestone 4 — User environment

- [ ] Full multi-window manager and compositor
- [x] Basic PS/2 pointer, click handling, Start-menu/dock launchers, close control, and title-bar dragging
- [x] Initial framebuffer desktop shell with Start menu, dock, taskbar, System Information, status windows, and basic pointer interaction
- [ ] Functional file manager and mounted filesystems
- [x] Fixed-capacity diagnostic shell (HELP, INFO, CPU, MEMORY, DEVICES/PCI, GPU, LS, CAT, CLEAR, VERSION)
- [x] Terminal window hosted by the framebuffer desktop
- [ ] Full terminal with command execution and job control
- [ ] Rust application format and system API
- [ ] Settings application
- [ ] Lightweight text editor

## Milestone 5 — RustOS Browser

- [x] Initial no_std HTML tokenizer with unit tests
- [ ] Local HTML document viewer
- [ ] HTML and DOM
- [x] Initial basic CSS selector/style parser and block/inline layout core
- [ ] Expand CSS compatibility and connect a framebuffer page renderer
- [ ] Software page renderer
- [ ] Network stack integration
- [ ] HTTPS and certificate validation
- [ ] JavaScript engine integration
- [ ] Tabs, history, downloads, and browser settings

## Milestone 6 — Rust Office

- [x] Initial no_std document model and text-edit operations with unit tests
- [x] Approximate Writer line wrapping, heading sizes, page margins, and page-break calculation
- [x] Initial no_std spreadsheet workbook model and CSV import/export
- [x] Basic Rust formula evaluator: arithmetic, A1 references, ranges, SUM/AVERAGE/COUNT/MIN/MAX, cycle detection
- [ ] Shared document model and visual text editor
- [ ] ODT/DOCX text document import/export
- [ ] Spreadsheet and CSV support
- [ ] XLSX import/export
- [ ] Presentation editor
- [ ] ODP/PPTX import/export
- [ ] PDF viewer and export

## Milestone 7 — Raster Windows compatibility

Raster is an early-development Rust-native Windows compatibility runtime with initial PE inspection/mapping and NT process-policy foundations. It is inspired by Proton Experimental's purpose, but is implemented independently in Rust for RustOS; it does not reuse Proton/Wine or a Linux kernel.

- [x] Define the Rust-only architecture and compatibility limits
- [x] Initial PE32/PE32+ header and section inspection in Rust
- [x] PE header, section, data-directory, and DLL import-descriptor parsing
- [x] Import lookup tables by name or ordinal for x86 and x86_64
- [x] Export tables and base relocation parsing
- [ ] Broader malformed-file and fuzz testing
- [x] Rust PE32+ image mapping core with section validation and DIR64 relocation
- [x] Bounded x86_64 export catalog with name/ordinal lookup and forwarded-export resolution across registered modules
- [x] Parse import records together with exact IAT slot RVAs for PE32 and PE32+
- [x] Transactionally bind x64 imports into a mapped image's IAT after resolving all symbols
- [ ] Support API-set aliases and connect imports to Rust-native Windows API implementations
- [x] Initial NTSTATUS representation and process lifecycle state validation
- [x] Fixed-capacity NT object handle table with access checks and generation-based stale-handle rejection
- [x] Bounded user address-space region policy with page alignment, overlap checks, W^X rejection, and no-access guard regions
- [x] Fixed-capacity NT thread registry with executable-entry, writable-stack, and TEB validation
- [x] Thread lifecycle transitions, process-wide thread termination, and monotonic non-reused thread IDs
- [ ] Attach saved CPU contexts and kernel stacks; connect NT threads to kernel scheduling, per-process page tables, physical frames, and security capabilities
- [ ] Implement ring-3 execution, syscall entry, and Windows API import resolution
- [ ] Essential Windows process, memory, console, and file APIs
- [ ] Basic Win32 GUI and GDI software rendering
- [ ] Keyboard and mouse integration
- [ ] Audio and networking API subsets
- [ ] Older game graphics interfaces
- [ ] Investigate 32-bit x86 support
- [ ] Publish tested per-application compatibility results

Raster depends on process isolation, virtual memory, filesystem permissions, a desktop/window service, and relevant device services. Windows kernel drivers and universal compatibility with modern games are not target promises. See [RASTER.md](RASTER.md).

## Compatibility policy

The first target is this laptop and QEMU, not every PC. No driver, Wi-Fi support, modern website compatibility, or Office-format compatibility is considered implemented until it has been tested. Boot from USB first; installation to the internal drive is a separate later milestone.
