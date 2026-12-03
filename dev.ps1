# Dev mode: the UI is served from ui/ on http://localhost:1420, so changing an HTML, JS or CSS
# file reloads the window by itself - no rebuild. Only the Rust side needs a rebuild (Ctrl+C,
# run this again). The release build is unchanged: `cargo build --release` still embeds ui/.
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

cargo build --example dev_server
$server = Start-Process -FilePath "target\debug\examples\dev_server.exe" -PassThru -NoNewWindow
try {
    # No custom-protocol feature = Tauri dev mode = the window loads devUrl instead of embedded files.
    cargo run --no-default-features
} finally {
    Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
}
