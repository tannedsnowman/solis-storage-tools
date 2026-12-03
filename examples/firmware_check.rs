//! Runs the firmware file checks on real files. Reads files only; sends nothing.
//!
//! Usage: `cargo run --example firmware_check -- [--pack P16S100A-52488-1.70] <file.bin> [more files]`
//! With `--plain-copy <file.bin>` as the first file argument's partner, it also compares the unwrapped
//! OTA image with that plain file.

use solis_storage_tools::firmware_file;

fn main() -> Result<(), String> {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    let pack_model = match arguments.iter().position(|argument| argument == "--pack") {
        Some(index) => {
            let model = arguments.get(index + 1).cloned().ok_or("--pack needs a model")?;
            arguments.drain(index..=index + 1);
            Some(model)
        }
        None => None,
    };
    let plain_copy = match arguments.iter().position(|argument| argument == "--plain-copy") {
        Some(index) => {
            let path = arguments.get(index + 1).cloned().ok_or("--plain-copy needs a file")?;
            arguments.drain(index..=index + 1);
            Some(std::fs::read(&path).map_err(|error| format!("{path}: {error}"))?)
        }
        None => None,
    };
    for path in &arguments {
        let bytes = std::fs::read(path).map_err(|error| format!("{path}: {error}"))?;
        let file_name = std::path::Path::new(path).file_name().map_or(path.clone(), |name| name.to_string_lossy().into_owned());
        let check = firmware_file::check_firmware_file(&file_name, &bytes, pack_model.as_deref());
        println!("{file_name}: {} bytes, {:?}", bytes.len(), check.kind);
        for item in &check.items {
            println!("  [{}] {}: {}", if item.is_ok { "ok" } else { "NO" }, item.name, item.detail);
        }
        println!("  model {:?}, version {:?}, image {} bytes, SHA-256 {}", check.model_code, check.version, check.image_length, check.image_sha256);
        println!("  => {}", if check.is_usable { "USABLE" } else { "REFUSED" });
        if let Some(plain) = &plain_copy {
            println!("  unwrapped image equals the plain file: {}", check.image == *plain);
        }
    }
    Ok(())
}
