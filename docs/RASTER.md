# Raster — Windows application compatibility

**Status: early development.** Raster can inspect PE32/PE32+ files, map a bounded PE32+ image buffer, resolve exports from registered x86_64 modules by name or ordinal (including bounded DLL-forwarder chains), and bind x64 imports into a mapped image's IAT transactionally. IAT binding validates the mapped image metadata and every destination slot, resolves all symbols before writing, and leaves the image unchanged on failure. The `raster-nt` core provides NTSTATUS values, generation-checked handles, process/thread lifecycle metadata, W^X-checked address-space regions, and a bounded thread registry with executable-entry, stack, and TEB validation. Raster still does not create kernel processes, save/restore the user register image on real context switches, install per-process page tables for application execution, implement Win32/NT APIs, or execute machine code.

Raster is RustOS's Rust-native Windows compatibility runtime for running supported Windows user-mode applications and games directly on RustOS. Its goal is similar to Proton Experimental, but the implementation is independent and written in Rust.

The goal is similar to the user-facing purpose of Steam Proton: make selected Windows programs usable on a non-Windows operating system. The implementation is different: Raster will be written for RustOS in Rust. It will not be a Proton or Wine port and will not depend on a Linux kernel.

Raster is a compatibility layer, not a copy of Windows and not a virtual machine. It will provide the Windows executable format and API behaviour that supported applications need, implemented on top of RustOS services.

## Design rules

- All Raster-owned code is written in Rust.
- Windows applications run as isolated user-mode processes.
- Windows API support is implemented incrementally and documented.
- Unsupported APIs must fail clearly; they must not silently pretend to work.
- Raster must not require Vulkan or a modern GPU for its first milestones.
- Raster must not load Windows kernel drivers.
- Applications receive only the filesystem, network, input, and device access allowed by RustOS security policy.
- Compatibility is reported per application and version, not advertised as universal.

## Planned components

| Component | Responsibility |
| --- | --- |
| raster-loader | Validate/map PE images, apply relocations, resolve named/ordinal exports and forwarders, and transactionally bind x64 imports into the image IAT. Process startup and API implementations are later steps. |
| raster-nt | Provide NT process/thread objects, generation-checked handles, virtual-memory policy, and later timing, synchronization, and object services. |
| raster-win32 | Implement selected Windows APIs, initially a small ntdll/kernel32 subset, then selected user32, gdi32, and other APIs. |
| raster-files | Map Windows paths and file operations onto the RustOS filesystem with permission checks. |
| raster-gui | Translate supported window, drawing, keyboard, and mouse operations into RustOS desktop services. |
| raster-audio | Provide selected WinMM and DirectSound-style audio operations through the RustOS audio service. |
| raster-net | Provide a documented subset of Winsock on top of the RustOS network stack. |
| raster-graphics | Start with software-rendered GDI-style drawing; later investigate DirectDraw and selected older Direct3D interfaces. |

`raster-pe` is a safe no_std PE inspection library for PE32 and PE32+ metadata, imports, exports, forwarded exports, and base relocations. It exposes `import_bindings`, which reports every imported DLL/symbol with the RVA of its destination IAT slot and checks pointer alignment and image bounds. `raster-loader` maps a bounded PE32+ image into a Rust byte buffer, copies headers and sections, zero-fills virtual tails, checks the entry point, and applies DIR64 relocations. Its `ModuleCatalog` records bounded x86_64 export metadata and resolves exact names or ordinals, following forwarded exports across registered modules with a recursion cap. `bind_import_address_table` resolves all imports and validates all IAT slots before writing any addresses, so a failed resolution does not leave a partially patched image. This is a buffer-level x64 loader operation; it does not create page-table mappings, execute code, or implement the Windows APIs being imported. `raster-nt` is a no_std policy foundation: it models NTSTATUS values, generation-checked object handles with access masks, process state transitions, bounded page-aligned user address-space regions, and a fixed-capacity thread registry. Thread creation checks that the process is active, the start address is executable, the user stack is writable/non-executable, and the TEB address belongs to a writable thread-environment region. Threads support validated ready/running/blocked/suspended/terminated transitions, process-wide termination, and reaping; thread IDs are monotonic and are not reused. The core can build a validated Windows x64 initial register image: entry in RIP, first argument in RCX, ABI-aligned RSP with the 32-byte home area reserved, ring-3 CS/SS selectors, IF/IOPL cleared, and a return trampoline verified executable in the process map. This remains metadata only: the kernel must write the synthetic return address, attach a kernel stack, switch page-table roots, and enter/restore ring 3. The registry is not yet wired to RustOS's scheduler or page tables. `raster-nt` also now defines an explicitly versioned private syscall ABI: five stable internal IDs, six argument slots, a C-layout user-register snapshot, NTSTATUS/value returns, basic CPL3 frame validation, and a safe allocation-free dispatcher. Implemented routes are ABI-version query, close-object, yield, exit-current-thread, and current-process-ID; service callbacks that are not supplied return `STATUS_NOT_IMPLEMENTED`. This dispatcher is unit-tested but is not yet connected to the test-only INT 0x80 gate, a register-saving entry stub, actual kernel services, or a runnable Windows process.

## Private syscall ABI

Raster's syscall numbers are an internal RustOS ABI, not copied Windows NT syscall numbers. Windows syscall numbers vary by Windows build and are not a stable cross-version interface. The future Rust-native ntdll compatibility layer will translate the supported Nt*/Rtl* functions into this versioned internal ABI.

Version 1.0 currently defines five IDs: query ABI version, close object, yield execution, exit current thread, and query current process ID. The 88-byte C-layout frame carries the number, six integer arguments (RDI, RSI, RDX, R10, R8, R9), interrupted user RIP/RSP/RFLAGS, user CS/SS selectors, and an explicit reserved field. The 16-byte return record carries NTSTATUS, a reserved word, and a 64-bit value. The dispatcher validates CPL3 selector RPLs, user-range RIP/RSP bounds, zeroed reserved fields, and rejects IOPL elevation before routing. Ordinary results carry NTSTATUS plus a 64-bit value. A successful ExitCurrentThread operation returns a separate ThreadExited disposition, so a future entry stub must switch away and must never IRETQ to the terminated thread; a failed exit returns its NTSTATUS normally. Unknown IDs return STATUS_INVALID_SYSTEM_SERVICE; missing kernel service implementations return STATUS_NOT_IMPLEMENTED.

This is a tested dispatcher core with mock service tests, not a live syscall path yet. The kernel's opt-in INT 0x80 test proves the IDT gate and IRETQ return, but the gate does not capture the register frame or call this dispatcher. A future assembly entry stub must save all required GPRs, build the frame, validate/copy user memory safely, call the dispatcher, and restore the return registers. Process/thread objects, capabilities, and real kernel services must be connected before any Windows API can depend on them.

## Development stages

### R0 — Specification and test corpus
- [x] Define Raster as a Rust-native compatibility project, separate from Proton/Wine.
- [ ] Define supported PE variants and a versioned API support table.
- [ ] Prepare small, redistributable test applications with source code.

### R1 — PE inspection
- [x] Build a safe PE32/PE32+ header and section parser in Rust.
- [x] Validate header and section bounds, alignments, machine type, and architecture metadata.
- [x] Add unit tests for valid x86/x86_64 headers and malformed input.
- [x] Parse the import descriptor table and bounded DLL names.
- [x] Parse imported function references by name or ordinal for x86 and x86_64.
- [x] Parse named, ordinal-only, and forwarded exports for PE32/PE32+.
- [x] Parse base-relocation blocks and validate relocation targets for PE32/PE32+.
- [ ] Add fuzz-style parser tests.
- [ ] Add a host-side inspection tool before executable loading exists.
- [x] Add a bounded x86_64 module export catalog with name/ordinal lookup and forwarded-export resolution.
- [ ] Bind resolved module exports into importing images' IATs and handle API-set module aliases.

### R2 — First executable process
- [ ] Finish RustOS user-mode process isolation and virtual memory.
- [x] Map PE32+ headers and sections into a bounded zero-filled image buffer.
- [x] Validate executable entry-point and section layout; apply DIR64 relocations.
- [x] Add an initial NTSTATUS, process lifecycle, and generation-checked handle policy core.
- [x] Add bounded user address-space region validation with page alignment, overlap checks, W^X rejection, and no-access guard reservations.
- [x] Add fixed-capacity NT thread descriptors with validated executable entry points, writable stacks, TEB regions, lifecycle transitions, process-wide termination, and monotonic thread IDs.
- [ ] Attach architecture-specific saved CPU contexts and kernel stacks; connect Raster threads to the RustOS scheduler and isolated process page tables.
- [ ] Connect image mapping and Raster process metadata to isolated x86_64 kernel processes, physical frames, and syscall boundaries.
- [x] Bind x64 named/ordinal imports into a mapped image's IAT after transactional symbol resolution.
- [ ] Resolve Windows API-set schema aliases and connect imports to implemented Rust-native Windows API functions.
- [ ] Add a minimal process entry point and clean exit path.
- [ ] Run a small test program that does not require a graphical interface.

### R3 — Console applications
- [ ] Implement essential process, memory, clock, and error APIs.
- [ ] Implement basic standard input/output and console operations.
- [ ] Implement file access through RustOS permission checks.
- [ ] Implement basic threads and synchronization primitives.

### R4 — Windowed applications
- [ ] Implement a small user32 window and message subset.
- [ ] Implement basic gdi32 drawing with the RustOS software renderer.
- [ ] Connect keyboard, mouse, and window focus.
- [ ] Run simple native Windows GUI test programs.

### R5 — Older games and multimedia
- [ ] Add basic audio playback and timing APIs.
- [ ] Add game input support.
- [ ] Investigate DirectDraw and selected older Direct3D interfaces.
- [ ] Prefer software rendering and optional hardware backends.

### R6 — Networking and broader compatibility
- [ ] Add a tested Winsock subset.
- [ ] Add selected additional Win32 APIs based on real application traces.
- [ ] Build per-application compatibility profiles and readable diagnostics.
- [ ] Publish a tested application compatibility list.

### R7 — 32-bit and broader game support
- [ ] Investigate 32-bit x86 process support.
- [ ] Add additional graphics APIs only when the hardware and driver model justify them.
- [ ] Evaluate application performance and memory usage on the target laptop.

## Important limits

A Windows executable will not run merely because a PE loader exists. Applications can depend on thousands of API calls, Windows-specific behaviours, graphics interfaces, codecs, fonts, networking, and third-party libraries. Each supported feature must be implemented and tested.

The first target is simple x86_64 console programs, then basic GUI applications. Older games are a later goal. Newer games may require advanced DirectX versions, GPU features, anti-cheat systems, DRM, or Windows kernel drivers. Raster will not promise compatibility with those systems, and Windows kernel drivers are outside its scope.

The ASUS X51RL is old hardware and its exact GPU and RAM are not confirmed. The first graphics backend will therefore be software rendering. A Vulkan-based translation path must not be a requirement for Raster to start.

## Dependencies

Raster implementation begins after RustOS has:
- user-mode processes and virtual memory;
- a working filesystem and file permissions;
- a basic desktop/window service;
- keyboard and mouse input services;
- an audio service before audio compatibility is claimed;
- a documented application and system-call interface.

Until those foundations exist, Raster's process and thread models remain policy descriptors rather than executable Windows processes.
