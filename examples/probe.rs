//! Step 0 probe (PLAN.md): read-only. Sends the binary handshake and the `~` read commands,
//! then saves every raw reply to `tests/fixtures/<cid2>.txt`.
//!
//! Usage: `cargo run --example probe -- COM7 [baud=9600] [address=1] [only=34,35]`
//! `only` re-reads just those CID2s (they must be in the read list below).
//!
//! Every command below is a read in PBmsLVTools (empty INFO, or the pack number for 0x42/0x44).
//! Do not add set commands here.

use std::time::Duration;

use solis_storage_tools::pace_frame::{self, bytes_to_hex};
use solis_storage_tools::serial_link::SerialLink;

const PACK_NUMBER: u8 = 0x01;
const READ_COMMANDS: [u8; 28] = [
    0x42, 0x44, 0x90, 0xC1, 0xC2, 0xC6, 0xA6, 0xB1, 0xD1, 0xD3, 0xD5, 0xD7, 0xD9, 0xDB, 0xDD, 0xDF, 0xE1, 0xE3,
    0xE5, 0xE7, 0x31, 0x33, 0x34, 0x35, 0xAF, 0xB6, 0xA0, 0xED,
];
const FIXTURE_DIRECTORY: &str = "tests/fixtures";

fn ascii_or_hex(bytes: &[u8]) -> String {
    if bytes.iter().all(|byte| byte.is_ascii_graphic() || *byte == b' ' || *byte == b'\r') {
        String::from_utf8_lossy(bytes).replace('\r', "\\r")
    } else {
        bytes_to_hex(bytes)
    }
}

fn main() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let port_name = arguments.first().ok_or("usage: probe COM7 [baud] [address]")?;
    let baud_rate: u32 = arguments.get(1).map_or(Ok(9600), |text| text.parse()).map_err(|_| "bad baud")?;
    let address: u8 = arguments.get(2).map_or(Ok(1), |text| text.parse()).map_err(|_| "bad address")?;
    let only_commands: Vec<u8> = match arguments.get(3).and_then(|text| text.strip_prefix("only=")) {
        None => READ_COMMANDS.to_vec(),
        Some(list) => list
            .split(',')
            .map(|hex| u8::from_str_radix(hex.trim(), 16).map_err(|_| format!("bad CID2 {hex}")))
            .collect::<Result<_, _>>()?,
    };
    if let Some(unknown) = only_commands.iter().find(|cid2| !READ_COMMANDS.contains(cid2)) {
        return Err(format!("{unknown:02X} is not in the read-only list"));
    }
    std::fs::create_dir_all(FIXTURE_DIRECTORY).map_err(|error| error.to_string())?;

    let mut link = SerialLink::open(port_name, baud_rate)?;
    println!("Probing {port_name} at {baud_rate} baud, ADR {address:02X} (read-only)");

    let handshake_request = pace_frame::build_handshake_frame(address, 0x00, &[]);
    let mut handshake_raw = Vec::new();
    for _ in 0..3 {
        handshake_raw = link.request_handshake(address, 0x00, &[], Duration::from_millis(500));
        if !handshake_raw.is_empty() {
            break;
        }
    }
    let handshake_reply = handshake_raw.strip_prefix(&handshake_request[..]).unwrap_or(&handshake_raw);
    let handshake_summary = match pace_frame::parse_handshake_frame(handshake_reply) {
        Ok(frame) => match pace_frame::parse_handshake_entries(&frame) {
            Ok(entries) => format!("{entries:?}"),
            Err(error) => format!("frame ok, entries: {error}"),
        },
        Err(error) => error,
    };
    println!("handshake: {} → {handshake_summary}", bytes_to_hex(&handshake_raw));
    std::fs::write(
        format!("{FIXTURE_DIRECTORY}/handshake.txt"),
        format!(
            "# {port_name} {baud_rate} ADR {address:02X}\nrequest {}\nraw {}\nparsed {handshake_summary}\n",
            bytes_to_hex(&handshake_request),
            bytes_to_hex(&handshake_raw)
        ),
    )
    .map_err(|error| error.to_string())?;
    std::thread::sleep(Duration::from_millis(100));

    for cid2 in only_commands {
        let info: &[u8] = if matches!(cid2, 0x42 | 0x44) { &[PACK_NUMBER] } else { &[] };
        let request = pace_frame::build_request(address, cid2, info);
        let (raw, frame) = link.request_pace(address, cid2, info, Duration::from_millis(1500));
        let summary = match frame.as_deref().map(pace_frame::parse_reply) {
            None => "no reply".to_string(),
            Some(Err(error)) => format!("bad frame: {error}"),
            Some(Ok(reply)) => format!(
                "RTN {:02X} ({}), {} INFO bytes: {}",
                reply.return_code,
                pace_frame::return_code_text(reply.return_code),
                reply.info.len(),
                bytes_to_hex(&reply.info)
            ),
        };
        println!("{cid2:02X}: {summary}");
        std::fs::write(
            format!("{FIXTURE_DIRECTORY}/{cid2:02X}.txt"),
            format!(
                "# {port_name} {baud_rate} ADR {address:02X}\nrequest {}\nraw {}\nparsed {summary}\n",
                ascii_or_hex(&request),
                ascii_or_hex(&raw)
            ),
        )
        .map_err(|error| error.to_string())?;
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}
