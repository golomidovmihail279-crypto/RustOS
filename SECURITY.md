# RustOS security policy

**Status:** active design and early implementation. RustOS is an experimental kernel prototype, not a hardened operating system and not safe for sensitive data.

## Security goals

RustOS will use defense in depth, least privilege, explicit capabilities, memory isolation, secure update verification, and a small default attack surface. A failure in a browser, document parser, driver, or application must not automatically grant unrestricted kernel access.

No security control is considered complete until it has an implementation, negative tests, and a documented failure mode.

## Current protections

- The kernel requires CPU support for NX and enables EFER.NXE before setting up kernel mappings.
- The kernel enables CR0.WP so supervisor-mode writes respect read-only page-table permissions.
- SMEP and SMAP are enabled when reported by CPUID. They are optional because the first hardware target is an older x86_64 laptop.
- The VM policy rejects writable+executable regions. Kernel data mappings use NX; guard pages remain unmapped.
- The QEMU smoke test requires the NX and write-protect indicators to be present in the serial boot log.
- CPU exceptions are reported over COM1 with the saved interrupt frame; page faults additionally report CR2 and decoded error-code flags before the kernel halts. This is diagnostic fail-stop behavior, not fault recovery or process isolation. A no_std exception-core crate tests the page-fault bit decoder in CI.
- The kernel allocates a dedicated 16-KiB writable/NX double-fault stack through the kernel VM manager, places an unmapped guard page on either side, clears the stack memory before use, and installs it through the x86_64 TSS/IST. QEMU checks both guard pages and the IST boot marker.
- The kernel VM manager can reserve zeroed writable/NX task stacks between unmapped guard pages and place a canary at the low end of each downward-growing stack. The current kernel reserves and verifies one 32-KiB stack for future tasks, including a boot-time negative test that temporarily corrupts and restores the canary. The QEMU scheduler probes now execute real cooperative and PIT-driven context switches between two bounded kernel tasks on separate guarded stacks. The timer test saves/restores RFLAGS and resumes the suspended interrupt-handler frame; both task stacks' canaries and unmapped guard pages are checked on every PIT scheduling point and again after task completion. This remains a single-CPU kernel test: general-purpose per-task canary enforcement outside the bounded timer test, FPU/XSAVE ownership, SMP, ring-3 scheduling, and per-task RSP0 switching are not implemented.
- The kernel can create a separate PML4 root, retain the active kernel code/stack/heap and required VM regions as supervisor-only shared mappings, map a private lower-half USER+WRITABLE+NX page, switch CR3 to it, and restore the old root. QEMU verifies shared kernel PML4 entries remain supervisor-only. A no_std user-access core checks process bounds and every page touched by a buffer; the kernel page-table walker combines effective USER, WRITABLE, and NX permissions across all paging levels, including huge pages. Interrupt-serialized, SMAP-aware copy_from_user/copy_to_user helpers validate the full range before copying and are exercised by QEMU. These copy helpers are explicitly single-CPU only: ring-3 execution, process lifetime/ownership, SMP page-table synchronization, user task scheduling, and syscall boundaries remain unimplemented.
- The diagnostic shell's CREATE command requires an explicit disk index from DISKS, checks the ATA driver's verified FLUSH CACHE capability, and creates only a new 8.3 name; existing files are never overwritten. It is not a file editor or a full filesystem management interface.
- The FAT32 replacement path uses copy-on-write: it validates the old chain and preflights new clusters while preserving the old chain, writes the new data/FAT chain, then switches the directory entry before freeing old clusters. If old-chain cleanup fails after commit, the new file remains valid and the operation reports leaked clusters. This is not a journal and cannot guarantee recovery from arbitrary power loss or hardware write failure. Shell WRITE requires explicit disk selection and verified FLUSH CACHE support.
- The FAT32 WRITE operation uses copy-on-write replacement: it validates and retains the old chain, preflights a separate new chain, writes its data/FAT entries, commits the directory entry, and only then frees old clusters. A failure before commit can leak new clusters but leaves the old directory entry in place; a cleanup failure after commit leaves the new file valid and reports the unreclaimed old clusters. This reduces destructive ordering risks but is not journaling and does not guarantee recovery from power loss or a failing device.
- The FAT32 create-only path checks for an unused 8.3 name, preflights all required free clusters, invalidates valid FSInfo free-count hints before metadata updates, writes data sectors and FAT chains before the directory entry, and never replaces an existing file. A failure before the final directory entry can leak clusters; there is no journal or crash-recovery guarantee. QEMU exercises this only on a temporary disk guarded by a unique sentinel; no shell or desktop file-write command is exposed.
- The ATA driver exposes single-sector writes only when IDENTIFY reports a valid FLUSH CACHE capability, and reports success only after the cache flush completes. The QEMU write test requires an exact sentinel in the dedicated scratch disk's final otherwise-unallocated sector; it does not write arbitrary discovered disks. No filesystem or shell write operation is exposed yet.
- ACPI firmware data is treated as untrusted input. The read-only parser bounds RSDP/SDT lengths, verifies checksums, validates RSDT/XSDT entry alignment and MADT subtable lengths, and verifies physical ranges against the bootloader memory map before reading them. Discovery does not write chipset registers, enable APIC mode, or access power-management ports.
- The standalone rustos-security-core crate provides a fixed-capacity capability table with opaque generation handles bound to a specific principal, per-resource rights, subset-only cross-principal delegation, per-process revocation, and resource-wide revocation. The task scheduling policy maps non-reused TaskIds to these principals and exposes a termination operation that revokes capabilities owned by the exiting task. These are policy-layer controls, not yet kernel syscall or hardware-resource enforcement.

These protections reduce memory-corruption impact. They do not prove the absence of bugs, and they do not isolate applications because user-mode processes do not exist yet.

## Planned security controls

### Boot and updates
- Verify a signed boot manifest and kernel image before execution where the boot path provides a trustworthy verification stage.
- Sign update packages, validate version metadata, and prevent downgrade/rollback.
- Keep recovery images and update transactions atomic.
- Treat legacy BIOS without a hardware root of trust as a reduced-security boot mode; software signature checks cannot protect against a malicious firmware already controlling the boot process.

### Kernel and memory
- Maintain W^X for every mapping, keep kernel pages supervisor-only, and avoid writable aliases to executable pages.
- Complete per-process address-space ownership and destruction, user/supervisor permissions, guarded user stacks, and live stack-canary checks.
- Use SMEP/SMAP when available. All user-memory access must remain behind the bounds, effective-page-permission, and serialized SMAP-aware copy helpers; audit them again before exposing syscalls.
- Validate every system-call number, pointer, length, handle, and state transition. Never trust user pointers or copy unbounded data into kernel memory.
- The bounds-only user-range validator is not sufficient authorization. Current copy helpers additionally check every mapped page and effective access permissions, but rely on single-CPU interrupt serialization. Before SMP or user processes are enabled, add page lifetime/pinning, address-space locks, TLB shootdowns, and capability ownership checks.
- Keep the number of unsafe blocks small; document safety invariants and review each new unsafe block.

### Processes, drivers, and services
- Connect principal-bound capability checks to process handles, system calls, filesystem objects, device interfaces, and IPC endpoints before any user-mode application can access them.
- Run applications in user mode with no ambient device or filesystem authority.
- Use capability handles and default-deny access to files, devices, and IPC endpoints.
- Keep drivers small; validate all hardware-controlled lengths and descriptors. Isolate drivers where hardware and kernel architecture permit.
- Do not expose raw physical memory, kernel symbols, or unrestricted port I/O to applications.

### Storage, files, and network
- Start with read-only mounts and no autorun. Add writes only after journaling or crash-safe transaction support.
- Enforce path normalization, ownership, permissions, quotas, and symlink-safe traversal.
- Use maintained, reviewed cryptographic implementations. Never invent cryptographic algorithms or protocols.
- Encrypt user data at rest after secure key storage and recovery design exist.
- For network services, default to closed ports, authenticated protocols, bounded parsing, and explicit firewall policy.

### Build and supply chain
- Pin toolchains and dependencies, review dependency changes, and generate an SBOM.
- Run formatting, Clippy, unit tests, fuzz tests, and security-specific regression tests in CI.
- Scan dependencies and repository changes; do not treat automated scanners as proof of safety.
- Reproducible builds and signed releases are planned release requirements.

## Threat boundaries

The initial Legacy BIOS target cannot offer verified firmware, Secure Boot, TPM-backed measured boot, or reliable rollback resistance unless the actual hardware provides additional support. CPU features vary; SMEP/SMAP may be absent. Physical attackers can remove storage or replace firmware. Rust reduces some classes of memory errors, but unsafe code, hardware drivers, logic flaws, and supply-chain compromise remain risks.

RustOS must not claim to be “maximally secure” until private processes, system-call boundaries, secure boot/update verification, storage permissions, and a full review/test program exist.
