use std::io::{BufRead, BufReader};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const BOOT_MARKER: &str = "RUSTOS_READY";
const BOOT_TIMEOUT: Duration = Duration::from_secs(20);

fn main() -> ExitCode {
    let image = env!("RUSTOS_BIOS_IMAGE");
    let mut child = match Command::new("qemu-system-x86_64")
        .arg("-machine")
        .arg("pc")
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
    let mut booted = false;

    while started.elapsed() < BOOT_TIMEOUT {
        let remaining = BOOT_TIMEOUT.saturating_sub(started.elapsed());
        match receiver.recv_timeout(remaining.min(Duration::from_millis(250))) {
            Ok(Ok(line)) => {
                println!("{line}");
                if line.contains(BOOT_MARKER) {
                    booted = true;
                    break;
                }
            }
            Ok(Err(error)) => {
                eprintln!("Could not read QEMU serial output: {error}");
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                eprintln!("QEMU closed its serial output before the boot marker appeared.");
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

    if booted {
        println!("RustOS QEMU boot smoke test: PASSED");
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "RustOS did not emit {BOOT_MARKER} within {} seconds.",
            BOOT_TIMEOUT.as_secs()
        );
        ExitCode::FAILURE
    }
}
