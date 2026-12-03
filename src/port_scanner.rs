//! Auto-connect: probe every COM port at once (one thread each), read-only, and keep the
//! ports where a real battery answers. A port that hangs (Bluetooth, dead drivers) is
//! dropped after the scan limit and never blocks the caller.
//!
//! Probe steps per port: `~` 0x42 to ADR 01 at 9600/19200/115200; if a battery answers,
//! the binary handshake (link type) and 0xC1/0xC2 (model, SN); otherwise the bootloader
//! 0x61 at 57600/19200/9600 so a bricked pack is found too.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::bootloader;
use crate::pace_commands::{self, AnalogData};
use crate::pace_frame::{self, HandshakeEntry};
use crate::serial_link::SerialLink;

pub const PACE_BAUD_RATES: [u32; 3] = [9600, 19200, 115200];
pub const DEFAULT_ADDRESS: u8 = 0x01;
pub const RS485_ADDRESSES: std::ops::RangeInclusive<u8> = 1..=16;
const PACK_NUMBER: u8 = 0x01;
const OPEN_LIMIT: Duration = Duration::from_secs(2);
const PACE_REPLY_TIMEOUT: Duration = Duration::from_millis(600);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(500);
const BOOTLOADER_REPLY_TIMEOUT: Duration = Duration::from_millis(400);
const RS485_ADDRESS_TIMEOUT: Duration = Duration::from_millis(300);
/// Catch mode waits only this long for 0x42: a pack that has just powered up answers at once,
/// and every millisecond spent waiting on a dead port is one less for the writes.
const CATCH_REPLY_TIMEOUT: Duration = Duration::from_millis(300);
const READ_ATTEMPTS: usize = 3;
/// The whole scan stops waiting after this; ports still busy are named as "no answer".
pub const SCAN_LIMIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortCandidate {
    pub port_name: String,
    /// "USB serial: <product>", "Bluetooth", or empty.
    pub description: String,
}

pub fn list_candidate_ports() -> Vec<PortCandidate> {
    serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .map(|port| {
            let description = match port.port_type {
                serialport::SerialPortType::UsbPort(usb) => usb.product.unwrap_or_else(|| "USB serial".into()),
                serialport::SerialPortType::BluetoothPort => "Bluetooth".into(),
                _ => String::new(),
            };
            PortCandidate { port_name: port.port_name, description }
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum BatteryState {
    AppRunning,
    InBootloader,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FoundBattery {
    pub port_name: String,
    pub port_description: String,
    pub baud_rate: u32,
    pub address: u8,
    pub state: BatteryState,
    /// "RS232" or "RS485", from the binary handshake; `None` if it did not answer.
    pub link_type: Option<String>,
    pub protocol: Option<String>,
    pub model: String,
    pub serial_number: String,
    pub cell_count: usize,
    pub pack_voltage_mv: u32,
    /// RS485 only: every ADR in 1–16 that answered 0x42.
    pub rs485_addresses: Vec<u8>,
}

/// An open port with a battery on it.
pub struct Connection {
    pub battery: FoundBattery,
    pub link: SerialLink,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "detail")]
pub enum PortStatus {
    Trying,
    NoReply(String),
    BatteryFound(FoundBattery),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScanUpdate {
    pub port_name: String,
    pub description: String,
    pub status: PortStatus,
}

/// Checks a 0x42 reply: valid frame, RTN 0, parsable analog data that looks like a real battery.
pub fn check_analog_reply(frame: Option<&[u8]>) -> Result<AnalogData, String> {
    let frame = frame.ok_or("no reply")?;
    let reply = pace_frame::parse_reply(frame).map_err(|error| format!("bad frame: {error}"))?;
    if reply.return_code != 0 {
        return Err(format!("answered {}", pace_frame::return_code_text(reply.return_code)));
    }
    let analog = pace_commands::parse_analog(&reply.info).map_err(|error| format!("not battery data: {error}"))?;
    pace_commands::check_analog_is_plausible(&analog).map_err(|error| format!("not battery data: {error}"))?;
    Ok(analog)
}

pub fn link_type_text(entry: &HandshakeEntry) -> String {
    match entry.link_type {
        0 => "RS232".into(),
        1 => "RS485".into(),
        other => format!("link {other}"),
    }
}

pub fn protocol_text(entry: &HandshakeEntry) -> String {
    format!("protocol {:#04X} V{:02X}", entry.protocol_serial, entry.protocol_version)
}

/// Sends 0x42 and returns the analog data if a real battery answered.
pub fn read_analog(link: &mut SerialLink, address: u8) -> Result<AnalogData, String> {
    let (_raw, frame) = link.request_pace(address, pace_commands::CID2_ANALOG, &[PACK_NUMBER], PACE_REPLY_TIMEOUT);
    check_analog_reply(frame.as_deref())
}

/// Sends a read with empty INFO (up to `READ_ATTEMPTS` times) and returns the INFO of an RTN 0 reply.
fn read_info(link: &mut SerialLink, address: u8, cid2: u8) -> Option<Vec<u8>> {
    (0..READ_ATTEMPTS).find_map(|_| {
        let (_raw, frame) = link.request_pace(address, cid2, &[], PACE_REPLY_TIMEOUT);
        let reply = pace_frame::parse_reply(&frame?).ok()?;
        (reply.return_code == 0).then_some(reply.info)
    })
}

fn read_handshake(link: &mut SerialLink, address: u8) -> Option<HandshakeEntry> {
    let request = pace_frame::build_handshake_frame(address, 0x00, &[]);
    let raw = link.request_handshake(address, 0x00, &[], HANDSHAKE_TIMEOUT);
    let reply = raw.strip_prefix(&request[..]).unwrap_or(&raw);
    let frame = pace_frame::parse_handshake_frame(reply).ok()?;
    pace_frame::parse_handshake_entries(&frame).ok()?.into_iter().next()
}

/// Lists every ADR in `addresses` that answers 0x42 with battery data (RS485 stacks).
pub fn scan_rs485_addresses(link: &mut SerialLink, addresses: std::ops::RangeInclusive<u8>) -> Vec<u8> {
    addresses
        .filter(|address| {
            let (_raw, frame) = link.request_pace(*address, pace_commands::CID2_ANALOG, &[PACK_NUMBER], RS485_ADDRESS_TIMEOUT);
            check_analog_reply(frame.as_deref()).is_ok()
        })
        .collect()
}

/// The model and pack SN of a battery that is already answering: two reads, no handshake.
pub fn read_model_and_pack_serial_number(link: &mut SerialLink, address: u8) -> (String, String) {
    let model = read_info(link, address, pace_commands::CID2_SOFTWARE_VERSION)
        .map(|info| pace_commands::parse_ascii_text(&info))
        .unwrap_or_default();
    let serial_number = read_info(link, address, pace_commands::CID2_SERIAL_NUMBER)
        .map(|info| {
            let serial_numbers = pace_commands::parse_serial_numbers(&info);
            if serial_numbers.pack_serial_number.is_empty() { serial_numbers.bms_serial_number } else { serial_numbers.pack_serial_number }
        })
        .unwrap_or_default();
    (model, serial_number)
}

/// Reads the handshake, model and SN of a battery that already answered 0x42 at `address`.
pub fn describe_running_battery(link: &mut SerialLink, candidate: &PortCandidate, address: u8, analog: &AnalogData) -> FoundBattery {
    let handshake = read_handshake(link, address);
    let (model, serial_number) = read_model_and_pack_serial_number(link, address);
    let link_type = handshake.as_ref().map(link_type_text);
    let rs485_addresses = if handshake.as_ref().is_some_and(|entry| entry.link_type == 1) {
        scan_rs485_addresses(link, RS485_ADDRESSES)
    } else {
        Vec::new()
    };
    FoundBattery {
        port_name: candidate.port_name.clone(),
        port_description: candidate.description.clone(),
        baud_rate: link.baud_rate,
        address,
        state: BatteryState::AppRunning,
        link_type,
        protocol: handshake.as_ref().map(protocol_text),
        model,
        serial_number,
        cell_count: analog.cell_voltages_mv.len(),
        pack_voltage_mv: analog.pack_voltage_mv,
        rs485_addresses,
    }
}

fn bootloader_answers(link: &mut SerialLink) -> bool {
    link.clear_input();
    if link.write_bytes(&bootloader::build_frame(0x61, &[])).is_err() {
        return false;
    }
    let buffer = link.read_until(BOOTLOADER_REPLY_TIMEOUT, |buffer| bootloader::reply_status(buffer).is_some());
    bootloader::reply_status(&buffer).is_some()
}

fn bootloader_battery(candidate: &PortCandidate, baud_rate: u32) -> FoundBattery {
    FoundBattery {
        port_name: candidate.port_name.clone(),
        port_description: candidate.description.clone(),
        baud_rate,
        address: DEFAULT_ADDRESS,
        state: BatteryState::InBootloader,
        link_type: None,
        protocol: None,
        model: String::new(),
        serial_number: String::new(),
        cell_count: 0,
        pack_voltage_mv: 0,
        rs485_addresses: Vec::new(),
    }
}

/// Runs every read-only probe step on one port. Blocks; call it on its own thread.
pub fn probe_port(candidate: &PortCandidate) -> Result<Connection, String> {
    let open_started = Instant::now();
    let mut link = SerialLink::open(&candidate.port_name, PACE_BAUD_RATES[0])?;
    if open_started.elapsed() > OPEN_LIMIT {
        return Err("too slow to open".into());
    }
    let mut last_problem = "no reply".to_string();
    for baud_rate in PACE_BAUD_RATES {
        link.set_baud_rate(baud_rate)?;
        match read_analog(&mut link, DEFAULT_ADDRESS) {
            Ok(analog) => {
                let battery = describe_running_battery(&mut link, candidate, DEFAULT_ADDRESS, &analog);
                return Ok(Connection { battery, link });
            }
            Err(problem) if problem != "no reply" => last_problem = format!("{problem} at {baud_rate}"),
            Err(_) => {}
        }
    }
    for baud_rate in bootloader::BAUD_RATES {
        link.set_baud_rate(baud_rate)?;
        if bootloader_answers(&mut link) {
            return Ok(Connection { battery: bootloader_battery(candidate, baud_rate), link });
        }
    }
    Err(last_problem)
}

/// Catch mode: one quick, read-only try at a port that a dying pack may have just powered up.
/// No handshake and no RS485 address scan, because the pack answers for only a few seconds.
/// The port is open in the returned connection and is closed again when `Err` is returned.
pub fn catch_waking_battery(candidate: &PortCandidate, baud_rates: &[u32], address: u8) -> Result<Connection, String> {
    let first_baud_rate = baud_rates.first().copied().unwrap_or(PACE_BAUD_RATES[0]);
    let mut link = SerialLink::open(&candidate.port_name, first_baud_rate)?;
    for baud_rate in baud_rates {
        link.set_baud_rate(*baud_rate)?;
        let (_raw, frame) = link.request_pace(address, pace_commands::CID2_ANALOG, &[PACK_NUMBER], CATCH_REPLY_TIMEOUT);
        let Ok(analog) = check_analog_reply(frame.as_deref()) else { continue };
        let (model, serial_number) = read_model_and_pack_serial_number(&mut link, address);
        let battery = FoundBattery {
            port_name: candidate.port_name.clone(),
            port_description: candidate.description.clone(),
            baud_rate: *baud_rate,
            address,
            state: BatteryState::AppRunning,
            link_type: None,
            protocol: None,
            model,
            serial_number,
            cell_count: analog.cell_voltages_mv.len(),
            pack_voltage_mv: analog.pack_voltage_mv,
            rs485_addresses: Vec::new(),
        };
        return Ok(Connection { battery, link });
    }
    Err("no reply".into())
}

/// Opens `port_name` at the given baud and address and checks for a battery (manual mode).
/// Tries the running app first, then the bootloader at the same baud.
pub fn connect_manual(candidate: &PortCandidate, baud_rate: u32, address: u8) -> Result<Connection, String> {
    let mut link = SerialLink::open(&candidate.port_name, baud_rate)?;
    match read_analog(&mut link, address) {
        Ok(analog) => {
            let battery = describe_running_battery(&mut link, candidate, address, &analog);
            Ok(Connection { battery, link })
        }
        Err(_) if bootloader_answers(&mut link) => Ok(Connection { battery: bootloader_battery(candidate, baud_rate), link }),
        Err(problem) => Err(format!("{} at {baud_rate} baud, ADR {address}: {problem}", candidate.port_name)),
    }
}

/// Probes every port in parallel and returns every battery found (ports stay open).
/// If `preferred_port` (the last good one) finds a battery, the scan returns at once.
/// `on_update` hears about each port as it goes.
pub fn scan_ports(candidates: &[PortCandidate], preferred_port: Option<&str>, on_update: &dyn Fn(ScanUpdate)) -> Vec<Connection> {
    let (sender, receiver) = mpsc::channel();
    for candidate in candidates {
        on_update(ScanUpdate {
            port_name: candidate.port_name.clone(),
            description: candidate.description.clone(),
            status: PortStatus::Trying,
        });
        let sender = sender.clone();
        let candidate = candidate.clone();
        // Detached: a port that hangs in open/read just finishes later and its result is dropped.
        std::thread::spawn(move || {
            let result = probe_port(&candidate);
            let _ = sender.send((candidate, result));
        });
    }
    drop(sender);

    let deadline = Instant::now() + SCAN_LIMIT;
    let mut pending: Vec<&PortCandidate> = candidates.iter().collect();
    let mut found = Vec::new();
    while !pending.is_empty() {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else { break };
        let Ok((candidate, result)) = receiver.recv_timeout(remaining) else { break };
        pending.retain(|pending_candidate| pending_candidate.port_name != candidate.port_name);
        let status = match &result {
            Ok(connection) => PortStatus::BatteryFound(connection.battery.clone()),
            Err(problem) => PortStatus::NoReply(problem.clone()),
        };
        on_update(ScanUpdate { port_name: candidate.port_name.clone(), description: candidate.description.clone(), status });
        if let Ok(connection) = result {
            let is_preferred = preferred_port == Some(candidate.port_name.as_str());
            found.push(connection);
            if is_preferred {
                break;
            }
        }
    }
    for candidate in pending {
        on_update(ScanUpdate {
            port_name: candidate.port_name.clone(),
            description: candidate.description.clone(),
            status: PortStatus::NoReply("no answer".into()),
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_PACK_ANALOG_REPLY: &[u8] = b"~2501460010960001100C8D0C880C880C8D0C8B0C8D0C8D0C880C8D0C8D0C8D0C8B0C880C8D0C880C8D060B890B840B890B8B0B8C0BA30000C8CC0BAF032760001229041E290429042904290464C9010000DCCC\r";

    #[test]
    fn accepts_the_test_pack() {
        let analog = check_analog_reply(Some(TEST_PACK_ANALOG_REPLY)).unwrap();
        assert_eq!(analog.cell_voltages_mv.len(), 16);
    }

    #[test]
    fn ignores_no_reply_junk_and_echo() {
        assert_eq!(check_analog_reply(None), Err("no reply".into()));
        assert!(check_analog_reply(Some(b"~junk\r")).unwrap_err().starts_with("bad frame"));
        // A port that loops our own request back: a valid frame, but RTN is the CID2 (0x42).
        let echo = pace_frame::build_request(0x01, 0x42, &[0x01]);
        assert!(check_analog_reply(Some(&echo)).unwrap_err().starts_with("answered"));
    }

    #[test]
    fn rejects_an_error_reply() {
        // RTN 04 (invalid CID2), no INFO.
        let body = "250146040000";
        let frame = format!("~{body}{:04X}\r", pace_frame::frame_checksum(body.as_bytes()));
        assert_eq!(check_analog_reply(Some(frame.as_bytes())), Err("answered invalid CID2".into()));
    }

    #[test]
    fn names_the_handshake_link_type() {
        // tests/fixtures/handshake.txt: RS232, protocol 0x52 version 0x17.
        let entry = HandshakeEntry { link_type: 0, protocol_serial: 0x52, protocol_version: 0x17, custom_code: 0 };
        assert_eq!(link_type_text(&entry), "RS232");
        assert_eq!(protocol_text(&entry), "protocol 0x52 V17");
    }

    #[test]
    fn empty_scan_returns_at_once() {
        let started = Instant::now();
        assert!(scan_ports(&[], None, &|_| {}).is_empty());
        assert!(started.elapsed() < Duration::from_millis(100));
    }
}
