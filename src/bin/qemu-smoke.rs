use std::io::{BufRead, BufReader};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const BOOT_MARKER: &str = "RUSTOS_READY";
const KEYBOARD_MARKER: &str = "Keyboard: PS/2 IRQ enabled";
const FRAME_MAP_MARKER: &str = "RUSTOS_FRAME_MAP_READY";
const HEAP_MARKER: &str = "RUSTOS_HEAP_READY";
const HEAP_GROWTH_MARKER: &str = "RUSTOS_HEAP_GROWTH_READY";
const PAGING_MARKER: &str = "RUSTOS_PAGING_READY";
const KERNEL_VM_MARKER: &str = "RUSTOS_KERNEL_VM_READY";
const SECURITY_MARKER: &str = "RUSTOS_SECURITY_READY";
const CONSOLE_MARKER: &str = "RUSTOS_CONSOLE_INIT_DONE";
const SHELL_MARKER: &str = "RUSTOS_SHELL_READY";
const EXCEPTION_DIAGNOSTICS_MARKER: &str = "RUSTOS_EXCEPTION_DIAGNOSTICS_READY";
const CPU_MARKER: &str = "RUSTOS_CPU_READY";
const DOUBLE_FAULT_IST_MARKER: &str = "RUSTOS_DOUBLE_FAULT_IST_READY";
const KERNEL_STACK_MARKER: &str = "RUSTOS_KERNEL_STACK_READY";
const CONTEXT_SWITCH_MARKER: &str = "RUSTOS_CONTEXT_SWITCH_READY";
const USER_GDT_MARKER: &str = "RUSTOS_USER_GDT_READY";
const RING3_PROBE_MARKER: &str = "RUSTOS_RING3_PROBE_READY";
const RING3_TRAP_MARKER: &str = "RUSTOS_RING3_TRAP_READY";
const SYSCALL_GATE_MARKER: &str = "RUSTOS_SYSCALL_GATE_READY";
const ADDRESS_SPACE_MARKER: &str = "RUSTOS_ADDRESS_SPACE_READY";
const USER_RANGE_MARKER: &str = "RUSTOS_USER_RANGE_READY";
const USER_PAGE_ACCESS_MARKER: &str = "RUSTOS_USER_PAGE_ACCESS_READY";
const TIMER_MARKER: &str = "RUSTOS_TIMER_READY";
const PCI_MARKER_PREFIX: &str = "RUSTOS_PCI_READY count=";
const GPU_MARKER_PREFIX: &str = "RUSTOS_GPU_READY count=";
const DESKTOP_MARKER: &str = "RUSTOS_DESKTOP_READY";
const BOOT_TIMEOUT: Duration = Duration::from_secs(20);

fn main() -> ExitCode {
    let image = env!("RUSTOS_BIOS_IMAGE");
    let mut child = match Command::new("qemu-system-x86_64")
        .arg("-machine")
        .arg("pc")
        // Model the older Conroe/Merom-era Core 2 platform instead of QEMU's
        // newer default virtual CPU. This keeps newer ISA features unavailable.
        .arg("-cpu")
        .arg("Conroe")
        .arg("-m")
        .arg("128M")
        .arg("-drive")
        .arg(format!("format=raw,file={image}"))
        .arg("-serial")
        .arg("stdio")
        .arg("-display")
        .arg("none")
        .arg("-monitor")
        .arg("none")
        .arg("-no-reboot")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            eprintln!("Could not start QEMU: {error}");
            eprintln!("Install qemu-system-x86_64 and run this test again.");
            return ExitCode::FAILURE;
        }
    };

    let Some(stdout) = child.stdout.take() else {
        eprintln!("QEMU serial output could not be captured.");
        let _ = child.kill();
        let _ = child.wait();
        return ExitCode::FAILURE;
    };

    let (sender, receiver) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if sender.send(line).is_err() {
                break;
            }
        }
    });

    let started = Instant::now();
    let mut kernel_ready = false;
    let mut keyboard_ready = false;
    let mut frame_map_ready = false;
    let mut heap_ready = false;
    let mut heap_growth_ready = false;
    let mut paging_ready = false;
    let mut kernel_vm_ready = false;
    let mut security_marker_seen = false;
    let mut console_marker_seen = false;
    let mut shell_marker_seen = false;
    let mut console_report_seen = false;
    let mut console_available = false;
    let mut exception_diagnostics_marker_seen = false;
    let mut cpu_marker_seen = false;
    let mut cpu_baseline_ready = false;
    let mut core2_optional_features_ready = false;
    let mut required_cpu_protections_ready = false;
    let mut double_fault_ist_marker_seen = false;
    let mut double_fault_ist_configuration_ready = false;
    let mut kernel_stack_marker_seen = false;
    let mut kernel_stack_configuration_ready = false;
    let mut context_switch_ready = false;
    let mut user_gdt_ready = false;
    let mut ring3_probe_ready = false;
    let mut ring3_trap_ready = false;
    let mut syscall_gate_ready = false;
    let mut address_space_marker_seen = false;
    let mut address_space_configuration_ready = false;
    let mut user_range_marker_seen = false;
    let mut user_range_configuration_ready = false;
    let mut user_page_access_marker_seen = false;
    let mut user_page_access_configuration_ready = false;
    let mut timer_ready = false;
    let mut pci_ready = false;
    let mut gpu_ready = false;
    let mut desktop_ready = false;

    while started.elapsed() < BOOT_TIMEOUT {
        let remaining = BOOT_TIMEOUT.saturating_sub(started.elapsed());
        match receiver.recv_timeout(remaining.min(Duration::from_millis(250))) {
            Ok(Ok(line)) => {
                println!("{line}");

                if line.contains(BOOT_MARKER) {
                    kernel_ready = true;
                }
                if line.contains(KEYBOARD_MARKER) {
                    keyboard_ready = true;
                }
                if line.contains(FRAME_MAP_MARKER) {
                    frame_map_ready = true;
                }
                if line.contains(HEAP_MARKER) {
                    heap_ready = true;
                }
                if line.contains(HEAP_GROWTH_MARKER) {
                    heap_growth_ready = true;
                }
                if line.contains(PAGING_MARKER) {
                    paging_ready = true;
                }
                if line.contains(KERNEL_VM_MARKER) {
                    kernel_vm_ready = true;
                }
                if line.contains(SECURITY_MARKER) {
                    security_marker_seen = true;
                }
                if line.contains("CPU protections:") {
                    required_cpu_protections_ready =
                        line.contains("NX=true") && line.contains("WP=true");
                }
                if line.contains(EXCEPTION_DIAGNOSTICS_MARKER) {
                    exception_diagnostics_marker_seen = true;
                }
                if line.contains(CONSOLE_MARKER) {
                    console_marker_seen = true;
                }
                if line.contains(SHELL_MARKER) {
                    shell_marker_seen = true;
                }
                if line.contains("Framebuffer console: available") {
                    console_report_seen = true;
                    console_available = line.contains("available true");
                }
                if line.contains(CPU_MARKER) {
                    cpu_marker_seen = true;
                }
                if line.contains("CPU baseline:") {
                    cpu_baseline_ready =
                        line.contains("x86_64=true")
                            && line.contains("SSE2=true")
                            && line.contains("NX=true")
                            && line.contains("physical address bits=");
                }
                if line.contains("CPU optional:") {
                    // The Conroe profile intentionally lacks these later features.
                    core2_optional_features_ready =
                        line.contains("AVX hardware=false")
                            && line.contains("AVX2 hardware=false")
                            && line.contains("SMEP hardware=false")
                            && line.contains("SMAP hardware=false");
                }
                if line.contains(DOUBLE_FAULT_IST_MARKER) {
                    double_fault_ist_marker_seen = true;
                }
                if line.contains("Double-fault IST:") {
                    double_fault_ist_configuration_ready =
                        line.contains("16384 bytes, slot 0")
                            && line.contains("guard pages unmapped: true");
                }
                if line.contains(KERNEL_STACK_MARKER) {
                    kernel_stack_marker_seen = true;
                }
                if line.contains(CONTEXT_SWITCH_MARKER) {
                    context_switch_ready = line.contains("steps=3")
                        && line.contains("canary=true")
                        && line.contains("guards=true");
                }
                if line.contains("Kernel task stack:") {
                    kernel_stack_configuration_ready =
                        line.contains("32768 bytes")
                            && line.contains("guard pages unmapped: true")
                            && line.contains("canary intact and corruption detected: true");
                }
                if line.contains(RING3_PROBE_MARKER) {
                    ring3_probe_ready = line.contains("code_rx=true")
                        && line.contains("stack_rw_nx=true")
                        && line.contains("guard_unmapped=true");
                }
                if line.contains(SYSCALL_GATE_MARKER) {
                    syscall_gate_ready = line.contains("cs=");
                }
                if line.contains(RING3_TRAP_MARKER) {
                    ring3_trap_ready = line.contains("cs=");
                }
                if line.contains(USER_GDT_MARKER) {
                    user_gdt_ready = line.contains("code=0x1b")
                        && line.contains("data=0x23")
                        && line.contains("rsp0=0x");
                }
                if line.contains(ADDRESS_SPACE_MARKER) {
                    address_space_marker_seen = true;
                }
                if line.contains("Process address space:") {
                    address_space_configuration_ready =
                        line.contains("separate CR3: true")
                            && line.contains("kernel mappings shared: true")
                            && line.contains("supervisor-only kernel PML4: true")
                            && line.contains("user page read/write: true")
                            && line.contains("user mapping absent from kernel root: true");
                }
                if line.contains(USER_RANGE_MARKER) {
                    user_range_marker_seen = true;
                }
                if line.contains("User buffer validation:") {
                    user_range_configuration_ready =
                        line.contains("probe accepted: true")
                            && line.contains("null rejected: true")
                            && line.contains("overflow rejected: true")
                            && line.contains("kernel address rejected: true");
                }
                if line.contains(USER_PAGE_ACCESS_MARKER) {
                    user_page_access_marker_seen = true;
                }
                if line.contains("User page access:") {
                    user_page_access_configuration_ready =
                        line.contains("read: true")
                            && line.contains("write: true")
                            && line.contains("NX execute rejected: true")
                            && line.contains("unmapped cross-page rejected: true")
                            && line.contains("safe copy round-trip: true")
                            && line.contains("unsafe copy rejected: true");
                }
                if line.contains(DESKTOP_MARKER) {
                    desktop_ready = true;
                }
                if let Some(count) = line.strip_prefix(PCI_MARKER_PREFIX) {
                    pci_ready = count.trim().parse::<usize>().is_ok_and(|value| value > 0);
                }
                if let Some(count) = line.strip_prefix(GPU_MARKER_PREFIX) {
                    gpu_ready = count.trim().parse::<usize>().is_ok_and(|value| value > 0);
                }
                if line.contains(TIMER_MARKER) {
                    timer_ready = true;
                }
                if timer_ready && context_switch_ready && ring3_probe_ready && syscall_gate_ready && ring3_trap_ready {
                    break;
                }
            }
            Ok(Err(error)) => {
                eprintln!("Could not read QEMU serial output: {error}");
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                eprintln!("QEMU closed its serial output before all readiness markers appeared.");
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(Some(status)) = child.try_wait() {
                    eprintln!("QEMU exited before the kernel became ready: {status}");
                    break;
                }
            }
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();

    if kernel_ready
        && keyboard_ready
        && frame_map_ready
        && heap_ready
        && heap_growth_ready
        && paging_ready
        && kernel_vm_ready
        && security_marker_seen
        && console_marker_seen
        && shell_marker_seen
        && console_report_seen
        && console_available
        && exception_diagnostics_marker_seen
        && cpu_marker_seen
        && cpu_baseline_ready
        && core2_optional_features_ready
        && required_cpu_protections_ready
        && double_fault_ist_marker_seen
        && double_fault_ist_configuration_ready
        && kernel_stack_marker_seen
        && kernel_stack_configuration_ready
        && context_switch_ready
        && user_gdt_ready
        && ring3_probe_ready
        && syscall_gate_ready
        && ring3_trap_ready
        && address_space_marker_seen
        && address_space_configuration_ready
        && user_range_marker_seen
        && user_range_configuration_ready
        && user_page_access_marker_seen
        && user_page_access_configuration_ready
        && timer_ready
        && pci_ready
        && gpu_ready
        && desktop_ready
    {
        println!("RustOS QEMU boot, keyboard, expandable heap, physical frame map, page mapping, kernel VM, framebuffer console and fixed-capacity shell, Core 2 Duo-compatible CPU profile, CPU inventory, exception diagnostics, CPU memory protections, guarded stacks, capability policy, isolated CR3 root, bounded user-buffer validation, per-page user permission checks, private user-page access, and PIT interrupt, PCI inventory, PCI graphics-adapter inventory, guarded kernel stack context switches, ring-3 GDT selectors, TSS RSP0 stack, user RX/RW-NX mappings, Ring-3 INT 0x80 gate return, and final INT3 privilege transition: PASSED");
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "RustOS QEMU test incomplete after {} seconds (kernel: {}, PS/2: {}, heap: {}, heap growth: {}, frame map: {}, paging: {}, kernel VM: {}, security marker: {}, console marker: {}, shell marker: {}, console report: {}, console available: {}, exception diagnostics marker: {}, CPU marker: {}, CPU baseline: {}, Core 2 optional features: {}, NX/WP: {}, double-fault IST marker: {}, IST configuration: {}, kernel stack marker: {}, stack configuration: {}, context switch: {}, address-space marker: {}, address-space configuration: {}, user-range marker: {}, user-range configuration: {}, user-page-access marker: {}, user-page-access configuration: {}, ring-3 probe mapping: {}, syscall gate return: {}, ring-3 trap: {}, timer IRQ: {}, PCI inventory: {}, GPU inventory: {}, framebuffer desktop: {}).",
            BOOT_TIMEOUT.as_secs(),
            kernel_ready,
            keyboard_ready,
            heap_ready,
            heap_growth_ready,
            frame_map_ready,
            paging_ready,
            kernel_vm_ready,
            security_marker_seen,
            console_marker_seen,
            shell_marker_seen,
            console_report_seen,
            console_available,
            exception_diagnostics_marker_seen,
            cpu_marker_seen,
            cpu_baseline_ready,
            core2_optional_features_ready,
            required_cpu_protections_ready,
            double_fault_ist_marker_seen,
            double_fault_ist_configuration_ready,
            kernel_stack_marker_seen,
            kernel_stack_configuration_ready,
            context_switch_ready,
            address_space_marker_seen,
            address_space_configuration_ready,
            user_range_marker_seen,
            user_range_configuration_ready,
            user_page_access_marker_seen,
            user_page_access_configuration_ready,
            ring3_probe_ready,
            syscall_gate_ready,
            ring3_trap_ready,
            timer_ready,
            pci_ready,
            gpu_ready,
            desktop_ready
        );
        ExitCode::FAILURE
    }
}
