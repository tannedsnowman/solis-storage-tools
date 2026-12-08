//! Self-update from GitHub releases. The app is one portable exe: an update replaces that same
//! exe in place (no installer), so there is never a second copy installed.
//!
//! Download goes through Windows PowerShell, so the exe needs no HTTP/TLS crates.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

pub const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/tannedsnowman/solis-storage-tools/releases/latest";
/// The release asset that is the app.
pub const APP_ASSET_NAME: &str = "SolisStorageTools.exe";
/// A real build is ~3.7 MB; anything far smaller is an error page, not the app.
const SMALLEST_PLAUSIBLE_EXE_BYTES: u64 = 1_000_000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UpdateCheck {
    pub current_version: String,
    pub latest_version: String,
    pub is_update_available: bool,
    pub download_url: Option<String>,
}

/// "v0.1.2" or "0.1.2" -> [0, 1, 2]. None if it is not plain numbers.
pub fn parse_version(text: &str) -> Option<Vec<u32>> {
    text.trim().trim_start_matches(['v', 'V']).split('.').map(|part| part.parse().ok()).collect()
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

/// Reads tag_name and the app asset's download URL from the GitHub "latest release" JSON.
pub fn parse_latest_release(json: &str, current_version: &str) -> Result<UpdateCheck, String> {
    let release: serde_json::Value = serde_json::from_str(json).map_err(|error| format!("bad release info: {error}"))?;
    let latest_version = release["tag_name"].as_str().ok_or("release has no tag")?.trim_start_matches('v').to_string();
    let download_url = release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|asset| asset["name"].as_str() == Some(APP_ASSET_NAME))
        .and_then(|asset| asset["browser_download_url"].as_str())
        .map(str::to_string);
    Ok(UpdateCheck {
        is_update_available: download_url.is_some() && is_newer_version(&latest_version, current_version),
        current_version: current_version.to_string(),
        latest_version,
        download_url,
    })
}

fn run_powershell(script: &str) -> Result<String, String> {
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("cannot start PowerShell: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// Puts a value in single quotes for PowerShell.
fn quote_for_powershell(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

const POWERSHELL_TLS: &str = "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; $ProgressPreference = 'SilentlyContinue'; ";

pub fn check_for_update(current_version: &str) -> Result<UpdateCheck, String> {
    let script = format!(
        "{POWERSHELL_TLS}(Invoke-WebRequest -UseBasicParsing -Headers @{{'User-Agent'='solis-storage-tools'}} -Uri {}).Content",
        quote_for_powershell(LATEST_RELEASE_URL)
    );
    parse_latest_release(&run_powershell(&script).map_err(|problem| format!("update check failed: {problem}"))?, current_version)
}

/// Where the previous exe is parked during an update; deleted at the next start.
pub fn old_exe_path(exe_path: &Path) -> PathBuf {
    exe_path.with_extension("exe.old")
}

fn download_path(exe_path: &Path) -> PathBuf {
    exe_path.with_extension("exe.download")
}

/// Checks that a downloaded file looks like a Windows exe of a plausible size.
pub fn check_downloaded_exe(path: &Path) -> Result<(), String> {
    let size = std::fs::metadata(path).map_err(|error| format!("download missing: {error}"))?.len();
    let mut start = [0u8; 2];
    use std::io::Read;
    std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut start)).map_err(|error| error.to_string())?;
    if &start != b"MZ" || size < SMALLEST_PLAUSIBLE_EXE_BYTES {
        return Err(format!("download is not the app ({size} bytes)"));
    }
    Ok(())
}

/// Downloads the new exe next to the running one, then swaps them: running exe -> .old,
/// new -> the same name. Windows allows renaming a running exe. Puts the old one back on failure.
pub fn download_and_replace(exe_path: &Path, download_url: &str) -> Result<(), String> {
    let new_path = download_path(exe_path);
    let script = format!(
        "{POWERSHELL_TLS}Invoke-WebRequest -UseBasicParsing -Uri {} -OutFile {}",
        quote_for_powershell(download_url),
        quote_for_powershell(&new_path.display().to_string())
    );
    run_powershell(&script).map_err(|problem| format!("download failed: {problem}"))?;
    if let Err(problem) = check_downloaded_exe(&new_path) {
        let _ = std::fs::remove_file(&new_path);
        return Err(problem);
    }
    let old_path = old_exe_path(exe_path);
    let _ = std::fs::remove_file(&old_path);
    std::fs::rename(exe_path, &old_path)
        .map_err(|error| format!("cannot replace the app in {} ({error}); move it to a folder you can write to", exe_path.display()))?;
    if let Err(error) = std::fs::rename(&new_path, exe_path) {
        let _ = std::fs::rename(&old_path, exe_path);
        return Err(format!("cannot put the new version in place: {error}"));
    }
    Ok(())
}

/// Deletes the exe left by the last update. The old process may still be closing, so it retries.
pub fn remove_old_exe(exe_path: &Path) {
    let old_path = old_exe_path(exe_path);
    for _ in 0..20 {
        if !old_path.exists() || std::fs::remove_file(&old_path).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer_version("v0.1.2", "0.1.1"));
        assert!(is_newer_version("0.2.0", "0.1.9"));
        assert!(is_newer_version("0.1.10", "0.1.9"));
        assert!(!is_newer_version("v0.1.1", "0.1.1"));
        assert!(!is_newer_version("0.1.0", "0.1.1"));
        assert!(!is_newer_version("beta", "0.1.1"));
    }

    #[test]
    fn reads_the_github_release_json() {
        let json = r#"{"tag_name":"v0.1.2","assets":[
            {"name":"Solis-Storage-Tools-SOP.pdf","browser_download_url":"https://x/sop.pdf"},
            {"name":"SolisStorageTools.exe","browser_download_url":"https://x/app.exe"}]}"#;
        let check = parse_latest_release(json, "0.1.1").unwrap();
        assert_eq!(check.latest_version, "0.1.2");
        assert!(check.is_update_available);
        assert_eq!(check.download_url.as_deref(), Some("https://x/app.exe"));
    }

    #[test]
    fn no_update_without_the_exe_asset() {
        let json = r#"{"tag_name":"v9.0.0","assets":[]}"#;
        assert!(!parse_latest_release(json, "0.1.1").unwrap().is_update_available);
    }

    #[test]
    fn rejects_a_download_that_is_not_an_exe() {
        let path = std::env::temp_dir().join("solis-update-test.exe.download");
        std::fs::write(&path, b"<html>not found</html>").unwrap();
        assert!(check_downloaded_exe(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
