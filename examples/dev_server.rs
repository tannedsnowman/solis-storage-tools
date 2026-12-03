//! A tiny static file server for `ui/`, so the interface can be worked on without rebuilding.
//!
//!     cargo run --example dev_server      (one terminal)
//!     cargo run --no-default-features     (the app, in dev mode)
//!
//! Or just `.\dev.ps1`, which starts both.
//!
//! It serves `ui/` on <http://localhost:1420> (the `devUrl` in tauri.conf.json) and adds a small
//! live-reload script to index.html: save a UI file and the window reloads by itself. Dropping
//! the `custom-protocol` feature is what puts Tauri in dev mode; the release build still embeds
//! `ui/` and never talks to this server. Standard library only.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const ADDRESS: &str = "127.0.0.1:1420";
const UI_FOLDER: &str = "ui";
const LIVE_RELOAD_PATH: &str = "/__live_reload.js";
const VERSION_PATH: &str = "/__version";

/// Asks the server for the newest change time every 400 ms and reloads when it moves.
const LIVE_RELOAD_SCRIPT: &str = r#"(async () => {
  const readVersion = async () => (await fetch("/__version", { cache: "no-store" })).text();
  let lastVersion = await readVersion();
  setInterval(async () => {
    try {
      const version = await readVersion();
      if (version !== lastVersion) location.reload();
    } catch (error) {
      // The server is restarting: try again on the next tick.
    }
  }, 400);
})();
"#;

fn main() {
    let ui_folder = PathBuf::from(UI_FOLDER);
    if !ui_folder.is_dir() {
        eprintln!("no {UI_FOLDER} folder here: run this from the project root");
        std::process::exit(1);
    }
    let listener = match TcpListener::bind(ADDRESS) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("cannot listen on {ADDRESS} ({error}): is a dev server already running?");
            std::process::exit(1);
        }
    };
    println!("UI dev server: http://{ADDRESS} serving {UI_FOLDER}/ (live reload on). Ctrl+C to stop.");
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || {
            let _ = answer_one_request(stream);
        });
    }
}

/// The newest "last modified" of any file in `ui/`, in milliseconds. The live-reload script
/// watches this number.
fn newest_change_millis() -> u128 {
    let Ok(entries) = std::fs::read_dir(UI_FOLDER) else { return 0 };
    entries
        .flatten()
        .filter_map(|entry| entry.metadata().ok()?.modified().ok())
        .filter_map(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|since_epoch| since_epoch.as_millis())
        .max()
        .unwrap_or(0)
}

fn content_type_of(path: &Path) -> &'static str {
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        _ => "application/octet-stream",
    }
}

/// The file in `ui/` this request asks for, or `None` when the path tries to leave the folder.
fn file_for_request(request_path: &str) -> Option<PathBuf> {
    let name = request_path.split('?').next().unwrap_or("").trim_start_matches('/');
    let name = if name.is_empty() { "index.html" } else { name };
    if name.contains("..") || name.contains('/') || name.contains('\\') {
        return None;
    }
    Some(PathBuf::from(UI_FOLDER).join(name))
}

fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn answer_one_request(mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // Read past the headers so the client does not see a reset.
    let mut header_line = String::new();
    while reader.read_line(&mut header_line)? > 2 {
        header_line.clear();
    }
    let request_path = request_line.split_whitespace().nth(1).unwrap_or("/").to_string();

    if request_path.starts_with(VERSION_PATH) {
        return write_response(&mut stream, "200 OK", "text/plain", newest_change_millis().to_string().as_bytes());
    }
    if request_path.starts_with(LIVE_RELOAD_PATH) {
        return write_response(&mut stream, "200 OK", "text/javascript; charset=utf-8", LIVE_RELOAD_SCRIPT.as_bytes());
    }
    let Some(path) = file_for_request(&request_path) else {
        return write_response(&mut stream, "403 Forbidden", "text/plain", b"outside the ui folder");
    };
    let Ok(body) = std::fs::read(&path) else {
        return write_response(&mut stream, "404 Not Found", "text/plain", format!("no {}", path.display()).as_bytes());
    };
    // index.html gets the live-reload script; everything else is served as it is on disk.
    if path.extension().and_then(|extension| extension.to_str()) == Some("html") {
        let text = String::from_utf8_lossy(&body);
        let script_tag = format!("<script src=\"{LIVE_RELOAD_PATH}\"></script>\n</body>");
        let with_reload = text.replace("</body>", &script_tag);
        return write_response(&mut stream, "200 OK", content_type_of(&path), with_reload.as_bytes());
    }
    write_response(&mut stream, "200 OK", content_type_of(&path), &body)
}
