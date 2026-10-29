//! PACE BMS repair: re-flash the app through the PACE bootloader (RS232).
//!
//! Frames: AA 55 CMD LEN DATA XOR. 0x61 handshake, 0x62 length, 0x63 data, 0x64 finish.
//! If the first data block fails with status 2 (flash write error), it runs the
//! same "unstick" routine that fixed the bricked battery on 2026-10-29 (handshakes
//! at the wrong baud rates, then every unknown command once), then tries again.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{Read, Write};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

const BAUD_RATES: [u32; 3] = [57600, 19200, 9600];
const KNOWN_COMMANDS: [u8; 7] = [0x61, 0x62, 0x63, 0x64, 0x66, 0x67, 0x68];
const BLOCK_SIZE: usize = 128;
const UPLOAD_ATTEMPTS: u32 = 3;

fn status_text(status: Option<u8>) -> String {
    match status {
        None => "no reply".into(),
        Some(0) => "OK".into(),
        Some(1) => "checksum error".into(),
        Some(2) => "flash write error".into(),
        Some(3) => "flash address error".into(),
        Some(4) => "upgrade failed".into(),
        Some(5) => "unknown command".into(),
        Some(8) => "parallel address conflict".into(),
        Some(9) => "bin file error".into(),
        Some(other) => format!("status {other}"),
    }
}

fn build_frame(command: u8, data: &[u8]) -> Vec<u8> {
    let mut frame = vec![0xAA, 0x55, command, data.len() as u8];
    frame.extend_from_slice(data);
    let checksum = frame.iter().fold(0u8, |accumulator, byte| accumulator ^ byte);
    frame.push(checksum);
    frame
}

struct Repairer {
    app: AppHandle,
    port_name: String,
    port: Option<Box<dyn serialport::SerialPort>>,
}

impl Repairer {
    fn log(&self, text: &str) {
        let _ = self.app.emit("log", text.to_string());
    }

    fn progress(&self, percent: f64) {
        let _ = self.app.emit("progress", percent);
    }

    fn open_at(&mut self, baud_rate: u32) -> Result<(), String> {
        self.port = None;
        let port = serialport::new(&self.port_name, baud_rate)
            .timeout(Duration::from_millis(20))
            .open()
            .map_err(|error| format!("cannot open {}: {error}", self.port_name))?;
        self.port = Some(port);
        Ok(())
    }

    /// Sends one frame and returns the reply status (last data byte; no data = OK).
    fn send(&mut self, command: u8, data: &[u8], timeout: Duration, tries: u32) -> Option<u8> {
        let port = self.port.as_mut()?;
        for _ in 0..tries {
            let _ = port.clear(serialport::ClearBuffer::Input);
            if port.write_all(&build_frame(command, data)).is_err() {
                return None;
            }
            let deadline = Instant::now() + timeout;
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 64];
            while Instant::now() < deadline {
                if let Ok(count) = port.read(&mut chunk) {
                    buffer.extend_from_slice(&chunk[..count]);
                }
                if let Some(start) = buffer.windows(2).position(|pair| pair == [0xAA, 0x55]) {
                    if buffer.len() >= start + 4 {
                        let length = buffer[start + 3] as usize;
                        if buffer.len() >= start + 5 + length {
                            return Some(if length == 0 { 0 } else { buffer[start + 3 + length] });
                        }
                    }
                }
            }
        }
        None
    }

    fn find_bootloader(&mut self) -> Result<Option<u32>, String> {
        for baud_rate in BAUD_RATES {
            self.open_at(baud_rate)?;
            if self.send(0x61, &[], Duration::from_secs(2), 1).is_some() {
                self.log(&format!("Bootloader answered at {baud_rate} baud."));
                return Ok(Some(baud_rate));
            }
            self.log(&format!("No answer at {baud_rate} baud."));
        }
        Ok(None)
    }

    fn unstick(&mut self, baud_rate: u32) -> Result<(), String> {
        self.log("Running the unstick routine (about 3 minutes)...");
        for wrong_baud_rate in &BAUD_RATES[1..] {
            self.open_at(*wrong_baud_rate)?;
            self.send(0x61, &[], Duration::from_secs(2), 1);
        }
        self.open_at(baud_rate)?;
        let commands: Vec<u8> = (0..=255u8).filter(|command| !KNOWN_COMMANDS.contains(command)).collect();
        for (index, command) in commands.iter().enumerate() {
            let status = self.send(*command, &[], Duration::from_millis(600), 1);
            if status.is_some() && status != Some(5) {
                self.log(&format!("  command {command:02X} answered {}", status_text(status)));
            }
            if self.send(0x61, &[], Duration::from_millis(600), 1).is_none() {
                self.log(&format!("  bootloader went quiet after command {command:02X}; waiting..."));
                std::thread::sleep(Duration::from_secs(3));
            }
            self.progress(100.0 * (index + 1) as f64 / commands.len() as f64);
        }
        Ok(())
    }

    fn upload(&mut self, image: &[u8]) -> Result<(), String> {
        let status = self.send(0x62, &(image.len() as u32).to_be_bytes(), Duration::from_secs(5), 3);
        if status != Some(0) {
            return Err(format!("length rejected: {}", status_text(status)));
        }
        for offset in (0..image.len()).step_by(BLOCK_SIZE) {
            let block = &image[offset..(offset + BLOCK_SIZE).min(image.len())];
            let mut data = (offset as u32).to_be_bytes().to_vec();
            data.extend_from_slice(block);
            let timeout = Duration::from_secs(if offset == 0 { 15 } else { 20 });
            let status = self.send(0x63, &data, timeout, 2);
            if status != Some(0) {
                self.send(0x64, &[], Duration::from_secs(5), 1);
                return Err(format!("block at {offset:#x}: {}", status_text(status)));
            }
            self.progress(100.0 * (offset + block.len()) as f64 / image.len() as f64);
            std::thread::sleep(Duration::from_millis(5));
        }
        let status = self.send(0x64, &[], Duration::from_secs(5), 3);
        if status != Some(0) {
            return Err(format!("finish: {}", status_text(status)));
        }
        Ok(())
    }

    fn run(&mut self, image: &[u8]) -> Result<bool, String> {
        let Some(baud_rate) = self.find_bootloader()? else {
            self.log("FAILED: no bootloader. Check the cable and COM port, power-cycle the battery, try again.");
            return Ok(false);
        };
        for attempt in 1..=UPLOAD_ATTEMPTS {
            self.log(&format!("Upload attempt {attempt}..."));
            match self.upload(image) {
                Ok(()) => {
                    self.log("DONE: app written. Power-cycle the battery, then import its settings with PbmsTools.");
                    return Ok(true);
                }
                Err(error) => self.log(&format!("Upload failed: {error}")),
            }
            if attempt < UPLOAD_ATTEMPTS {
                self.unstick(baud_rate)?;
            }
        }
        self.log("FAILED after 3 attempts. Power the battery off for a minute, then try again.");
        Ok(false)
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
        let mut repairer = Repairer { app, port_name, port: None };
        repairer.log(&format!("File: {} bytes", image.len()));
        repairer.run(&image)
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
