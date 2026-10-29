//! Firmware file checks before anything is sent (PLAN.md package 8). No Tauri types, no I/O.
//!
//! PACE ships two forms of the same app image:
//! - plain `.bin`: starts with the vector table (file offset 0 = flash 0x0800_5000);
//! - OTA `.bin`: a 0x100-byte header, the plain image, and a 2-byte trailer.
//!
//! OTA header (worked out from the 1.69 / 1.70 files, 2026-10-29; `3F` separates the fields):
//! `"BMS" 3F 61 00 3F [image length u32 LE] 3F [CRC-16/Modbus of the image, LE] 3F 04 00 3F [2 bytes] 3F
//! [version text, NUL-padded] … "Time:… MAC:…"`. The trailer is CRC-16/Modbus (LE) of header + image.
//! An OTA file is used only if every one of these matches; then only the plain image is sent.

use serde::Serialize;
use sha2::{Digest, Sha256};

pub const OTA_HEADER_LENGTH: usize = 0x100;
pub const OTA_TRAILER_LENGTH: usize = 2;
const OTA_MAGIC: &[u8] = b"BMS";
const OTA_LENGTH_OFFSET: usize = 7;
const OTA_IMAGE_CRC_OFFSET: usize = 12;
const OTA_VERSION_OFFSET: usize = 21;
const OTA_VERSION_MAX_LENGTH: usize = 16;

/// The app sits at 0x0800_5000–0x0807_FFFF; below it is the PACE bootloader.
pub const APP_START_ADDRESS: u32 = 0x0800_5000;
pub const APP_END_ADDRESS: u32 = 0x0807_FFFF;
pub const MAXIMUM_IMAGE_LENGTH: usize = (APP_END_ADDRESS - APP_START_ADDRESS + 1) as usize;
/// N32G455: 144 KB SRAM. The initial stack pointer may be the top address itself.
const RAM_START_ADDRESS: u32 = 0x2000_0000;
const RAM_END_ADDRESS: u32 = 0x2002_4000;

/// CRC-16/Modbus: polynomial 0xA001 (reflected), initial 0xFFFF.
pub fn crc16_modbus(data: &[u8]) -> u16 {
    data.iter().fold(0xFFFF, |crc, byte| {
        let mut value = crc ^ *byte as u16;
        for _ in 0..8 {
            value = if value & 1 != 0 { (value >> 1) ^ 0xA001 } else { value >> 1 };
        }
        value
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FirmwareFileKind {
    Plain,
    Ota,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FirmwareCheckItem {
    pub name: String,
    pub is_ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FirmwareCheck {
    pub file_name: String,
    pub kind: FirmwareFileKind,
    /// `P21939V400-52488` from the file name, if it has one.
    pub model_code: Option<String>,
    /// From the OTA header, else from the file name.
    pub version: Option<String>,
    pub image_length: usize,
    pub image_sha256: String,
    pub items: Vec<FirmwareCheckItem>,
    /// Every item is OK: the image may be sent.
    pub is_usable: bool,
    /// The bytes to send (the OTA header and trailer removed). Empty when not usable.
    #[serde(skip)]
    pub image: Vec<u8>,
}

fn item(name: &str, is_ok: bool, detail: impl Into<String>) -> FirmwareCheckItem {
    FirmwareCheckItem { name: name.to_string(), is_ok, detail: detail.into() }
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
}

/// `P21939V400-52488` and `1.69` from a name like `5kwh（OTA）-P21939V400-52488-1.69-TEST.bin`.
pub fn parse_file_name(file_name: &str) -> (Option<String>, Option<String>) {
    let characters: Vec<char> = file_name.chars().collect();
    for start in 0..characters.len() {
        let candidate: String = characters[start..].iter().take(16).collect();
        let bytes = candidate.as_bytes();
        let is_model_code = bytes.len() == 16
            && bytes[0] == b'P'
            && bytes[1..6].iter().all(u8::is_ascii_digit)
            && bytes[6] == b'V'
            && bytes[7..10].iter().all(u8::is_ascii_digit)
            && bytes[10] == b'-'
            && bytes[11..16].iter().all(u8::is_ascii_digit);
        if is_model_code {
            let rest: String = characters[start + 16..].iter().collect();
            let version = rest
                .strip_prefix('-')
                .map(|text| text.chars().take_while(|character| character.is_ascii_digit() || *character == '.').collect::<String>())
                .map(|text| text.trim_end_matches('.').to_string())
                .filter(|text| !text.is_empty());
            return (Some(candidate), version);
        }
    }
    (None, None)
}

/// Strips and checks the OTA wrapper. `Err` says why the file is refused.
fn unwrap_ota(bytes: &[u8]) -> Result<(Vec<u8>, String), String> {
    if bytes.len() < OTA_HEADER_LENGTH + OTA_TRAILER_LENGTH {
        return Err(format!("only {} bytes, shorter than the OTA header", bytes.len()));
    }
    let header = &bytes[..OTA_HEADER_LENGTH];
    let image = &bytes[OTA_HEADER_LENGTH..bytes.len() - OTA_TRAILER_LENGTH];
    let length_in_header = read_u32_le(header, OTA_LENGTH_OFFSET) as usize;
    if length_in_header != image.len() {
        return Err(format!("header says {length_in_header} image bytes, the file has {}", image.len()));
    }
    let image_crc_in_header = u16::from_le_bytes([header[OTA_IMAGE_CRC_OFFSET], header[OTA_IMAGE_CRC_OFFSET + 1]]);
    let image_crc = crc16_modbus(image);
    if image_crc_in_header != image_crc {
        return Err(format!("image CRC {image_crc:04X}, header says {image_crc_in_header:04X}"));
    }
    let trailer_crc = u16::from_le_bytes([bytes[bytes.len() - 2], bytes[bytes.len() - 1]]);
    let file_crc = crc16_modbus(&bytes[..bytes.len() - OTA_TRAILER_LENGTH]);
    if trailer_crc != file_crc {
        return Err(format!("file CRC {file_crc:04X}, trailer says {trailer_crc:04X}"));
    }
    let version: String = header[OTA_VERSION_OFFSET..OTA_VERSION_OFFSET + OTA_VERSION_MAX_LENGTH]
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| *byte as char)
        .collect();
    Ok((image.to_vec(), version))
}

/// Checks a firmware file. `pack_model` is the model the running pack reports (C1, e.g.
/// `P16S100A-52488-1.70`); `None` when the pack is in the bootloader and cannot say.
pub fn check_firmware_file(file_name: &str, bytes: &[u8], pack_model: Option<&str>) -> FirmwareCheck {
    let (model_code, name_version) = parse_file_name(file_name);
    let mut items = Vec::new();
    let kind = if bytes.starts_with(OTA_MAGIC) { FirmwareFileKind::Ota } else { FirmwareFileKind::Plain };
    let mut header_version = None;
    let image = match kind {
        FirmwareFileKind::Plain => {
            items.push(item("File type", true, "plain image (no OTA header)"));
            bytes.to_vec()
        }
        FirmwareFileKind::Ota => match unwrap_ota(bytes) {
            Ok((image, version)) => {
                items.push(item("File type", true, "OTA file: header and trailer CRC-16 checked and removed"));
                header_version = Some(version).filter(|version| !version.is_empty());
                image
            }
            Err(problem) => {
                items.push(item("File type", false, format!("OTA file that cannot be unwrapped safely, refused: {problem}")));
                Vec::new()
            }
        },
    };

    if image.len() >= 8 {
        let stack_pointer = read_u32_le(&image, 0);
        let reset_vector = read_u32_le(&image, 4);
        let is_stack_ok = (RAM_START_ADDRESS..=RAM_END_ADDRESS).contains(&stack_pointer);
        let is_reset_ok = (APP_START_ADDRESS..=APP_END_ADDRESS).contains(&reset_vector) && reset_vector & 1 == 1;
        items.push(item(
            "Vector table",
            is_stack_ok && is_reset_ok,
            format!("stack {stack_pointer:#010X}{}, reset {reset_vector:#010X}{}", if is_stack_ok { "" } else { " (not in RAM)" }, if is_reset_ok { "" } else { " (not an app address / not Thumb)" }),
        ));
    } else if !image.is_empty() {
        items.push(item("Vector table", false, "file too short"));
    }

    if !image.is_empty() {
        let is_size_ok = image.len() <= MAXIMUM_IMAGE_LENGTH && image.len() % 4 == 0;
        items.push(item("Size", is_size_ok, format!("{} bytes (max {MAXIMUM_IMAGE_LENGTH}, multiple of 4)", image.len())));
        let is_blank = image.iter().all(|byte| *byte == 0xFF) || image.iter().all(|byte| *byte == 0x00);
        items.push(item("Content", !is_blank, if is_blank { "all 0xFF or all zeros" } else { "not blank" }));
    }

    let version = header_version.clone().or(name_version.clone());
    if let (Some(header_version), Some(name_version)) = (&header_version, &name_version) {
        // The header writes 1.70 as "1.7", so compare as numbers.
        let as_number = |text: &str| text.parse::<f64>().ok();
        let is_same = header_version == name_version || as_number(header_version).is_some_and(|number| Some(number) == as_number(name_version));
        items.push(item("Version", is_same, format!("header {header_version}, file name {name_version}")));
    }

    match (&model_code, pack_model) {
        (None, _) => items.push(item("Model", false, "no model code like P21939V400-52488 in the file name")),
        (Some(code), Some(pack_model)) => {
            let project_number = &code[11..16];
            let is_match = pack_model.split('-').any(|part| part == project_number);
            items.push(item("Model", is_match, format!("file {code}, pack {pack_model}")));
        }
        (Some(code), None) => items.push(item("Model", true, format!("file {code}; pack in bootloader, cannot compare"))),
    }

    let is_usable = !image.is_empty() && items.iter().all(|item| item.is_ok);
    FirmwareCheck {
        file_name: file_name.to_string(),
        kind,
        model_code,
        version,
        image_length: image.len(),
        image_sha256: if image.is_empty() { String::new() } else { Sha256::digest(&image).iter().map(|byte| format!("{byte:02x}")).collect() },
        items,
        is_usable,
        image: if is_usable { image } else { Vec::new() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small image with a valid vector table.
    fn plain_image() -> Vec<u8> {
        let mut image = vec![0u8; 1024];
        image[0..4].copy_from_slice(&0x2002_1508u32.to_le_bytes());
        image[4..8].copy_from_slice(&0x0805_391Du32.to_le_bytes());
        for (index, byte) in image.iter_mut().enumerate().skip(8) {
            *byte = (index * 7) as u8;
        }
        image
    }

    /// Wraps `image` the way the PACE OTA files are built.
    fn wrap_ota(image: &[u8], version: &str) -> Vec<u8> {
        let mut header = vec![0u8; OTA_HEADER_LENGTH];
        header[..7].copy_from_slice(&[b'B', b'M', b'S', 0x3F, 0x61, 0x00, 0x3F]);
        header[OTA_LENGTH_OFFSET..OTA_LENGTH_OFFSET + 4].copy_from_slice(&(image.len() as u32).to_le_bytes());
        header[11] = 0x3F;
        header[OTA_IMAGE_CRC_OFFSET..OTA_IMAGE_CRC_OFFSET + 2].copy_from_slice(&crc16_modbus(image).to_le_bytes());
        header[OTA_VERSION_OFFSET..OTA_VERSION_OFFSET + version.len()].copy_from_slice(version.as_bytes());
        let mut file = header;
        file.extend_from_slice(image);
        let trailer = crc16_modbus(&file);
        file.extend_from_slice(&trailer.to_le_bytes());
        file
    }

    const OTA_NAME: &str = "5kwh（OTA）-P21939V400-52488-1.69-TEST.bin";

    #[test]
    fn crc16_modbus_check_value() {
        assert_eq!(crc16_modbus(b"123456789"), 0x4B37);
    }

    #[test]
    fn reads_model_and_version_from_the_name() {
        assert_eq!(parse_file_name(OTA_NAME), (Some("P21939V400-52488".into()), Some("1.69".into())));
        assert_eq!(parse_file_name("P21887V400-52347-1.70.bin"), (Some("P21887V400-52347".into()), Some("1.70".into())));
        assert_eq!(parse_file_name("firmware.bin"), (None, None));
    }

    #[test]
    fn a_plain_image_passes() {
        let check = check_firmware_file("P21939V400-52488-1.70.bin", &plain_image(), Some("P16S100A-52488-1.69"));
        assert!(check.is_usable, "{:?}", check.items);
        assert_eq!(check.kind, FirmwareFileKind::Plain);
        assert_eq!(check.image, plain_image());
    }

    #[test]
    fn an_ota_file_is_unwrapped() {
        let check = check_firmware_file(OTA_NAME, &wrap_ota(&plain_image(), "1.69"), Some("P16S100A-52488-1.70"));
        assert!(check.is_usable, "{:?}", check.items);
        assert_eq!(check.kind, FirmwareFileKind::Ota);
        assert_eq!(check.version.as_deref(), Some("1.69"));
        assert_eq!(check.image, plain_image());
    }

    #[test]
    fn a_damaged_ota_file_is_refused() {
        let mut file = wrap_ota(&plain_image(), "1.69");
        file[OTA_HEADER_LENGTH + 100] ^= 0x01;
        let check = check_firmware_file(OTA_NAME, &file, None);
        assert!(!check.is_usable);
        assert!(check.image.is_empty());
        assert!(check.items[0].detail.contains("image CRC"), "{}", check.items[0].detail);
    }

    #[test]
    fn an_ota_file_with_a_wrong_length_is_refused() {
        let mut file = wrap_ota(&plain_image(), "1.69");
        file.push(0);
        assert!(!check_firmware_file(OTA_NAME, &file, None).is_usable);
    }

    #[test]
    fn a_bad_trailer_is_refused() {
        let mut file = wrap_ota(&plain_image(), "1.69");
        let last = file.len() - 1;
        file[last] ^= 0xFF;
        let check = check_firmware_file(OTA_NAME, &file, None);
        assert!(!check.is_usable);
        assert!(check.items[0].detail.contains("trailer"));
    }

    #[test]
    fn a_header_version_that_differs_from_the_name_is_refused() {
        let check = check_firmware_file(OTA_NAME, &wrap_ota(&plain_image(), "1.70"), None);
        assert!(!check.is_usable);
    }

    #[test]
    fn a_short_header_version_matches_the_name() {
        let check = check_firmware_file("P21939V400-52488-1.70.bin", &wrap_ota(&plain_image(), "1.7"), None);
        assert!(check.is_usable, "{:?}", check.items);
    }

    #[test]
    fn the_wrong_model_is_refused() {
        let check = check_firmware_file("P21887V400-52347-1.70.bin", &plain_image(), Some("P16S100A-52488-1.70"));
        assert!(!check.is_usable);
    }

    #[test]
    fn a_bad_vector_table_is_refused() {
        let mut image = plain_image();
        image[4..8].copy_from_slice(&0x0800_1000u32.to_le_bytes());
        assert!(!check_firmware_file("P21939V400-52488-1.70.bin", &image, None).is_usable);
        let mut image = plain_image();
        image[0..4].copy_from_slice(&0x0800_0000u32.to_le_bytes());
        assert!(!check_firmware_file("P21939V400-52488-1.70.bin", &image, None).is_usable);
    }

    #[test]
    fn blank_and_odd_sized_images_are_refused() {
        let mut image = plain_image();
        image.push(0);
        assert!(!check_firmware_file("P21939V400-52488-1.70.bin", &image, None).is_usable);
        assert!(!check_firmware_file("P21939V400-52488-1.70.bin", &vec![0xFF; 1024], None).is_usable);
    }

    #[test]
    fn a_file_without_a_model_code_is_refused() {
        assert!(!check_firmware_file("app.bin", &plain_image(), None).is_usable);
    }
}
