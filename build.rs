use std::path::PathBuf;

fn main() {
    let out_dir = PathBuf::from(
        std::env::var_os("OUT_DIR").expect("Cargo did not provide OUT_DIR"),
    );

    let kernel_path = PathBuf::from(
        std::env::var_os("CARGO_BIN_FILE_KERNEL_kernel")
            .expect("Cargo did not provide the kernel artifact"),
    );

    let bios_image = out_dir.join("rustos-bios.img");

    bootloader::BiosBoot::new(&kernel_path)
        .create_disk_image(&bios_image)
        .unwrap_or_else(|error| {
            panic!("failed to create RustOS BIOS image: {error}");
        });

    println!(
        "cargo:rustc-env=RUSTOS_BIOS_IMAGE={}",
        bios_image.display()
    );
}
