use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("RustOS development runner");
        println!("Usage: cargo run [-- --help]");
        println!("Builds the Legacy BIOS image and starts it in QEMU.");
        return ExitCode::SUCCESS;
    }

    let image = env!("RUSTOS_BIOS_IMAGE");

    let status = Command::new("qemu-system-x86_64")
        .arg("-machine")
        .arg("pc")
        .arg("-m")
        .arg("512M")
        .arg("-drive")
        .arg(format!("format=raw,file={image}"))
        .arg("-serial")
        .arg("stdio")
        .arg("-monitor")
        .arg("none")
        .arg("-no-reboot")
        .status();

    match status {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!("QEMU exited with status: {status}");
            ExitCode::from(status.code().unwrap_or(1).clamp(1, 255) as u8)
        }
        Err(error) => {
            eprintln!("Could not start QEMU: {error}");
            eprintln!("Install qemu-system-x86_64 and run cargo run again.");
            ExitCode::FAILURE
        }
    }
}
