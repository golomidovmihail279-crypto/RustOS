use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("RustOS development runner");
        println!("Usage: cargo run [-- --headless]");
        println!("Builds a Legacy BIOS image and starts it in QEMU.");
        println!("  --headless  Hide the QEMU display and use the serial console.");
        println!("The generated image is also copied to target/rustos-bios.img.");
        return ExitCode::SUCCESS;
    }

    let image = env!("RUSTOS_BIOS_IMAGE");
    let headless = args.iter().any(|arg| arg == "--headless");

    let mut command = Command::new("qemu-system-x86_64");
    command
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
        .arg("-no-reboot");

    if headless {
        command.arg("-display").arg("none");
    }

    let status = match command.status() {
        Ok(status) => status,
        Err(error) => {
            eprintln!("Could not start QEMU: {error}");
            eprintln!("Install qemu-system-x86_64 and run cargo run again.");
            return ExitCode::FAILURE;
        }
    };

    if status.success() {
        ExitCode::SUCCESS
    } else {
        eprintln!("QEMU exited with status: {status}");
        ExitCode::from(status.code().unwrap_or(1).clamp(1, 255) as u8)
    }
}
