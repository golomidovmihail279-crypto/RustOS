use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process;

const BOOT_MARKER: &str = "RUSTOS_READY";
const KEYBOARD_MARKER: &str = "Keyboard: PS/2 IRQ enabled";
const TIMER_MARKER: &str = "RUSTOS_TIMER_READY";
const KEY_EVENT_MARKER: &str = "RUSTOS_KEY_EVENT=a";
const BOOT_TIMEOUT: Duration = Duration::from_secs(20);
const KEY_TIMEOUT: Duration = Duration::from_secs(3);

fn main() -> ExitCode {
    let image = env!("RUSTOS_BIOS_IMAGE");
    let qmp_socket = std::env::temp_dir()
        .join(format!("rustos-qmp-{}.sock", process::id()));
    let _ = fs::remove_file(&qmp_socket);
    let qmp_argument = format!("unix:{},server=on,wait=off", qmp_socket.display());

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
        .arg("-qmp")
        .arg(qmp_argument)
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
        let _ = fs::remove_file(&qmp_socket);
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
    let mut timer_ready = false;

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

    let mut key_received = false;
    if kernel_ready && keyboard_ready && timer_ready {
        match send_qmp_key(&qmp_socket) {
            Ok(()) => {
                let key_started = Instant::now();
                while key_started.elapsed() < KEY_TIMEOUT {
                    let remaining = KEY_TIMEOUT.saturating_sub(key_started.elapsed());
                    match receiver.recv_timeout(remaining.min(Duration::from_millis(100))) {
                        Ok(Ok(line)) => {
                            println!("{line}");
                            if line.contains(KEY_EVENT_MARKER) {
                                key_received = true;
                                break;
                            }
                        }
                        Ok(Err(error)) => {
                            eprintln!("Could not read QEMU serial output: {error}");
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Ok(Some(status)) = child.try_wait() {
                                eprintln!("QEMU exited before keyboard input was decoded: {status}");
                                break;
                            }
                        }
                    }
                }
            }
            Err(error) => eprintln!("Could not send a QMP keyboard event: {error}"),
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    let _ = fs::remove_file(&qmp_socket);

    if kernel_ready && keyboard_ready && timer_ready && key_received {
        println!("RustOS QEMU boot, PIT interrupt, and PS/2 key-input test: PASSED");
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "RustOS QEMU test incomplete (kernel: {}, PS/2: {}, timer IRQ: {}, decoded key: {}).",
            kernel_ready,
            keyboard_ready,
            timer_ready,
            key_received
        );
        ExitCode::FAILURE
    }
}

fn send_qmp_key(socket_path: &Path) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(2);

    let stream = loop {
        match UnixStream::connect(socket_path) {
            Ok(stream) => break stream,
            Err(error) if Instant::now() < deadline => {
                let _ = error;
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                return Err(format!("QMP socket connection failed: {error}"));
            }
        }
    };

    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|error| format!("QMP read timeout setup failed: {error}"))?;

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|error| format!("QMP stream clone failed: {error}"))?,
    );
    let mut writer = stream;

    let mut greeting = String::new();
    reader
        .read_line(&mut greeting)
        .map_err(|error| format!("QMP greeting read failed: {error}"))?;
    if !greeting.contains("\"QMP\"") {
        return Err(format!("Unexpected QMP greeting: {greeting}"));
    }

    writer
        .write_all(b"{\"execute\":\"qmp_capabilities\"}\r\n")
        .and_then(|_| writer.flush())
        .map_err(|error| format!("QMP capability command failed: {error}"))?;
    read_qmp_response(&mut reader)?;

    writer
        .write_all(
            b"{\"execute\":\"human-monitor-command\",\"arguments\":{\"command-line\":\"sendkey a\"}}\r\n",
        )
        .and_then(|_| writer.flush())
        .map_err(|error| format!("QMP sendkey command failed: {error}"))?;
    read_qmp_response(&mut reader)?;

    Ok(())
}

fn read_qmp_response(reader: &mut BufReader<UnixStream>) -> Result<(), String> {
    for _ in 0..16 {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|error| format!("QMP response read failed: {error}"))?;

        if line.contains("\"error\"") {
            return Err(format!("QMP returned an error: {line}"));
        }
        if line.contains("\"return\"") {
            return Ok(());
        }
    }

    Err("QMP did not return a response to the command.".to_string())
}
