//! PACE `~` ASCII frames and the binary handshake frame. No I/O here.
//!
//! `~` frame: `~ VER ADR CID1 CID2 LENGTH INFO CHKSUM \r`, every field ASCII hex.
//! A reply has RTN where the request has CID2.
//! See docs/protocol/pace-serial-protocol.md.

pub const PROTOCOL_VERSION: u8 = 0x25;
pub const CID1_BATTERY: u8 = 0x46;
pub const FRAME_START: u8 = b'~';
pub const FRAME_END: u8 = b'\r';

/// Binary handshake frames start with `46 23` and end with `65`.
pub const HANDSHAKE_START: [u8; 2] = [0x46, 0x23];
pub const HANDSHAKE_END: u8 = 0x65;

/// LENGTH field: 12-bit LENID (number of INFO hex chars) plus a 4-bit checksum on top.
pub fn length_field(info_hex_length: usize) -> u16 {
    let lenid = (info_hex_length & 0x0FFF) as u16;
    let nibble_sum = (lenid & 0xF) + ((lenid >> 4) & 0xF) + ((lenid >> 8) & 0xF);
    let length_checksum = ((!(nibble_sum % 16)).wrapping_add(1)) & 0xF;
    (length_checksum << 12) | lenid
}

/// CHKSUM: sum of the ASCII bytes after `~` up to the end of INFO, mod 65536, inverted plus one.
pub fn frame_checksum(body: &[u8]) -> u16 {
    let sum = body.iter().fold(0u16, |accumulator, byte| accumulator.wrapping_add(*byte as u16));
    (!sum).wrapping_add(1)
}

pub fn bytes_to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

pub fn hex_to_bytes(hex: &str) -> Result<Vec<u8>, String> {
    if hex.len() % 2 != 0 {
        return Err(format!("odd hex length {}", hex.len()));
    }
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).map_err(|_| format!("bad hex at {index}: {}", &hex[index..index + 2])))
        .collect()
}

/// Builds a request: `~25 ADR 46 CID2 LENGTH INFO CHKSUM\r`.
pub fn build_request(address: u8, cid2: u8, info: &[u8]) -> Vec<u8> {
    let info_hex = bytes_to_hex(info);
    let body = format!(
        "{PROTOCOL_VERSION:02X}{address:02X}{CID1_BATTERY:02X}{cid2:02X}{:04X}{info_hex}",
        length_field(info_hex.len())
    );
    let mut frame = Vec::with_capacity(body.len() + 6);
    frame.push(FRAME_START);
    frame.extend_from_slice(body.as_bytes());
    frame.extend_from_slice(format!("{:04X}", frame_checksum(body.as_bytes())).as_bytes());
    frame.push(FRAME_END);
    frame
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub version: u8,
    pub address: u8,
    pub cid1: u8,
    pub return_code: u8,
    pub info: Vec<u8>,
}

pub fn return_code_text(return_code: u8) -> String {
    match return_code {
        0x00 => "OK".into(),
        0x01 => "version error".into(),
        0x02 => "CHKSUM error".into(),
        0x03 => "LENGTH checksum error".into(),
        0x04 => "invalid CID2".into(),
        0x05 => "format error".into(),
        0x06 => "invalid data".into(),
        0x09 => "write error / wrong model".into(),
        0x90 => "address error".into(),
        0x91 => "comms error".into(),
        other => format!("RTN {other:#04X}"),
    }
}

/// Finds the first complete `~ ... \r` frame in `buffer` (anything before `~` is skipped).
pub fn find_frame(buffer: &[u8]) -> Option<&[u8]> {
    let start = buffer.iter().position(|byte| *byte == FRAME_START)?;
    let end = buffer[start..].iter().position(|byte| *byte == FRAME_END)?;
    Some(&buffer[start..start + end + 1])
}

/// Parses one reply frame (with `~` and `\r`) and checks LENGTH and CHKSUM.
pub fn parse_reply(frame: &[u8]) -> Result<Reply, String> {
    let text = std::str::from_utf8(frame).map_err(|_| "reply is not ASCII".to_string())?;
    let text = text.trim_end_matches(['\r', '\n']);
    let body = text.strip_prefix('~').ok_or("reply does not start with ~")?;
    if body.len() < 16 {
        return Err(format!("reply too short ({} chars)", body.len()));
    }
    let (content, checksum_hex) = body.split_at(body.len() - 4);
    let received_checksum = u16::from_str_radix(checksum_hex, 16).map_err(|_| "bad CHKSUM hex")?;
    let expected_checksum = frame_checksum(content.as_bytes());
    if received_checksum != expected_checksum {
        return Err(format!("CHKSUM {received_checksum:04X}, expected {expected_checksum:04X}"));
    }
    let header = hex_to_bytes(&content[..8])?;
    let length = u16::from_str_radix(&content[8..12], 16).map_err(|_| "bad LENGTH hex")?;
    let info_hex = &content[12..];
    if length != length_field(info_hex.len()) {
        return Err(format!("LENGTH {length:04X} does not match {} INFO chars", info_hex.len()));
    }
    Ok(Reply {
        version: header[0],
        address: header[1],
        cid1: header[2],
        return_code: header[3],
        info: hex_to_bytes(info_hex)?,
    })
}

/// CRC-8, polynomial 0x07, initial 0 (PBmsLVTools `SerialHelper.CalculateCrc8`).
pub fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0u8, |crc, byte| {
        let mut value = crc ^ byte;
        for _ in 0..8 {
            value = if value & 0x80 != 0 { (value << 1) ^ 0x07 } else { value << 1 };
        }
        value
    })
}

/// Binary handshake frame: `46 23 LEN ADR CMD PAYLOAD CRC8 65`; CRC8 covers LEN..PAYLOAD.
pub fn build_handshake_frame(address: u8, command: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = HANDSHAKE_START.to_vec();
    frame.extend_from_slice(&[(payload.len() + 7) as u8, address, command]);
    frame.extend_from_slice(payload);
    frame.push(crc8(&frame[2..]));
    frame.push(HANDSHAKE_END);
    frame
}

/// One protocol entry from the handshake reply (command 0x01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeEntry {
    /// 0 = RS232, 1 = RS485.
    pub link_type: u8,
    pub protocol_serial: u16,
    pub protocol_version: u8,
    pub custom_code: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeFrame {
    pub address: u8,
    pub command: u8,
    pub payload: Vec<u8>,
}

/// Finds and checks a binary handshake frame in `buffer`.
pub fn parse_handshake_frame(buffer: &[u8]) -> Result<HandshakeFrame, String> {
    let start = buffer
        .windows(2)
        .position(|pair| pair == HANDSHAKE_START)
        .ok_or("no 46 23 frame start")?;
    let frame = &buffer[start..];
    if frame.len() < 7 {
        return Err("handshake frame too short".into());
    }
    let length = frame[2] as usize;
    if length < 7 || frame.len() < length {
        return Err(format!("handshake length {length}, have {} bytes", frame.len()));
    }
    let frame = &frame[..length];
    if frame[length - 1] != HANDSHAKE_END {
        return Err("handshake frame does not end with 65".into());
    }
    let expected_crc = crc8(&frame[2..length - 2]);
    if frame[length - 2] != expected_crc {
        return Err(format!("handshake CRC8 {:02X}, expected {expected_crc:02X}", frame[length - 2]));
    }
    Ok(HandshakeFrame { address: frame[3], command: frame[4], payload: frame[5..length - 2].to_vec() })
}

/// Reads the protocol list from a handshake info reply (command 0x01): count, then 6 bytes each.
pub fn parse_handshake_entries(frame: &HandshakeFrame) -> Result<Vec<HandshakeEntry>, String> {
    if frame.command != 0x01 {
        return Err(format!("handshake command {:02X}, expected 01", frame.command));
    }
    let (&count, entries) = frame.payload.split_first().ok_or("empty handshake payload")?;
    if entries.len() < count as usize * 6 {
        return Err(format!("handshake says {count} entries, only {} bytes", entries.len()));
    }
    Ok(entries
        .chunks_exact(6)
        .take(count as usize)
        .map(|entry| HandshakeEntry {
            link_type: entry[0],
            protocol_serial: u16::from_le_bytes([entry[1], entry[2]]),
            protocol_version: entry[3],
            custom_code: u16::from_le_bytes([entry[4], entry[5]]),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_field_matches_the_protocol() {
        assert_eq!(length_field(0), 0x0000);
        assert_eq!(length_field(2), 0xE002);
        // LENID 0x012 → nibble sum 3 → checksum D.
        assert_eq!(length_field(0x12), 0xD012);
    }

    #[test]
    fn builds_the_analog_request() {
        // Sum of "25014642E00201" = 720 = 0x02D0 → CHKSUM 0xFD30.
        assert_eq!(build_request(0x01, 0x42, &[0x01]), b"~25014642E00201FD30\r".to_vec());
    }

    #[test]
    fn parses_a_built_frame_back() {
        let frame = build_request(0x01, 0x42, &[0x01, 0xAB]);
        let reply = parse_reply(&frame).unwrap();
        assert_eq!((reply.version, reply.address, reply.cid1, reply.return_code), (0x25, 0x01, 0x46, 0x42));
        assert_eq!(reply.info, vec![0x01, 0xAB]);
    }

    #[test]
    fn parses_the_test_pack_analog_reply() {
        // tests/fixtures/42.txt, COM7 2026-10-29.
        let raw = b"~2501460010960001100C8D0C880C880C8D0C8B0C8D0C8D0C880C8D0C8D0C8D0C8B0C880C8D0C880C8D060B890B840B890B8B0B8C0BA30000C8CC0BAF032760001229041E290429042904290464C9010000DCCC\r";
        let reply = parse_reply(raw).unwrap();
        assert_eq!((reply.address, reply.return_code, reply.info.len()), (0x01, 0x00, 75));
        assert_eq!(reply.info[2], 16);
    }

    #[test]
    fn rejects_a_bad_checksum() {
        assert!(parse_reply(b"~25014642E00201FD31\r").is_err());
    }

    #[test]
    fn finds_a_frame_after_an_echo() {
        let mut buffer = b"junk".to_vec();
        buffer.extend_from_slice(b"~250146000000FDB1\rrest");
        assert_eq!(find_frame(&buffer), Some(&b"~250146000000FDB1\r"[..]));
    }

    #[test]
    fn crc8_matches_the_pbms_table() {
        // First table entries: table[1] = 7, table[2] = 14, table[0x80] = 0x89.
        assert_eq!(crc8(&[0x01]), 0x07);
        assert_eq!(crc8(&[0x02]), 0x0E);
        assert_eq!(crc8(&[0x80]), 0x89);
    }

    #[test]
    fn handshake_request_round_trips() {
        let frame = build_handshake_frame(0x01, 0x00, &[]);
        assert_eq!(frame[..5], [0x46, 0x23, 0x07, 0x01, 0x00]);
        assert_eq!(frame[5], crc8(&[0x07, 0x01, 0x00]));
        assert_eq!(frame[6], 0x65);
        let parsed = parse_handshake_frame(&frame).unwrap();
        assert_eq!((parsed.address, parsed.command), (0x01, 0x00));
    }

    #[test]
    fn parses_handshake_entries() {
        let frame = build_handshake_frame(0x01, 0x01, &[1, 0, 0x01, 0x00, 0x27, 0x34, 0x12]);
        let entries = parse_handshake_entries(&parse_handshake_frame(&frame).unwrap()).unwrap();
        assert_eq!(
            entries,
            vec![HandshakeEntry { link_type: 0, protocol_serial: 1, protocol_version: 0x27, custom_code: 0x1234 }]
        );
    }
}
