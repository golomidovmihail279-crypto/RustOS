use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::PathBuf;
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
const ATA_MARKER_PREFIX: &str = "RUSTOS_ATA_READY devices=";
const FAT32_READ_MARKER: &str = "RUSTOS_FAT32_READ_READY";
const FAT32_LIST_MARKER: &str = "RUSTOS_FAT32_LIST_READY";
const SCHEDULER_MARKER: &str = "RUSTOS_SCHEDULER_READY";
const PREEMPTION_MARKER: &str = "RUSTOS_PREEMPTION_READY";
const ACPI_MARKER: &str = "RUSTOS_ACPI_READY ";
const ATA_WRITE_MARKER: &str = "RUSTOS_ATA_WRITE_READY";
const FAT32_CREATE_MARKER: &str = "RUSTOS_FAT32_CREATE_READY";
const FAT32_REPLACE_MARKER: &str = "RUSTOS_FAT32_REPLACE_READY";
const DESKTOP_MARKER: &str = "RUSTOS_DESKTOP_READY";
const KEY_EVENT_MARKER: &str = "RUSTOS_KEY_EVENT=a";
const BOOT_TIMEOUT: Duration = Duration::from_secs(20);


const STORAGE_SECTOR_COUNT: u32 = 70_000;
const STORAGE_PARTITION_START: u32 = 2_048;
const STORAGE_DISK_SECTOR_COUNT: u32 = STORAGE_PARTITION_START + STORAGE_SECTOR_COUNT;
const STORAGE_FILE_CONTENT: &[u8] = b"RustOS ATA PIO storage test\n";
const STORAGE_WRITE_TEST_BEFORE: &[u8] = b"RUSTOS-ATA-WRITE-TEST-V1";
const STORAGE_WRITE_TEST_AFTER: &[u8] = b"RUSTOS-ATA-WRITE-OK-V1";

struct StorageFixture {
    path: PathBuf,
}

impl Drop for StorageFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn create_storage_fixture() -> std::io::Result<StorageFixture> {
    use std::time::{SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "rustos-ata-smoke-{}-{nonce}.img",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)?;
    file.set_len(u64::from(STORAGE_DISK_SECTOR_COUNT) * 512)?;

    // Present the FAT32 volume as a primary MBR partition starting at LBA 2048.
    // The disk's LBA 0 is an MBR, not a FAT32 boot sector, so the kernel must
    // discover and validate the partition before mounting the filesystem.
    let mut mbr = [0_u8; 512];
    mbr[446] = 0x00; // Non-bootable data partition.
    mbr[447..450].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[450] = 0x0C; // FAT32 with LBA addressing.
    mbr[451..454].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    put_u32(&mut mbr, 454, STORAGE_PARTITION_START);
    put_u32(&mut mbr, 458, STORAGE_SECTOR_COUNT);
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    write_sector(&mut file, 0, &mbr)?;

    let volume_start = u64::from(STORAGE_PARTITION_START);
    let mut boot = [0_u8; 512];
    boot[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    boot[3..11].copy_from_slice(b"RUSTOS  ");
    put_u16(&mut boot, 11, 512);
    boot[13] = 1;
    put_u16(&mut boot, 14, 32);
    boot[16] = 2;
    put_u16(&mut boot, 17, 0);
    put_u16(&mut boot, 19, 0);
    boot[21] = 0xF8;
    put_u16(&mut boot, 22, 0);
    put_u16(&mut boot, 24, 63);
    put_u16(&mut boot, 26, 255);
    put_u32(&mut boot, 28, STORAGE_PARTITION_START);
    put_u32(&mut boot, 32, STORAGE_SECTOR_COUNT);
    put_u32(&mut boot, 36, 600);
    put_u16(&mut boot, 40, 0);
    put_u16(&mut boot, 42, 0);
    put_u32(&mut boot, 44, 2);
    put_u16(&mut boot, 48, 1);
    put_u16(&mut boot, 50, 6);
    boot[64] = 0x80;
    boot[66] = 0x29;
    put_u32(&mut boot, 67, 0x5255_5354);
    boot[71..82].copy_from_slice(b"RUSTOS     ");
    boot[82..90].copy_from_slice(b"FAT32   ");
    boot[510] = 0x55;
    boot[511] = 0xAA;
    write_sector(&mut file, volume_start, &boot)?;

    let mut fat = [0_u8; 512];
    put_u32(&mut fat, 0, 0x0FFF_FFF8);
    put_u32(&mut fat, 4, 0xFFFF_FFFF);
    put_u32(&mut fat, 8, 0x0FFF_FFFF);
    put_u32(&mut fat, 12, 0x0FFF_FFFF);
    write_sector(&mut file, volume_start + 32, &fat)?;
    write_sector(&mut file, volume_start + 632, &fat)?;

    let mut root = [0_u8; 512];
    root[..11].copy_from_slice(b"RUSTOS  TXT");
    root[11] = 0x20;
    put_u16(&mut root, 20, 0);
    put_u16(&mut root, 26, 3);
    put_u32(&mut root, 28, STORAGE_FILE_CONTENT.len() as u32);
    write_sector(&mut file, volume_start + 1232, &root)?;

    let mut contents = [0_u8; 512];
    contents[..STORAGE_FILE_CONTENT.len()].copy_from_slice(STORAGE_FILE_CONTENT);
    write_sector(&mut file, volume_start + 1233, &contents)?;

    // The final FAT32 data sector is otherwise unallocated in this fixture.
    // The kernel writes it only after matching this sentinel and only in the
    // opt-in QEMU smoke configuration.
    let mut scratch = [0_u8; 512];
    scratch[..STORAGE_WRITE_TEST_BEFORE.len()]
        .copy_from_slice(STORAGE_WRITE_TEST_BEFORE);
    write_sector(
        &mut file,
        volume_start + u64::from(STORAGE_SECTOR_COUNT) - 1,
        &scratch,
    )?;
    file.sync_all()?;

    Ok(StorageFixture { path })
}

fn write_sector(file: &mut File, lba: u64, sector: &[u8; 512]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(lba * 512))?;
    file.write_all(sector)
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}


#[cfg(unix)]
struct MonitorFixture {
    path: PathBuf,
}

#[cfg(unix)]
impl Drop for MonitorFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn create_monitor_fixture() -> MonitorFixture {
    use std::time::{SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    MonitorFixture {
        path: std::env::temp_dir().join(format!(
            "rustos-qemu-monitor-{}-{nonce}.sock",
            std::process::id()
        )),
    }
}

#[cfg(unix)]
fn inject_test_key(path: &PathBuf) -> Result<(), String> {
    use std::os::unix::net::UnixStream;

    let started = Instant::now();
    let mut socket = loop {
        match UnixStream::connect(path) {
            Ok(socket) => break socket,
            Err(error) if started.elapsed() < Duration::from_secs(3) => {
                let _ = error;
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                return Err(format!("QEMU monitor connection failed: {error}"));
            }
        }
    };

    socket
        .set_write_timeout(Some(Duration::from_secs(1)))
        .map_err(|error| format!("QEMU monitor timeout setup failed: {error}"))?;
    socket
        .write_all(b"sendkey a\n")
        .map_err(|error| format!("QEMU key injection failed: {error}"))?;
    socket
        .flush()
        .map_err(|error| format!("QEMU monitor flush failed: {error}"))?;
    Ok(())
}

#[cfg(not(unix))]
fn inject_test_key(_path: &PathBuf) -> Result<(), String> {
    Err("QEMU monitor socket injection is only enabled on Unix hosts".to_string())
}

fn main() -> ExitCode {
    let image = env!("RUSTOS_BIOS_IMAGE");
#[cfg(unix)]
    let monitor_fixture = create_monitor_fixture();
    let storage_fixture = match create_storage_fixture() {
        Ok(fixture) => fixture,
        Err(error) => {
            eprintln!("Could not create the temporary FAT32 test disk: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut command = Command::new("qemu-system-x86_64");
    command
        .arg("-machine")
        .arg("pc")
        // Model the older Conroe/Merom-era Core 2 platform instead of QEMU's
        // newer default virtual CPU. This keeps newer ISA features unavailable.
        .arg("-cpu")
        .arg("Conroe")
        .arg("-m")
        .arg("128M")
        .arg("-drive")
        .arg(format!("format=raw,file={image},if=ide,index=0"))
        .arg("-drive")
        .arg(format!(
            "format=raw,file={},if=ide,index=1",
            storage_fixture.path.display()
        ))
        .arg("-serial")
        .arg("stdio")
        .arg("-display")
        .arg("none")
        .arg("-no-reboot");

    #[cfg(unix)]
    command
        .arg("-monitor")
        .arg(format!(
            "unix:{},server=on,wait=off",
            monitor_fixture.path.display()
        ));

    #[cfg(not(unix))]
    command.arg("-monitor").arg("none");

    let mut child = match command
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
    let mut ata_ready = false;
    let mut fat32_read_ready = false;
    let mut fat32_list_ready = false;
    let mut scheduler_ready = false;
    let mut preemption_ready = false;
    let mut acpi_ready = false;
    let mut ata_write_ready = false;
    let mut fat32_create_ready = false;
    let mut fat32_replace_ready = false;
    let mut keyboard_test_sent = false;
    let mut keyboard_event_ready = false;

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
                if line.contains(KEY_EVENT_MARKER) {
                    keyboard_event_ready = true;
                }
                if desktop_ready && !keyboard_test_sent {
                    #[cfg(unix)]
                    {
                        match inject_test_key(&monitor_fixture.path) {
                            Ok(()) => {
                                println!("Injected PS/2 test key through the QEMU monitor.");
                                keyboard_test_sent = true;
                            }
                            Err(error) => {
                                eprintln!("{error}");
                                break;
                            }
                        }
                    }
                    #[cfg(not(unix))]
                    {
                        keyboard_test_sent = true;
                    }
                }
                if let Some(count) = line.strip_prefix(PCI_MARKER_PREFIX) {
                    pci_ready = count.trim().parse::<usize>().is_ok_and(|value| value > 0);
                }
                if let Some(count) = line.strip_prefix(GPU_MARKER_PREFIX) {
                    gpu_ready = count.trim().parse::<usize>().is_ok_and(|value| value > 0);
                }
                if let Some(count) = line.strip_prefix(ATA_MARKER_PREFIX) {
                    ata_ready = count.trim().parse::<usize>().is_ok_and(|value| value >= 2);
                }
                if line.contains(FAT32_READ_MARKER) {
                    fat32_read_ready = line.contains("content=true")
                        && line.contains("bytes=");
                }
                if line.contains(FAT32_LIST_MARKER) {
                    fat32_list_ready = line.contains("target=true")
                        && line.contains("count=");
                }
                if line.contains(SCHEDULER_MARKER) {
                    scheduler_ready = line.contains("dispatches=8")
                        && line.contains("completed=2")
                        && line.contains("runs=4,4")
                        && line.contains("steps=3,3");
                }
                if line.contains(ATA_WRITE_MARKER) {
                    ata_write_ready = line.contains("sector_write_flush_readback=true");
                }
                if line.contains(FAT32_CREATE_MARKER) {
                    fat32_create_ready = line.contains("file_readback=true");
                }
                if line.contains(FAT32_REPLACE_MARKER) {
                    fat32_replace_ready = line.contains("readback=true")
                        && line.contains("cleanup=true");
                }
                if let Some(payload) = line.strip_prefix(ACPI_MARKER) {
                    let fields: Vec<&str> = payload.split_ascii_whitespace().collect();
                    let number = |name: &str| {
                        fields.iter()
                            .find_map(|field| field.strip_prefix(name))
                            .and_then(|value| value.parse::<u64>().ok())
                    };
                    let root_ok = fields.iter().any(|field| {
                        *field == "root=XSDT" || *field == "root=RSDT"
                    });
                    acpi_ready = number("revision=").is_some()
                        && root_ok
                        && number("entries=").is_some_and(|value| value > 0)
                        && fields.iter().any(|field| *field == "fadt=true")
                        && fields.iter().any(|field| *field == "madt=true")
                        && number("lapic=").is_some_and(|value| value > 0)
                        && number("ioapic=").is_some_and(|value| value > 0);
                }
                if line.contains(PREEMPTION_MARKER) {
                    let fields: Vec<&str> = line.split_ascii_whitespace().collect();
                    let number = |prefix: &str| {
                        fields.iter()
                            .find_map(|field| field.strip_prefix(prefix))
                            .and_then(|value| value.parse::<u64>().ok())
                    };
                    let progress_ok = fields.iter()
                        .find_map(|field| field.strip_prefix("progress="))
                        .is_some_and(|value| {
                            let mut values = value.split(',');
                            let first = values.next().and_then(|part| part.parse::<u64>().ok());
                            let second = values.next().and_then(|part| part.parse::<u64>().ok());
                            matches!((first, second), (Some(a), Some(b)) if a > 0 && b > 0)
                        });
                    let runs_ok = fields.iter()
                        .find_map(|field| field.strip_prefix("runs="))
                        .is_some_and(|value| {
                            let mut values = value.split(',');
                            let first = values.next().and_then(|part| part.parse::<u64>().ok());
                            let second = values.next().and_then(|part| part.parse::<u64>().ok());
                            matches!((first, second), (Some(a), Some(b)) if a > 1 && b > 1)
                        });

                    preemption_ready = number("ticks=").is_some_and(|value| value >= 12)
                        && number("switches=").is_some_and(|value| value >= 8)
                        && number("completed=").is_some_and(|value| value == 2)
                        && number("stack_checks=").is_some_and(|value| value >= 12)
                        && progress_ok
                        && runs_ok;
                }
                if line.contains(TIMER_MARKER) {
                    timer_ready = true;
                }
                if timer_ready && context_switch_ready && ring3_probe_ready && syscall_gate_ready && ring3_trap_ready && preemption_ready && acpi_ready && ata_write_ready && fat32_create_ready && fat32_replace_ready {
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
        && ata_ready
        && fat32_read_ready
        && fat32_list_ready
        && scheduler_ready
        && preemption_ready
        && acpi_ready
        && ata_write_ready
        && fat32_create_ready
        && fat32_replace_ready
        && (!cfg!(unix) || (keyboard_test_sent && keyboard_event_ready))
    {
        println!("RustOS QEMU boot, PS/2 keyboard end-to-end input, ATA PIO primary-channel detection and sentinel-gated ATA sector write/flush/readback, FAT32 file creation and copy-on-write replacement/readback, ACPI RSDP/root-table/MADT discovery, cooperative round-robin and PIT-preemptive kernel schedulers, expandable heap, physical frame map, page mapping, kernel VM, framebuffer console and fixed-capacity shell, Core 2 Duo-compatible CPU profile, CPU inventory, exception diagnostics, CPU memory protections, guarded stacks, capability policy, isolated CR3 root, bounded user-buffer validation, per-page user permission checks, private user-page access, PIT interrupt, PCI inventory, PCI graphics-adapter inventory, guarded kernel stack context switches, ring-3 GDT selectors, TSS RSP0 stack, user RX/RW-NX mappings, Ring-3 INT 0x80 gate return, and final INT3 privilege transition: PASSED");
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "RustOS QEMU test incomplete after {} seconds (kernel: {}, PS/2: {}, heap: {}, heap growth: {}, frame map: {}, paging: {}, kernel VM: {}, security marker: {}, console marker: {}, shell marker: {}, console report: {}, console available: {}, exception diagnostics marker: {}, CPU marker: {}, CPU baseline: {}, Core 2 optional features: {}, NX/WP: {}, double-fault IST marker: {}, IST configuration: {}, kernel stack marker: {}, stack configuration: {}, context switch: {}, address-space marker: {}, address-space configuration: {}, user-range marker: {}, user-range configuration: {}, user-page-access marker: {}, user-page-access configuration: {}, ring-3 probe mapping: {}, syscall gate return: {}, ring-3 trap: {}, timer IRQ: {}, PCI inventory: {}, GPU inventory: {}, framebuffer desktop: {}, ATA devices: {}, FAT32 test read: {}, FAT32 directory listing: {}, cooperative scheduler: {}, PIT pre-emption: {}, ACPI discovery: {}, ATA write: {}, FAT32 create: {}, FAT32 replace: {}, key injected: {}, key event: {}).",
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
            desktop_ready,
            ata_ready,
            fat32_read_ready,
            fat32_list_ready,
            scheduler_ready,
            preemption_ready,
            acpi_ready,
            ata_write_ready,
            fat32_create_ready,
            fat32_replace_ready,
            keyboard_test_sent,
            keyboard_event_ready
        );
        ExitCode::FAILURE
    }
}
