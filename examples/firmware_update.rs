//! Normal firmware update from the command line (the same code as the Update firmware button).
//! WRITES TO THE BATTERY: run only with the owner's OK.
//!
//! Usage: `cargo run --example firmware_update -- COM7 <file.bin> [baud=9600] [address=1] [--in-bootloader]`

use solis_storage_tools::bootloader::{JobReporter, Repairer};
use solis_storage_tools::firmware_file;

struct StdoutReporter;

impl JobReporter for StdoutReporter {
    fn log(&self, text: &str) {
        println!("{text}");
    }

    fn progress(&self, percent: f64) {
        print!("\r{percent:5.1} %");
        if percent >= 100.0 {
            println!();
        }
    }
}

fn main() -> Result<(), String> {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    let is_in_bootloader = arguments.iter().any(|argument| argument == "--in-bootloader");
    arguments.retain(|argument| argument != "--in-bootloader");
    let port_name = arguments.first().ok_or("usage: firmware_update COM7 <file.bin> [baud] [address] [--in-bootloader]")?;
    let path = arguments.get(1).ok_or("missing file")?;
    let baud_rate: u32 = arguments.get(2).map_or(Ok(9600), |text| text.parse()).map_err(|_| "bad baud")?;
    let address: u8 = arguments.get(3).map_or(Ok(1), |text| text.parse()).map_err(|_| "bad address")?;
    let bytes = std::fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    let file_name = std::path::Path::new(path).file_name().map_or(path.clone(), |name| name.to_string_lossy().into_owned());
    let check = firmware_file::check_firmware_file(&file_name, &bytes, None);
    if !check.is_usable {
        return Err("file refused".into());
    }
    let model_code = check.model_code.clone().ok_or("no model code in the file name")?;
    println!("{file_name}: {:?}, sending {} of {} bytes, version {:?}", check.kind, check.image.len(), bytes.len(), check.version);
    let is_done = Repairer::new(&StdoutReporter, port_name.clone()).update(address, baud_rate, &model_code, &check.image, is_in_bootloader)?;
    println!("{}", if is_done { "UPDATE DONE" } else { "UPDATE FAILED" });
    Ok(())
}
