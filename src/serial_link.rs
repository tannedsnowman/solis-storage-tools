//! One serial port: open, send, read with a timeout. No Tauri types here.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use crate::pace_frame;

pub struct SerialLink {
    pub port_name: String,
    pub baud_rate: u32,
    port: Box<dyn serialport::SerialPort>,
}

impl SerialLink {
    pub fn open(port_name: &str, baud_rate: u32) -> Result<Self, String> {
        let port = serialport::new(port_name, baud_rate)
            .timeout(Duration::from_millis(20))
            .open()
            .map_err(|error| format!("cannot open {port_name}: {error}"))?;
        Ok(Self { port_name: port_name.to_string(), baud_rate, port })
    }

    pub fn set_baud_rate(&mut self, baud_rate: u32) -> Result<(), String> {
        self.port.set_baud_rate(baud_rate).map_err(|error| format!("set {} to {baud_rate} baud: {error}", self.port_name))?;
        self.baud_rate = baud_rate;
        Ok(())
    }

    pub fn clear_input(&mut self) {
        let _ = self.port.clear(serialport::ClearBuffer::Input);
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.port.write_all(bytes).map_err(|error| format!("write to {}: {error}", self.port_name))
    }

    /// Reads until `is_complete(buffer)` says yes or the timeout runs out; returns what arrived.
    pub fn read_until(&mut self, timeout: Duration, is_complete: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let deadline = Instant::now() + timeout;
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 256];
        while Instant::now() < deadline {
            if let Ok(count) = self.port.read(&mut chunk) {
                buffer.extend_from_slice(&chunk[..count]);
                if is_complete(&buffer) {
                    break;
                }
            }
        }
        buffer
    }

    /// Sends a `~` request and returns the raw bytes received plus the reply frame, if any.
    /// Our own request echoed back (RS485 adapters) is skipped.
    pub fn request_pace(&mut self, address: u8, cid2: u8, info: &[u8], timeout: Duration) -> (Vec<u8>, Option<Vec<u8>>) {
        let request = pace_frame::build_request(address, cid2, info);
        self.clear_input();
        if self.write_bytes(&request).is_err() {
            return (Vec::new(), None);
        }
        let skip_echo = |buffer: &[u8]| -> usize {
            if buffer.starts_with(&request) { request.len() } else { 0 }
        };
        let raw = self.read_until(timeout, |buffer| pace_frame::find_frame(&buffer[skip_echo(buffer)..]).is_some());
        let frame = pace_frame::find_frame(&raw[skip_echo(&raw)..]).map(<[u8]>::to_vec);
        (raw, frame)
    }

    /// Sends a binary handshake frame and returns the raw bytes received.
    pub fn request_handshake(&mut self, address: u8, command: u8, payload: &[u8], timeout: Duration) -> Vec<u8> {
        let request = pace_frame::build_handshake_frame(address, command, payload);
        self.clear_input();
        if self.write_bytes(&request).is_err() {
            return Vec::new();
        }
        self.read_until(timeout, |buffer| {
            let reply = buffer.strip_prefix(&request[..]).unwrap_or(buffer);
            pace_frame::parse_handshake_frame(reply).is_ok()
        })
    }
}
