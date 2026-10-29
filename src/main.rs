//! PACE BMS repair: Tauri commands and events only. The protocol code is in the library.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use pace_bms_repair::bootloader::{JobReporter, Repairer};
use tauri::{AppHandle, Emitter};

/// Sends job output to the UI as `log` and `progress` events.
struct EventReporter {
    app: AppHandle,
}

impl JobReporter for EventReporter {
    fn log(&self, text: &str) {
        let _ = self.app.emit("log", text.to_string());
    }

    fn progress(&self, percent: f64) {
        let _ = self.app.emit("progress", percent);
    }
}

#[derive(serde::Serialize)]
struct PortInfo {
    name: String,
    description: String,
}

#[tauri::command]
fn list_ports() -> Vec<PortInfo> {
    serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .map(|port| {
            let description = match port.port_type {
                serialport::SerialPortType::UsbPort(usb) => usb.product.unwrap_or_else(|| "USB serial".into()),
                serialport::SerialPortType::BluetoothPort => "Bluetooth".into(),
                _ => String::new(),
            };
            PortInfo { name: port.port_name, description }
        })
        .collect()
}

#[tauri::command]
async fn repair(app: AppHandle, port_name: String, image: Vec<u8>) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let reporter = EventReporter { app };
        reporter.log(&format!("File: {} bytes", image.len()));
        Repairer::new(&reporter, port_name).run(&image)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![list_ports, repair])
        .run(tauri::generate_context!())
        .expect("failed to start");
}
