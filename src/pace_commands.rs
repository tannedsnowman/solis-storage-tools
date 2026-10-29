//! Typed `~` reads and their parsers. No I/O here.
//! Layouts: docs/protocol/pace-serial-protocol.md section 3.

use serde::Serialize;

pub const CID2_ANALOG: u8 = 0x42;
pub const CID2_SOFTWARE_VERSION: u8 = 0xC1;
pub const CID2_SERIAL_NUMBER: u8 = 0xC2;

const MINIMUM_CELL_VOLTAGE_MV: u16 = 1500;
const MAXIMUM_CELL_VOLTAGE_MV: u16 = 4500;
const MAXIMUM_CELL_COUNT: usize = 32;
const CELL_SUM_TOLERANCE_PERCENT: u32 = 20;

/// Reads big-endian fields from INFO one after another.
struct InfoReader<'a> {
    info: &'a [u8],
    position: usize,
}

impl<'a> InfoReader<'a> {
    fn new(info: &'a [u8]) -> Self {
        Self { info, position: 0 }
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        let byte = *self.info.get(self.position).ok_or(format!("INFO too short at byte {}", self.position))?;
        self.position += 1;
        Ok(byte)
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_be_bytes([self.read_u8()?, self.read_u8()?]))
    }
}

/// The 0x42 analog reply (the fields auto-connect and the Live tab need).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnalogData {
    pub pack_number: u8,
    pub cell_voltages_mv: Vec<u16>,
    pub temperatures_celsius: Vec<f64>,
    pub current_ma: i32,
    pub pack_voltage_mv: u32,
    pub remaining_capacity_mah: u32,
    pub full_capacity_mah: u32,
    pub cycle_count: u16,
    pub design_capacity_mah: u32,
    pub state_of_charge_percent: Option<u8>,
}

pub fn parse_analog(info: &[u8]) -> Result<AnalogData, String> {
    let mut reader = InfoReader::new(info);
    let _info_flag = reader.read_u8()?;
    let pack_number = reader.read_u8()?;
    let cell_count = reader.read_u8()? as usize;
    let cell_voltages_mv = (0..cell_count).map(|_| reader.read_u16()).collect::<Result<Vec<_>, _>>()?;
    let temperature_count = reader.read_u8()? as usize;
    let temperatures_celsius = (0..temperature_count)
        .map(|_| reader.read_u16().map(|raw| (raw as f64 - 2730.0) / 10.0))
        .collect::<Result<Vec<_>, _>>()?;
    let current_ma = reader.read_u16()? as i16 as i32 * 10;
    let pack_voltage_mv = reader.read_u16()? as u32;
    let remaining_capacity_mah = reader.read_u16()? as u32 * 10;
    let _user_defined = reader.read_u8()?;
    let full_capacity_mah = reader.read_u16()? as u32 * 10;
    let cycle_count = reader.read_u16()?;
    let design_capacity_mah = reader.read_u16()? as u32 * 10;
    let state_of_charge_percent = reader.read_u8().ok();
    Ok(AnalogData {
        pack_number,
        cell_voltages_mv,
        temperatures_celsius,
        current_ma,
        pack_voltage_mv,
        remaining_capacity_mah,
        full_capacity_mah,
        cycle_count,
        design_capacity_mah,
        state_of_charge_percent,
    })
}

/// Says why `analog` does not look like a real battery (cell count, cell range, cell sum vs pack voltage).
pub fn check_analog_is_plausible(analog: &AnalogData) -> Result<(), String> {
    let cell_count = analog.cell_voltages_mv.len();
    if cell_count == 0 || cell_count > MAXIMUM_CELL_COUNT {
        return Err(format!("{cell_count} cells"));
    }
    if let Some(cell_voltage_mv) = analog
        .cell_voltages_mv
        .iter()
        .find(|voltage| !(MINIMUM_CELL_VOLTAGE_MV..=MAXIMUM_CELL_VOLTAGE_MV).contains(voltage))
    {
        return Err(format!("cell at {cell_voltage_mv} mV"));
    }
    let cell_sum_mv: u32 = analog.cell_voltages_mv.iter().map(|voltage| *voltage as u32).sum();
    if cell_sum_mv.abs_diff(analog.pack_voltage_mv) * 100 > analog.pack_voltage_mv * CELL_SUM_TOLERANCE_PERCENT {
        return Err(format!("cell sum {cell_sum_mv} mV vs pack {} mV", analog.pack_voltage_mv));
    }
    Ok(())
}

/// ASCII text with trailing NULs and spaces removed.
pub fn parse_ascii_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim_end_matches(['\0', ' ']).to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SerialNumbers {
    pub bms_serial_number: String,
    pub pack_serial_number: String,
}

/// 0xC2: 20 chars BMS SN, then the pack SN.
pub fn parse_serial_numbers(info: &[u8]) -> SerialNumbers {
    let split = info.len().min(20);
    SerialNumbers {
        bms_serial_number: parse_ascii_text(&info[..split]),
        pack_serial_number: parse_ascii_text(&info[split..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pace_frame::{hex_to_bytes, parse_reply};

    /// INFO from the RTN 00 reply in `tests/fixtures/<cid2>.txt`.
    fn fixture_info(cid2: &str) -> Vec<u8> {
        let text = std::fs::read_to_string(format!("{}/tests/fixtures/{cid2}.txt", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let raw = text.lines().find_map(|line| line.strip_prefix("raw ")).unwrap().replace("\\r", "\r");
        parse_reply(raw.as_bytes()).unwrap().info
    }

    #[test]
    fn parses_the_test_pack_analog_data() {
        let analog = parse_analog(&fixture_info("42")).unwrap();
        assert_eq!(analog.pack_number, 1);
        assert_eq!(analog.cell_voltages_mv.len(), 16);
        assert_eq!(analog.cell_voltages_mv[0], 0x0C8D);
        assert_eq!(analog.temperatures_celsius.len(), 6);
        assert!((analog.temperatures_celsius[0] - 22.3).abs() < 0.01);
        assert_eq!(analog.current_ma, 0);
        assert_eq!(analog.pack_voltage_mv, 0xC8CC);
        assert_eq!(analog.remaining_capacity_mah, 29910);
        assert_eq!(analog.full_capacity_mah, 100800);
        assert_eq!(analog.cycle_count, 18);
        assert_eq!(analog.design_capacity_mah, 105000);
        assert_eq!(analog.state_of_charge_percent, Some(30));
        assert_eq!(check_analog_is_plausible(&analog), Ok(()));
    }

    #[test]
    fn rejects_implausible_analog_data() {
        let mut analog = parse_analog(&fixture_info("42")).unwrap();
        analog.pack_voltage_mv = 30000;
        assert!(check_analog_is_plausible(&analog).is_err());
        analog.pack_voltage_mv = 0xC8CC;
        analog.cell_voltages_mv[3] = 0;
        assert!(check_analog_is_plausible(&analog).is_err());
        analog.cell_voltages_mv.clear();
        assert!(check_analog_is_plausible(&analog).is_err());
    }

    #[test]
    fn rejects_short_analog_info() {
        assert!(parse_analog(&[0x00, 0x01, 0x10, 0x0C]).is_err());
        assert!(parse_analog(&hex_to_bytes("0001").unwrap()).is_err());
    }

    #[test]
    fn parses_version_and_serial_numbers() {
        assert_eq!(parse_ascii_text(&fixture_info("C1")), "P16S100A-52488-1.69");
        let serial_numbers = parse_serial_numbers(&fixture_info("C2"));
        assert_eq!(serial_numbers.bms_serial_number, "524881161000420S");
        assert_eq!(serial_numbers.pack_serial_number, "4060050264100191");
    }
}
