use std::fs::File;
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
const PAGING_MARKER: &str = "RUSTOS_PAGING_READY";
const TIMER_MARKER: &str = "RUSTOS_TIMER_READY";
const STORAGE_MARKER: &str = "RUSTOS_STORAGE_READY";
const BOOT_TIMEOUT: Duration = Duration::from_secs(20);

fn main() -> ExitCode {
    let image = env!("RUSTOS_BIOS_IMAGE");
    let test_disk = match create_fat32_test_disk() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Could not create FAT32 QEMU test disk: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut child = match Command::new("qemu-system-x86_64")
        .arg("-machine")
        .arg("pc")
        .arg("-m")
        .arg("128M")
        .arg("-drive")
        .arg(format!("format=raw,file={image}"))
        .arg("-drive")
        .arg(format!("format=raw,file={},if=ide,index=1", test_disk.display()))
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
            let _ = std::fs::remove_file(&test_disk);
            return ExitCode::FAILURE;
        }
    };

    let Some(stdout) = child.stdout.take() else {
        eprintln!("QEMU serial output could not be captured.");
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&test_disk);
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
    let mut paging_ready = false;
    let mut timer_ready = false;
    let mut storage_ready = false;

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
                if line.contains(PAGING_MARKER) {
                    paging_ready = true;
                }
                if line.contains(STORAGE_MARKER) {
                    storage_ready = true;
                }
                if line.contains(TIMER_MARKER) {
                    timer_ready = true;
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
    let _ = std::fs::remove_file(&test_disk);

    if kernel_ready && keyboard_ready && frame_map_ready && heap_ready
        && paging_ready && storage_ready && timer_ready {
        println!("RustOS QEMU boot, ATA PIO/FAT32 read, keyboard, reusable heap, memory map, paging, and PIT test: PASSED");
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "RustOS QEMU test incomplete after {} seconds (kernel: {}, PS/2: {}, heap: {}, frame map: {}, paging: {}, ATA/FAT32: {}, timer IRQ: {}).",
            BOOT_TIMEOUT.as_secs(),
            kernel_ready,
            keyboard_ready,
            heap_ready,
            frame_map_ready,
            paging_ready,
            storage_ready,
            timer_ready
        );
        ExitCode::FAILURE
    }
}


fn create_fat32_test_disk() -> std::io::Result<PathBuf> {
    const SECTORS: u64 = 70_000;
    const SECTOR_BYTES: u64 = 512;
    const FAT_START: u64 = 32;
    const FAT_SECTORS: u32 = 600;
    const SECOND_FAT_START: u64 = FAT_START + u64::from(FAT_SECTORS);
    const DATA_START: u64 = FAT_START + 2 * u64::from(FAT_SECTORS);

    let path = std::env::temp_dir().join(format!(
        "rustos-fat32-smoke-{}.img",
        std::process::id()
    ));
    let mut file = File::create(&path)?;
    file.set_len(SECTORS * SECTOR_BYTES)?;

    let mut boot = [0_u8; 512];
    boot[11..13].copy_from_slice(&512_u16.to_le_bytes());
    boot[13] = 1;
    boot[14..16].copy_from_slice(&32_u16.to_le_bytes());
    boot[16] = 2;
    boot[32..36].copy_from_slice(&(SECTORS as u32).to_le_bytes());
    boot[36..40].copy_from_slice(&FAT_SECTORS.to_le_bytes());
    boot[44..48].copy_from_slice(&2_u32.to_le_bytes());
    boot[510] = 0x55;
    boot[511] = 0xAA;
    write_sector(&mut file, 0, &boot)?;

    let mut fat = [0_u8; 512];
    fat[8..12].copy_from_slice(&0x0FFF_FFFF_u32.to_le_bytes());
    fat[12..16].copy_from_slice(&0x0FFF_FFFF_u32.to_le_bytes());
    write_sector(&mut file, FAT_START, &fat)?;
    write_sector(&mut file, SECOND_FAT_START, &fat)?;

    let mut root = [0_u8; 512];
    root[..11].copy_from_slice(b"RUSTOS  TXT");
    root[11] = 0x20;
    root[26..28].copy_from_slice(&3_u16.to_le_bytes());
    root[28..32].copy_from_slice(&10_u32.to_le_bytes());
    write_sector(&mut file, DATA_START, &root)?;

    let mut data = [0_u8; 512];
    data[..10].copy_from_slice(b"RustOS ATA");
    write_sector(&mut file, DATA_START + 1, &data)?;

    file.flush()?;
    Ok(path)
}

fn write_sector(file: &mut File, lba: u64, sector: &[u8; 512]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(lba * 512))?;
    file.write_all(sector)
}
