//! PACE bootloader (RS232): the normal firmware update, the automatic recovery, and a console
//! for trying commands by hand on a stuck bootloader.
//!
//! Frames: AA 55 CMD LEN DATA XOR. 0x61 handshake, 0x62 length, 0x63 data, 0x64 finish.
//! - Update: the running app gets the jump frame (`~25 ADR 46 FF … 50 00 <model>`), restarts into
//!   the bootloader, and the image is uploaded. No unstick routine: that is for recovery.
//! - Recovery: if the first data block fails with status 2 (flash write error), it runs the
//!   "unstick" routine that fixed the bricked battery on 2026-10-29 (handshakes at the wrong baud
//!   rates, then every unknown command once), then tries again.
//! - Console: send any command (or raw bytes) and see the reply, or sweep a range of commands.

use std::time::{Duration, Instant};

use crate::pace_frame;
use crate::serial_link::SerialLink;

pub const BAUD_RATES: [u32; 3] = [57600, 19200, 9600];
pub const KNOWN_COMMANDS: [u8; 7] = [0x61, 0x62, 0x63, 0x64, 0x66, 0x67, 0x68];
pub const BLOCK_SIZE: usize = 128;
const UPLOAD_ATTEMPTS: u32 = 3;
/// The jump frame's CID2, and the INFO type byte for a "P" app file.
const JUMP_CID2: u8 = 0xFF;
const JUMP_TYPE_P: u8 = 0x50;
/// PACE sends this many 0xFF bytes after the jump frame (sync/flush) before the bootloader frames.
pub const FLUSH_BYTE_COUNT: usize = 140;
const JUMP_REPLY_TIMEOUT: Duration = Duration::from_secs(3);
/// Time for the app to reset into the bootloader after the jump.
const BOOTLOADER_START_TIME: Duration = Duration::from_millis(1000);

/// Where a long job sends its log lines and progress (the UI, or stdout in tools).
pub trait JobReporter {
    fn log(&self, text: &str);
    fn progress(&self, percent: f64);
}

pub fn status_text(status: Option<u8>) -> String {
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

pub fn build_frame(command: u8, data: &[u8]) -> Vec<u8> {
    let mut frame = vec![0xAA, 0x55, command, data.len() as u8];
    frame.extend_from_slice(data);
    let checksum = frame.iter().fold(0u8, |accumulator, byte| accumulator ^ byte);
    frame.push(checksum);
    frame
}

/// Returns the reply status if `buffer` holds a complete `AA 55` frame (last data byte; no data = OK).
pub fn reply_status(buffer: &[u8]) -> Option<u8> {
    let start = buffer.windows(2).position(|pair| pair == [0xAA, 0x55])?;
    let length = *buffer.get(start + 3)? as usize;
    if buffer.len() < start + 5 + length {
        return None;
    }
    Some(if length == 0 { 0 } else { buffer[start + 3 + length] })
}

/// One complete `AA 55` frame found in a buffer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BootloaderReply {
    pub command: u8,
    pub data: Vec<u8>,
    pub is_checksum_ok: bool,
}

/// Finds the first complete `AA 55 CMD LEN DATA XOR` frame in `buffer`.
pub fn find_reply_frame(buffer: &[u8]) -> Option<BootloaderReply> {
    let start = buffer.windows(2).position(|pair| pair == [0xAA, 0x55])?;
    let length = *buffer.get(start + 3)? as usize;
    let frame = buffer.get(start..start + 5 + length)?;
    let checksum = frame[..frame.len() - 1].iter().fold(0u8, |accumulator, byte| accumulator ^ byte);
    Some(BootloaderReply {
        command: frame[2],
        data: frame[4..4 + length].to_vec(),
        is_checksum_ok: checksum == frame[frame.len() - 1],
    })
}

/// The 10 characters the jump frame carries for the app's model check: `21939V400-` from
/// `P21939V400-52488` (characters 2–11 of the PACE file name).
pub fn jump_model_characters(model_code: &str) -> Option<&str> {
    model_code.get(1..11).filter(|characters| characters.len() == 10)
}

/// The jump frame for a "P" app file: `~25 ADR 46 FF LENGTH 50 00 <10 model characters as hex> CHKSUM\r`.
pub fn build_jump_request(address: u8, model_characters: &str) -> Vec<u8> {
    pace_frame::build_request(address, JUMP_CID2, &build_jump_info(model_characters))
}

/// The jump INFO for a "P" app file: `50 00 <10 model characters>` (options 00).
pub fn build_jump_info(model_characters: &str) -> Vec<u8> {
    let mut info = vec![JUMP_TYPE_P, 0x00];
    info.extend_from_slice(model_characters.as_bytes());
    info
}

/// The 0x63 data for one block: offset (u32 big-endian) then up to 128 image bytes.
pub fn build_block_data(image: &[u8], offset: usize) -> Vec<u8> {
    let end = (offset + BLOCK_SIZE).min(image.len());
    let mut data = (offset as u32).to_be_bytes().to_vec();
    data.extend_from_slice(&image[offset.min(end)..end]);
    data
}

pub struct Repairer<'a> {
    reporter: &'a dyn JobReporter,
    port_name: String,
    link: Option<SerialLink>,
}

impl<'a> Repairer<'a> {
    pub fn new(reporter: &'a dyn JobReporter, port_name: String) -> Self {
        Self { reporter, port_name, link: None }
    }

    fn log(&self, text: &str) {
        self.reporter.log(text);
    }

    fn open_at(&mut self, baud_rate: u32) -> Result<(), String> {
        self.link = None;
        self.link = Some(SerialLink::open(&self.port_name, baud_rate)?);
        Ok(())
    }

    /// Sends one frame and returns the reply status (last data byte; no data = OK).
    fn send(&mut self, command: u8, data: &[u8], timeout: Duration, tries: u32) -> Option<u8> {
        let link = self.link.as_mut()?;
        for _ in 0..tries {
            link.clear_input();
            if link.write_bytes(&build_frame(command, data)).is_err() {
                return None;
            }
            let buffer = link.read_until(timeout, |buffer| reply_status(buffer).is_some());
            if let Some(status) = reply_status(&buffer) {
                return Some(status);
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
            self.reporter.progress(100.0 * (index + 1) as f64 / commands.len() as f64);
        }
        Ok(())
    }

    fn upload(&mut self, image: &[u8]) -> Result<(), String> {
        let status = self.send(0x62, &(image.len() as u32).to_be_bytes(), Duration::from_secs(5), 3);
        if status != Some(0) {
            return Err(format!("length rejected: {}", status_text(status)));
        }
        for offset in (0..image.len()).step_by(BLOCK_SIZE) {
            let data = build_block_data(image, offset);
            let timeout = Duration::from_secs(if offset == 0 { 15 } else { 20 });
            let status = self.send(0x63, &data, timeout, 2);
            if status != Some(0) {
                self.send(0x64, &[], Duration::from_secs(5), 1);
                return Err(format!("block at {offset:#x}: {}", status_text(status)));
            }
            self.reporter.progress(100.0 * (offset + data.len() - 4) as f64 / image.len() as f64);
            std::thread::sleep(Duration::from_millis(5));
        }
        let status = self.send(0x64, &[], Duration::from_secs(5), 3);
        if status != Some(0) {
            return Err(format!("finish: {}", status_text(status)));
        }
        Ok(())
    }

    /// Up to 3 uploads, re-handshaking between them. `is_recovery` adds the unstick routine.
    fn upload_with_retries(&mut self, image: &[u8], baud_rate: u32, is_recovery: bool) -> Result<bool, String> {
        for attempt in 1..=UPLOAD_ATTEMPTS {
            self.log(&format!("Upload attempt {attempt}..."));
            match self.upload(image) {
                Ok(()) => return Ok(true),
                Err(error) => self.log(&format!("Upload failed: {error}")),
            }
            if attempt < UPLOAD_ATTEMPTS {
                if is_recovery {
                    self.unstick(baud_rate)?;
                } else {
                    self.open_at(baud_rate)?;
                    self.send(0x61, &[], Duration::from_secs(2), 2);
                }
            }
        }
        Ok(false)
    }

    /// Normal update of a running pack: jump frame at the app's baud rate, 140 × 0xFF, then the
    /// upload. Stops if the app does not answer the jump with RTN 0 (RTN 9 = wrong model).
    /// `is_in_bootloader`: the scanner already saw the bootloader, so skip the jump.
    pub fn update(&mut self, address: u8, app_baud_rate: u32, model_code: &str, image: &[u8], is_in_bootloader: bool) -> Result<bool, String> {
        if !is_in_bootloader {
            let model_characters = jump_model_characters(model_code).ok_or_else(|| format!("bad model code {model_code}"))?;
            self.open_at(app_baud_rate)?;
            self.log(&format!("Asking the app to restart into the bootloader (model {model_characters}) at {app_baud_rate} baud..."));
            let (_, frame) = self.link.as_mut().ok_or("port not open")?.request_pace(address, JUMP_CID2, &build_jump_info(model_characters), JUMP_REPLY_TIMEOUT);
            // The 1.70 app resets straight into the bootloader without replying (seen on COM7,
            // 2026-10-29); then the bootloader answering 0x61 below is the proof the jump worked.
            if let Some(frame) = frame {
                let reply = pace_frame::parse_reply(&frame).map_err(|error| format!("bad jump reply: {error}"))?;
                if reply.return_code == 9 {
                    self.log("FAILED: the pack says this file is for another model (RTN 9). Nothing was changed.");
                    return Ok(false);
                }
                if reply.return_code != 0 {
                    self.log(&format!("FAILED: the app refused the jump: {}. Nothing was changed.", pace_frame::return_code_text(reply.return_code)));
                    return Ok(false);
                }
                self.log("The app accepted the jump.");
            } else {
                self.log("No reply to the jump (the app resets without one); checking for the bootloader...");
            }
            self.link.as_mut().ok_or("port not open")?.write_bytes(&[0xFF; FLUSH_BYTE_COUNT])?;
            self.log("Waiting for the bootloader...");
            std::thread::sleep(BOOTLOADER_START_TIME);
        }
        let Some(baud_rate) = self.find_bootloader()? else {
            self.log(if is_in_bootloader {
                "FAILED: the bootloader did not answer. Power-cycle the battery, then use Recovery."
            } else {
                "FAILED: no bootloader after the jump; the app is probably still running and nothing was changed. Reconnect to check."
            });
            return Ok(false);
        };
        if self.upload_with_retries(image, baud_rate, false)? {
            self.log("DONE: firmware updated. The pack restarts; reconnect to check the version.");
            return Ok(true);
        }
        self.log("FAILED: the upload did not finish. The pack is waiting in the bootloader: use Recovery with the same file.");
        Ok(false)
    }

    /// Recovery of a pack stuck in the bootloader, with the unstick routine between attempts.
    pub fn recover(&mut self, image: &[u8]) -> Result<bool, String> {
        let Some(baud_rate) = self.find_bootloader()? else {
            self.log("FAILED: no bootloader. Check the cable and COM port, power-cycle the battery, try again.");
            return Ok(false);
        };
        if self.upload_with_retries(image, baud_rate, true)? {
            self.log("DONE: app written. Power-cycle the battery, then import its settings.");
            return Ok(true);
        }
        self.log("FAILED after 3 attempts. Power the battery off for a minute, then try again.");
        Ok(false)
    }
}

/// What the console sent and what came back.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ConsoleExchange {
    pub sent: Vec<u8>,
    pub received: Vec<u8>,
    /// The first `AA 55` frame in what came back, if any.
    pub reply: Option<BootloaderReply>,
    pub elapsed_ms: u64,
}

impl ConsoleExchange {
    /// One log line: `61 ← AA 55 61 00 9E (OK, 12 ms)`.
    pub fn describe(&self) -> String {
        let sent = hex_with_spaces(&self.sent, 24);
        let received = if self.received.is_empty() { "nothing".to_string() } else { hex_with_spaces(&self.received, 64) };
        let meaning = match &self.reply {
            None if self.received.is_empty() => "no reply".to_string(),
            None => "not a bootloader frame".to_string(),
            Some(reply) => {
                let status = if reply.data.is_empty() { Some(0) } else { reply.data.last().copied() };
                let checksum = if reply.is_checksum_ok { "" } else { ", BAD XOR" };
                format!("cmd {:02X}, {}{checksum}", reply.command, status_text(status))
            }
        };
        format!("→ {sent}  ← {received}  ({meaning}, {} ms)", self.elapsed_ms)
    }
}

pub fn hex_with_spaces(bytes: &[u8], maximum_bytes: usize) -> String {
    let text: Vec<String> = bytes.iter().take(maximum_bytes).map(|byte| format!("{byte:02X}")).collect();
    let more = if bytes.len() > maximum_bytes { format!(" …(+{} bytes)", bytes.len() - maximum_bytes) } else { String::new() };
    text.join(" ") + &more
}

/// Parses hex like `AA 55 61`, `aa5561` or `AA,55`; spaces and commas are ignored.
pub fn parse_hex_bytes(text: &str) -> Result<Vec<u8>, String> {
    let digits: String = text.chars().filter(|character| !character.is_whitespace() && *character != ',').collect();
    let digits = digits.strip_prefix("0x").unwrap_or(&digits);
    if digits.len() % 2 != 0 {
        return Err("odd number of hex digits".into());
    }
    pace_frame::hex_to_bytes(digits)
}

/// Settings for a sweep through a range of commands.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SweepPlan {
    pub first_command: u8,
    pub last_command: u8,
    pub data: Vec<u8>,
    pub is_known_skipped: bool,
    pub is_handshake_between: bool,
    pub timeout_ms: u64,
}

/// An open port for sending bootloader commands by hand.
pub struct BootloaderConsole {
    pub link: SerialLink,
}

impl BootloaderConsole {
    pub fn open(port_name: &str, baud_rate: u32) -> Result<Self, String> {
        Ok(Self { link: SerialLink::open(port_name, baud_rate)? })
    }

    /// Sends raw bytes and collects the reply until an `AA 55` or `~…\r` frame is complete or the timeout ends.
    pub fn send_raw(&mut self, bytes: &[u8], timeout: Duration) -> Result<ConsoleExchange, String> {
        self.link.clear_input();
        let started = Instant::now();
        self.link.write_bytes(bytes)?;
        let received = self.link.read_until(timeout, |buffer| find_reply_frame(buffer).is_some() || pace_frame::find_frame(buffer).is_some());
        Ok(ConsoleExchange {
            sent: bytes.to_vec(),
            reply: find_reply_frame(&received),
            received,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    pub fn send_command(&mut self, command: u8, data: &[u8], timeout: Duration) -> Result<ConsoleExchange, String> {
        self.send_raw(&build_frame(command, data), timeout)
    }

    /// Sends each command in the plan once (and a 0x61 after each, if asked), logging every reply.
    /// Stops early when `is_cancelled` says so.
    pub fn sweep(&mut self, plan: &SweepPlan, reporter: &dyn JobReporter, is_cancelled: &dyn Fn() -> bool) -> Result<(), String> {
        let timeout = Duration::from_millis(plan.timeout_ms);
        let commands: Vec<u8> = (plan.first_command..=plan.last_command)
            .filter(|command| !(plan.is_known_skipped && KNOWN_COMMANDS.contains(command)))
            .collect();
        for (index, command) in commands.iter().enumerate() {
            if is_cancelled() {
                reporter.log("Sweep stopped.");
                return Ok(());
            }
            let exchange = self.send_command(*command, &plan.data, timeout)?;
            reporter.log(&format!("{command:02X} {}", exchange.describe()));
            if plan.is_handshake_between {
                let handshake = self.send_command(0x61, &[], timeout)?;
                if handshake.reply.is_none() {
                    reporter.log(&format!("   61 after {command:02X}: no reply (bootloader quiet)"));
                }
            }
            reporter.progress(100.0 * (index + 1) as f64 / commands.len() as f64);
        }
        reporter.log("Sweep finished.");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_handshake_frame() {
        assert_eq!(build_frame(0x61, &[]), vec![0xAA, 0x55, 0x61, 0x00, 0x9E]);
    }

    #[test]
    fn reads_the_reply_status() {
        assert_eq!(reply_status(&[0xAA, 0x55, 0x61, 0x00, 0x96]), Some(0));
        assert_eq!(reply_status(&[0x00, 0xAA, 0x55, 0xCC, 0x01, 0x05, 0x6E]), Some(5));
        assert_eq!(reply_status(&[0xAA, 0x55, 0x63, 0x01]), None);
    }

    #[test]
    fn finds_the_reply_frame() {
        let reply = find_reply_frame(&[0x00, 0xAA, 0x55, 0xCC, 0x01, 0x05, 0x37]).unwrap();
        assert_eq!(reply.command, 0xCC);
        assert_eq!(reply.data, vec![0x05]);
        assert!(reply.is_checksum_ok);
        assert!(!find_reply_frame(&[0xAA, 0x55, 0x61, 0x00, 0x00]).unwrap().is_checksum_ok);
    }

    #[test]
    fn builds_the_jump_frame_like_pace() {
        assert_eq!(jump_model_characters("P21887V400-52347"), Some("21887V400-"));
        let frame = build_jump_request(1, "21887V400-");
        let text = std::str::from_utf8(&frame).unwrap();
        assert!(text.starts_with("~250146FF701850003231383837563430302D"), "{text}");
        assert!(text.ends_with('\r'));
        assert!(pace_frame::find_frame(&frame).is_some());
    }

    #[test]
    fn builds_block_data_with_the_offset_first() {
        let image: Vec<u8> = (0..200u8).collect();
        let last = build_block_data(&image, 128);
        assert_eq!(&last[..4], &[0, 0, 0, 128]);
        assert_eq!(last.len(), 4 + 72);
    }

    #[test]
    fn parses_hex_with_spaces() {
        assert_eq!(parse_hex_bytes("AA 55 61").unwrap(), vec![0xAA, 0x55, 0x61]);
        assert_eq!(parse_hex_bytes("").unwrap(), Vec::<u8>::new());
        assert!(parse_hex_bytes("A").is_err());
    }
}
