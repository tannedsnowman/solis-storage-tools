//! Tries the self-update against GitHub: `self_update_check <pretend current version> [exe to replace]`.
//! Only replace a COPY of the exe (e.g. in a temp folder).
use solis_storage_tools::self_update;

fn main() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let current_version = arguments.first().map_or("0.0.0", String::as_str);
    let check = self_update::check_for_update(current_version)?;
    println!("{check:?}");
    if let (Some(exe_path), Some(url)) = (arguments.get(1), check.download_url) {
        self_update::download_and_replace(std::path::Path::new(exe_path), &url)?;
        println!("replaced {exe_path}");
    }
    Ok(())
}
