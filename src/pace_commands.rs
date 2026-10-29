//! Typed `~` reads and their parsers. No I/O here.
//! Layouts: docs/protocol/pace-serial-protocol.md section 3.

use serde::Serialize;

pub const CID2_ANALOG: u8 = 0x42;
pub const CID2_ALARMS: u8 = 0x44;
pub const CID2_CELL_OVER_VOLTAGE: u8 = 0xD1;
pub const CID2_CELL_UNDER_VOLTAGE: u8 = 0xD3;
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
    pub state_of_health_percent: Option<u8>,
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
    let state_of_charge_percent = reader.read_u8().ok().map(|percent| percent.min(100));
    // OT057 tail: total charge and discharge counters (2 × u32, units unknown), then SOH.
    let has_counters = (0..4).all(|_| reader.read_u16().is_ok());
    let state_of_health_percent = if has_counters { reader.read_u8().ok().map(|percent| percent.min(100)) } else { None };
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
        state_of_health_percent,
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

/// One item's state in 0x44: 0 normal, 1 low, 2 high, anything else a fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ItemState {
    Normal,
    Low,
    High,
    Other,
}

impl ItemState {
    fn from_byte(byte: u8) -> Self {
        match byte {
            0 => Self::Normal,
            1 => Self::Low,
            2 => Self::High,
            _ => Self::Other,
        }
    }
}

/// The 0x44 reply (OT057 layout, `C_0x44_PACKAlarms` in OT057_HL_UART_HS001_V17.cs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlarmData {
    pub cell_states: Vec<ItemState>,
    pub temperature_states: Vec<ItemState>,
    pub charge_current_state: ItemState,
    pub pack_voltage_state: ItemState,
    pub discharge_current_state: ItemState,
    pub protection_flags_1: u8,
    pub protection_flags_2: u8,
    pub instruction_flags: u8,
    pub control_flags: u8,
    pub fault_flags_1: u8,
    /// Bit n = cell n+1 is balancing.
    pub balancing_flags: u16,
    pub warning_flags_1: u8,
    pub warning_flags_2: u8,
    pub fault_flags_2: u8,
    pub protection_flags_3: u8,
    pub fault_flags_3: u8,
}

pub fn parse_alarms(info: &[u8]) -> Result<AlarmData, String> {
    let mut reader = InfoReader::new(info);
    let _info_flag = reader.read_u8()?;
    let _pack_number = reader.read_u8()?;
    let cell_count = reader.read_u8()? as usize;
    let cell_states = (0..cell_count).map(|_| reader.read_u8().map(ItemState::from_byte)).collect::<Result<Vec<_>, _>>()?;
    let temperature_count = reader.read_u8()? as usize;
    let temperature_states =
        (0..temperature_count).map(|_| reader.read_u8().map(ItemState::from_byte)).collect::<Result<Vec<_>, _>>()?;
    let charge_current_state = ItemState::from_byte(reader.read_u8()?);
    let pack_voltage_state = ItemState::from_byte(reader.read_u8()?);
    let discharge_current_state = ItemState::from_byte(reader.read_u8()?);
    let protection_flags_1 = reader.read_u8()?;
    let protection_flags_2 = reader.read_u8()?;
    let instruction_flags = reader.read_u8()?;
    let control_flags = reader.read_u8()?;
    let fault_flags_1 = reader.read_u8()?;
    let balancing_cells_1_to_8 = reader.read_u8()?;
    let balancing_cells_9_to_16 = reader.read_u8()?;
    let warning_flags_1 = reader.read_u8()?;
    let warning_flags_2 = reader.read_u8()?;
    // Older firmware stops here; the missing bytes read as 0.
    let fault_flags_2 = reader.read_u8().unwrap_or(0);
    let protection_flags_3 = reader.read_u8().unwrap_or(0);
    let _active_balancing_cells_1_to_8 = reader.read_u8();
    let _active_balancing_cells_9_to_16 = reader.read_u8();
    let fault_flags_3 = reader.read_u8().unwrap_or(0);
    Ok(AlarmData {
        cell_states,
        temperature_states,
        charge_current_state,
        pack_voltage_state,
        discharge_current_state,
        protection_flags_1,
        protection_flags_2,
        instruction_flags,
        control_flags,
        fault_flags_1,
        balancing_flags: u16::from_le_bytes([balancing_cells_1_to_8, balancing_cells_9_to_16]),
        warning_flags_1,
        warning_flags_2,
        fault_flags_2,
        protection_flags_3,
        fault_flags_3,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum AlarmSeverity {
    Protection,
    Warning,
    Fault,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActiveAlarm {
    pub text: &'static str,
    pub severity: AlarmSeverity,
}

/// (bit mask, text) per flag byte, in the order of `GetProtectStr` / `GetAlarmStr` / `GetFaultStr` (OT057 V17).
const PROTECTION_1_TEXTS: [(u8, &str); 8] = [
    (0x80, "Charger over-voltage"),
    (0x40, "Short circuit"),
    (0x20, "Discharge over-current"),
    (0x10, "Charge over-current"),
    (0x08, "Pack under-voltage"),
    (0x04, "Pack over-voltage"),
    (0x02, "Cell under-voltage"),
    (0x01, "Cell over-voltage"),
];
const PROTECTION_2_TEXTS: [(u8, &str); 7] = [
    (0x40, "Ambient under-temperature"),
    (0x20, "Ambient over-temperature"),
    (0x10, "MOSFET over-temperature"),
    (0x08, "Discharge under-temperature"),
    (0x04, "Charge under-temperature"),
    (0x02, "Discharge over-temperature"),
    (0x01, "Charge over-temperature"),
];
const WARNING_1_TEXTS: [(u8, &str); 7] = [
    (0x40, "Cell voltage difference"),
    (0x20, "Discharge over-current"),
    (0x10, "Charge over-current"),
    (0x08, "Pack under-voltage"),
    (0x04, "Pack over-voltage"),
    (0x02, "Cell under-voltage"),
    (0x01, "Cell over-voltage"),
];
const WARNING_2_TEXTS: [(u8, &str); 8] = [
    (0x80, "SOC low"),
    (0x40, "MOSFET over-temperature"),
    (0x20, "Ambient under-temperature"),
    (0x10, "Ambient over-temperature"),
    (0x08, "Discharge under-temperature"),
    (0x04, "Charge under-temperature"),
    (0x02, "Discharge over-temperature"),
    (0x01, "Charge over-temperature"),
];
const FAULT_1_TEXTS: [(u8, &str); 8] = [
    (0x80, "Heater fault"),
    (0x40, "CCB fault"),
    (0x20, "Sampling fault"),
    (0x10, "Cell fault"),
    (0x08, "Communication fault"),
    (0x04, "NTC fault"),
    (0x02, "Discharge MOSFET fault"),
    (0x01, "Charge MOSFET fault"),
];
const FAULT_2_TEXTS: [(u8, &str); 8] = [
    (0x80, "MCU over-voltage"),
    (0x40, "BMS locked"),
    (0x20, "Host/slave fault"),
    (0x10, "Trip unit fault"),
    (0x08, "Trip unit tripped"),
    (0x04, "Sense resistor fault"),
    (0x02, "Temperature difference fault"),
    (0x01, "Total voltage fault"),
];
const FAULT_3_TEXTS: [(u8, &str); 5] = [
    (0x01, "12 V fault"),
    (0x02, "Thermal runaway fault"),
    (0x04, "Heater short circuit"),
    (0x08, "SOH fault"),
    (0x10, "Short circuit lock"),
];

fn push_set_flags(active: &mut Vec<ActiveAlarm>, flags: u8, texts: &[(u8, &'static str)], severity: AlarmSeverity) {
    for (mask, text) in texts {
        if flags & mask != 0 {
            active.push(ActiveAlarm { text, severity });
        }
    }
}

/// Every protection, warning and fault that is set, in plain text.
pub fn list_active_alarms(alarms: &AlarmData) -> Vec<ActiveAlarm> {
    let mut active = Vec::new();
    if alarms.protection_flags_3 & 0x04 != 0 {
        active.push(ActiveAlarm { text: "Hardware over-voltage", severity: AlarmSeverity::Protection });
    }
    let is_charger_reversed = alarms.instruction_flags & 0x10 != 0;
    for (mask, text) in PROTECTION_1_TEXTS {
        if alarms.protection_flags_1 & mask != 0 {
            let text = if mask == 0x40 && is_charger_reversed { "Charger reversed" } else { text };
            active.push(ActiveAlarm { text, severity: AlarmSeverity::Protection });
        }
    }
    push_set_flags(&mut active, alarms.protection_flags_2, &PROTECTION_2_TEXTS, AlarmSeverity::Protection);
    push_set_flags(&mut active, alarms.warning_flags_1, &WARNING_1_TEXTS, AlarmSeverity::Warning);
    push_set_flags(&mut active, alarms.warning_flags_2, &WARNING_2_TEXTS, AlarmSeverity::Warning);
    if alarms.fault_flags_3 & 0x80 != 0 {
        active.push(ActiveAlarm { text: "Heating", severity: AlarmSeverity::Warning });
    }
    push_set_flags(&mut active, alarms.fault_flags_1, &FAULT_1_TEXTS, AlarmSeverity::Fault);
    push_set_flags(&mut active, alarms.fault_flags_2, &FAULT_2_TEXTS, AlarmSeverity::Fault);
    push_set_flags(&mut active, alarms.fault_flags_3, &FAULT_3_TEXTS, AlarmSeverity::Fault);
    active
}

/// Switches and states from the 0x44 instruction byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PackStatus {
    pub is_charge_mosfet_on: bool,
    pub is_discharge_mosfet_on: bool,
    pub is_current_limit_on: bool,
    pub is_heater_on: bool,
    pub is_ac_in: bool,
    pub is_fully_charged: bool,
}

pub fn read_pack_status(alarms: &AlarmData) -> PackStatus {
    PackStatus {
        is_charge_mosfet_on: alarms.instruction_flags & 0x02 != 0,
        is_discharge_mosfet_on: alarms.instruction_flags & 0x04 != 0,
        is_current_limit_on: alarms.instruction_flags & 0x01 != 0,
        is_heater_on: alarms.instruction_flags & 0x80 != 0,
        is_ac_in: alarms.instruction_flags & 0x20 != 0,
        is_fully_charged: alarms.protection_flags_2 & 0x80 != 0,
    }
}

/// One cell voltage settings group (D1 over-voltage, D3 under-voltage), OT057 13-byte layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct VoltageThresholds {
    pub alarm_mv: u16,
    pub protect_mv: u16,
    pub recover_mv: u16,
}

/// `[enable][alarm mV][protect mV][recover mV]...` (docs/protocol/settings-calibration-firmware.md).
pub fn parse_voltage_thresholds(info: &[u8]) -> Result<VoltageThresholds, String> {
    let mut reader = InfoReader::new(info);
    let _enable = reader.read_u8()?;
    Ok(VoltageThresholds { alarm_mv: reader.read_u16()?, protect_mv: reader.read_u16()?, recover_mv: reader.read_u16()? })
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
        assert_eq!(analog.state_of_health_percent, Some(100));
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

    #[test]
    fn parses_the_test_pack_alarms() {
        let alarms = parse_alarms(&fixture_info("44")).unwrap();
        assert_eq!(alarms.cell_states, vec![ItemState::Normal; 16]);
        assert_eq!(alarms.temperature_states.len(), 6);
        assert_eq!(alarms.instruction_flags, 0x06);
        assert_eq!(alarms.control_flags, 0x40);
        assert_eq!(alarms.balancing_flags, 0);
        assert_eq!(list_active_alarms(&alarms), vec![]);
        let status = read_pack_status(&alarms);
        assert!(status.is_charge_mosfet_on && status.is_discharge_mosfet_on);
        assert!(!status.is_heater_on && !status.is_current_limit_on && !status.is_fully_charged);
    }

    #[test]
    fn names_alarm_bits() {
        let mut alarms = parse_alarms(&fixture_info("44")).unwrap();
        alarms.protection_flags_1 = 0x42;
        alarms.warning_flags_2 = 0x80;
        alarms.fault_flags_1 = 0x04;
        let texts: Vec<_> = list_active_alarms(&alarms).iter().map(|alarm| (alarm.text, alarm.severity)).collect();
        assert_eq!(
            texts,
            vec![
                ("Short circuit", AlarmSeverity::Protection),
                ("Cell under-voltage", AlarmSeverity::Protection),
                ("SOC low", AlarmSeverity::Warning),
                ("NTC fault", AlarmSeverity::Fault),
            ]
        );
        alarms.instruction_flags |= 0x10;
        assert_eq!(list_active_alarms(&alarms)[0].text, "Charger reversed");
    }

    #[test]
    fn reads_balancing_bits_low_cell_first() {
        let mut info = fixture_info("44");
        // Header 3 + 16 cells + 1 + 6 temperatures + 3 + 5 flag bytes = byte 34.
        info[34] = 0x01;
        info[35] = 0x80;
        assert_eq!(parse_alarms(&info).unwrap().balancing_flags, 0x8001);
    }

    #[test]
    fn rejects_short_alarm_info() {
        assert!(parse_alarms(&[0x00, 0x01, 0x10, 0x00]).is_err());
    }

    #[test]
    fn parses_cell_voltage_thresholds() {
        let over_voltage = parse_voltage_thresholds(&fixture_info("D1")).unwrap();
        assert_eq!(over_voltage, VoltageThresholds { alarm_mv: 3550, protect_mv: 3600, recover_mv: 3500 });
        let under_voltage = parse_voltage_thresholds(&fixture_info("D3")).unwrap();
        assert_eq!(under_voltage, VoltageThresholds { alarm_mv: 2900, protect_mv: 2800, recover_mv: 2900 });
    }
}
