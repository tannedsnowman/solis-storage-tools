//! Calibration, capacity, clock, control, serial numbers and the history log. No Tauri types here.
//! Command layouts: `OT057_HL_UART_HS001_V17.cs` (PBmsLVTools) and
//! docs/protocol/settings-calibration-firmware.md sections 3 and 4.
//!
//! Every builder checks its input with our own limits; nothing here sends unless asked.

use std::fmt::Write as _;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::pace_commands::{self, AlarmData, AnalogData, ItemState};
use crate::pace_frame;
use crate::serial_link::SerialLink;

pub const CID2_CONTROL_CATEGORY: u8 = 0x99;
pub const CID2_CHARGE_MOSFET: u8 = 0x9A;
pub const CID2_DISCHARGE_MOSFET: u8 = 0x9B;
pub const CID2_SLEEP: u8 = 0x9C;
pub const CID2_READ_HISTORY_RECORD: u8 = 0xA1;
pub const CID2_INTERMITTENT_CHARGE_LIMIT: u8 = 0xA5;
pub const CID2_READ_CAPACITY: u8 = 0xA6;
pub const CID2_SET_CAPACITY: u8 = 0xA7;
pub const CID2_CALIBRATE_CELL_REFERENCE: u8 = 0xA9;
pub const CID2_CALIBRATE_ZERO_CURRENT: u8 = 0xAA;
pub const CID2_CALIBRATE_DISCHARGE_CURRENT: u8 = 0xAB;
pub const CID2_CALIBRATE_CHARGE_CURRENT: u8 = 0xAC;
pub const CID2_CALIBRATE_PACK_VOLTAGE: u8 = 0xAD;
pub const CID2_READ_CLOCK: u8 = 0xB1;
pub const CID2_SET_CLOCK: u8 = 0xB2;
pub const CID2_CLEAR_HISTORY: u8 = 0xB3;
pub const CID2_SET_BMS_SERIAL_NUMBER: u8 = 0xC3;
pub const CID2_SET_PACK_SERIAL_NUMBER: u8 = 0xC4;

const WRITE_REPLY_TIMEOUT: Duration = Duration::from_millis(1500);
const READ_REPLY_TIMEOUT: Duration = Duration::from_millis(800);
const READ_ATTEMPTS: usize = 3;
/// A short gap before a retry, so the pack has finished with the last request (e.g. a live poll).
const PAUSE_BEFORE_RETRY: Duration = Duration::from_millis(150);

/// A calibration value may differ from the pack's own reading by this much (catches typos and wrong units).
const MAXIMUM_VOLTAGE_CORRECTION_PERCENT: f64 = 5.0;
const MAXIMUM_CURRENT_CORRECTION_PERCENT: f64 = 20.0;
/// Current calibration needs a real current flowing in the right direction.
const MINIMUM_CALIBRATION_CURRENT_MA: i32 = 2000;
/// Zero calibration only when (almost) nothing flows.
const MAXIMUM_ZERO_CALIBRATION_CURRENT_MA: i32 = 3000;
const PACK_VOLTAGE_RANGE_MV: (u32, u32) = (10_000, 65_000);
const CELL_VOLTAGE_RANGE_MV: (u32, u32) = (2000, 4500);
/// u16 in 10 mA steps.
const MAXIMUM_CURRENT_MA: u32 = 655_350;
/// u16 in 10 mAh steps.
const MAXIMUM_CAPACITY_MAH: u32 = 655_350;
/// Full capacity may be a little above design (new cells), not more.
const MAXIMUM_FULL_TO_DESIGN_PERCENT: u32 = 120;
/// PBmsTools offers 75–96 % for A5.
const INTERMITTENT_CHARGE_LIMIT_RANGE_PERCENT: (u8, u8) = (75, 96);
const SERIAL_NUMBER_LENGTH: usize = 20;
/// Stops a history read that never ends.
pub const MAXIMUM_HISTORY_RECORDS: usize = 5000;

// --- Calibration ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CalibrationTarget {
    PackVoltage,
    CellReference,
    ChargeCurrent,
    DischargeCurrent,
    ZeroCurrent,
}

impl CalibrationTarget {
    pub fn cid2(self) -> u8 {
        match self {
            Self::PackVoltage => CID2_CALIBRATE_PACK_VOLTAGE,
            Self::CellReference => CID2_CALIBRATE_CELL_REFERENCE,
            Self::ChargeCurrent => CID2_CALIBRATE_CHARGE_CURRENT,
            Self::DischargeCurrent => CID2_CALIBRATE_DISCHARGE_CURRENT,
            Self::ZeroCurrent => CID2_CALIBRATE_ZERO_CURRENT,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::PackVoltage => "Pack voltage",
            Self::CellReference => "Cell reference voltage",
            Self::ChargeCurrent => "Charge current",
            Self::DischargeCurrent => "Discharge current",
            Self::ZeroCurrent => "Zero current",
        }
    }

    /// What the pack reads now for this item (mV or mA; discharge current as a positive number).
    pub fn live_reading(self, analog: &AnalogData) -> i64 {
        match self {
            Self::PackVoltage => analog.pack_voltage_mv as i64,
            Self::CellReference => average_cell_voltage_mv(analog) as i64,
            Self::ChargeCurrent | Self::ZeroCurrent => analog.current_ma as i64,
            Self::DischargeCurrent => -(analog.current_ma as i64),
        }
    }
}

fn average_cell_voltage_mv(analog: &AnalogData) -> u32 {
    let cells = &analog.cell_voltages_mv;
    if cells.is_empty() {
        return 0;
    }
    cells.iter().map(|voltage| *voltage as u32).sum::<u32>() / cells.len() as u32
}

fn percent_difference(measured: f64, reading: f64) -> f64 {
    if reading == 0.0 { f64::INFINITY } else { (measured - reading).abs() * 100.0 / reading.abs() }
}

/// The INFO for one calibration. `measured` is what the user's meter shows: mV for voltages,
/// mA for currents (discharge entered positive). Zero current ignores it and sends 0.
/// Refused when the value is out of range or too far from what the pack reads now.
pub fn build_calibration_info(target: CalibrationTarget, measured: i64, analog: &AnalogData) -> Result<Vec<u8>, String> {
    let reading = target.live_reading(analog);
    let check_range = |unit: &str, (minimum, maximum): (u32, u32)| {
        if measured < minimum as i64 || measured > maximum as i64 {
            return Err(format!("{} must be {minimum}–{maximum} {unit}, got {measured}", target.title()));
        }
        Ok(())
    };
    let check_closeness = |unit: &str, maximum_percent: f64| {
        let difference = percent_difference(measured as f64, reading as f64);
        if difference > maximum_percent {
            return Err(format!(
                "{}: {measured} {unit} is {difference:.1} % away from the pack's {reading} {unit} (limit {maximum_percent} %); check the meter and the unit",
                target.title()
            ));
        }
        Ok(())
    };
    let raw_value: u32 = match target {
        CalibrationTarget::PackVoltage => {
            check_range("mV", PACK_VOLTAGE_RANGE_MV)?;
            check_closeness("mV", MAXIMUM_VOLTAGE_CORRECTION_PERCENT)?;
            measured as u32
        }
        CalibrationTarget::CellReference => {
            check_range("mV", CELL_VOLTAGE_RANGE_MV)?;
            check_closeness("mV", MAXIMUM_VOLTAGE_CORRECTION_PERCENT)?;
            measured as u32
        }
        CalibrationTarget::ChargeCurrent | CalibrationTarget::DischargeCurrent => {
            if reading < MINIMUM_CALIBRATION_CURRENT_MA as i64 {
                let direction = if target == CalibrationTarget::ChargeCurrent { "charging" } else { "discharging" };
                return Err(format!(
                    "{}: the pack must be {direction} at {} A or more (it reads {} A)",
                    target.title(),
                    MINIMUM_CALIBRATION_CURRENT_MA / 1000,
                    analog.current_ma as f64 / 1000.0
                ));
            }
            check_range("mA", (MINIMUM_CALIBRATION_CURRENT_MA as u32, MAXIMUM_CURRENT_MA))?;
            check_closeness("mA", MAXIMUM_CURRENT_CORRECTION_PERCENT)?;
            measured as u32 / 10
        }
        CalibrationTarget::ZeroCurrent => {
            if analog.current_ma.abs() > MAXIMUM_ZERO_CALIBRATION_CURRENT_MA {
                return Err(format!(
                    "Zero current: stop charging and discharging first (the pack reads {} A, limit {} A)",
                    analog.current_ma as f64 / 1000.0,
                    MAXIMUM_ZERO_CALIBRATION_CURRENT_MA / 1000
                ));
            }
            0
        }
    };
    Ok((raw_value as u16).to_be_bytes().to_vec())
}

// --- Capacity and SOC ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapacityInfo {
    pub remaining_capacity_mah: u32,
    pub full_capacity_mah: u32,
    pub design_capacity_mah: u32,
}

/// A6 reply: remaining, full, design, each u16 in 10 mAh.
pub fn parse_capacity(info: &[u8]) -> Result<CapacityInfo, String> {
    if info.len() < 6 {
        return Err(format!("A6 reply has {} bytes, expected 6", info.len()));
    }
    let read = |index: usize| u16::from_be_bytes([info[index], info[index + 1]]) as u32 * 10;
    Ok(CapacityInfo { remaining_capacity_mah: read(0), full_capacity_mah: read(2), design_capacity_mah: read(4) })
}

pub fn check_capacity(capacity: &CapacityInfo) -> Result<(), String> {
    let CapacityInfo { remaining_capacity_mah: remaining, full_capacity_mah: full, design_capacity_mah: design } = *capacity;
    if design == 0 || design > MAXIMUM_CAPACITY_MAH {
        return Err(format!("design capacity must be 0.01–{} Ah", MAXIMUM_CAPACITY_MAH / 1000));
    }
    if full == 0 || full as u64 * 100 > design as u64 * MAXIMUM_FULL_TO_DESIGN_PERCENT as u64 {
        return Err(format!("full capacity must be above 0 and at most {MAXIMUM_FULL_TO_DESIGN_PERCENT} % of design"));
    }
    if remaining > full {
        return Err("remaining capacity cannot be above full capacity".into());
    }
    Ok(())
}

/// A7 INFO: the same layout as the A6 reply.
pub fn build_capacity_info(capacity: &CapacityInfo) -> Result<Vec<u8>, String> {
    check_capacity(capacity)?;
    Ok([capacity.remaining_capacity_mah, capacity.full_capacity_mah, capacity.design_capacity_mah]
        .iter()
        .flat_map(|value_mah| ((value_mah / 10) as u16).to_be_bytes())
        .collect())
}

/// SOC is remaining / full, so setting SOC means setting the remaining capacity.
pub fn capacity_for_state_of_charge(capacity: &CapacityInfo, state_of_charge_percent: u8) -> Result<CapacityInfo, String> {
    if state_of_charge_percent > 100 {
        return Err("SOC must be 0–100 %".into());
    }
    // Rounded to the pack's 10 mAh step.
    let remaining_capacity_mah = capacity.full_capacity_mah as u64 * state_of_charge_percent as u64 / 100 / 10 * 10;
    Ok(CapacityInfo { remaining_capacity_mah: remaining_capacity_mah as u32, ..*capacity })
}

// --- SOC from resting voltage ---

/// LFP (LiFePO4) resting cell voltage → SOC, about 25 °C. Between points the SOC is interpolated.
const LFP_RESTING_VOLTAGE_TO_STATE_OF_CHARGE: [(u16, u8); 11] = [
    (2500, 0),
    (3000, 10),
    (3200, 20),
    (3220, 30),
    (3250, 40),
    (3260, 50),
    (3270, 60),
    (3300, 70),
    (3320, 80),
    (3350, 90),
    (3400, 100),
];
/// Above this much current (either way) the pack is not resting, so its voltage is not the resting voltage.
const MAXIMUM_RESTING_CURRENT_MA: i32 = 1000;
/// Between these SOCs the LFP curve is almost flat: a few mV is many %, so the estimate is rough.
const FLAT_VOLTAGE_RANGE_PERCENT: (u8, u8) = (20, 90);

/// A SOC worked out from the resting cell voltage, for when the BMS's Ah count is wrong
/// (for example, the pack was charged on the battery side of the current shunt).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VoltageStateOfChargeEstimate {
    pub state_of_charge_percent: u8,
    pub average_cell_voltage_mv: u16,
    pub is_resting: bool,
    /// True in the flat middle of the curve, where the estimate is only rough.
    pub is_in_flat_range: bool,
}

/// SOC for one LFP resting cell voltage, from the table above.
pub fn lfp_state_of_charge_for_resting_voltage(cell_voltage_mv: u16) -> u8 {
    let table = &LFP_RESTING_VOLTAGE_TO_STATE_OF_CHARGE;
    if cell_voltage_mv <= table[0].0 {
        return table[0].1;
    }
    for pair in table.windows(2) {
        let ((low_mv, low_percent), (high_mv, high_percent)) = (pair[0], pair[1]);
        if cell_voltage_mv <= high_mv {
            let fraction = (cell_voltage_mv - low_mv) as f64 / (high_mv - low_mv) as f64;
            return (low_percent as f64 + fraction * (high_percent - low_percent) as f64).round() as u8;
        }
    }
    100
}

/// Estimates SOC from the average cell voltage. Read-only: the caller writes it with A7 if the owner agrees.
pub fn estimate_state_of_charge_from_voltage(analog: &AnalogData) -> Option<VoltageStateOfChargeEstimate> {
    if analog.cell_voltages_mv.is_empty() {
        return None;
    }
    let total_mv: u32 = analog.cell_voltages_mv.iter().map(|&voltage_mv| voltage_mv as u32).sum();
    let average_cell_voltage_mv = (total_mv / analog.cell_voltages_mv.len() as u32) as u16;
    let state_of_charge_percent = lfp_state_of_charge_for_resting_voltage(average_cell_voltage_mv);
    let (flat_low, flat_high) = FLAT_VOLTAGE_RANGE_PERCENT;
    Some(VoltageStateOfChargeEstimate {
        state_of_charge_percent,
        average_cell_voltage_mv,
        is_resting: analog.current_ma.abs() <= MAXIMUM_RESTING_CURRENT_MA,
        is_in_flat_range: state_of_charge_percent > flat_low && state_of_charge_percent < flat_high,
    })
}

/// A5: the "intermittent charge limit" (PBmsTools `SetCapacityReleasePercentage`), 75–96 %.
pub fn build_intermittent_charge_limit_info(limit_percent: u8) -> Result<Vec<u8>, String> {
    let (minimum, maximum) = INTERMITTENT_CHARGE_LIMIT_RANGE_PERCENT;
    if !(minimum..=maximum).contains(&limit_percent) {
        return Err(format!("intermittent charge limit must be {minimum}–{maximum} %"));
    }
    Ok(vec![limit_percent])
}

// --- Clock ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl ClockTime {
    pub fn to_text(&self) -> String {
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute, self.second)
    }
}

/// B1 reply and history records: `YY-2000 M D h m s`.
pub fn parse_clock(bytes: &[u8]) -> Result<ClockTime, String> {
    if bytes.len() < 6 {
        return Err(format!("clock has {} bytes, expected 6", bytes.len()));
    }
    Ok(ClockTime {
        year: 2000 + bytes[0] as u16,
        month: bytes[1],
        day: bytes[2],
        hour: bytes[3],
        minute: bytes[4],
        second: bytes[5],
    })
}

/// B2 INFO.
pub fn build_clock_info(time: &ClockTime) -> Result<Vec<u8>, String> {
    let is_valid = (2000..=2255).contains(&time.year)
        && (1..=12).contains(&time.month)
        && (1..=31).contains(&time.day)
        && time.hour < 24
        && time.minute < 60
        && time.second < 60;
    if !is_valid {
        return Err(format!("not a valid time: {}", time.to_text()));
    }
    Ok(vec![(time.year - 2000) as u8, time.month, time.day, time.hour, time.minute, time.second])
}

// --- Control ---

/// One-shot control commands. Values from `ControlCategory.cs` and the OT057 builders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlAction {
    ChargeMosfetOn,
    ChargeMosfetOff,
    DischargeMosfetOn,
    DischargeMosfetOff,
    Sleep,
    BalancingOn,
    BalancingOff,
    LedAlarmOn,
    LedAlarmOff,
    BuzzerOn,
    BuzzerOff,
    /// Clears "BMS locked" (the lockout after some alarms). PBmsTools: SystemLockDisable, behind the password "pace123".
    SystemLockOff,
    SystemLockOn,
    ClearHistory,
}

impl ControlAction {
    /// (CID2, INFO). The MOSFET commands take 0 = on, 1 = off.
    pub fn request(self) -> (u8, Vec<u8>) {
        match self {
            Self::ChargeMosfetOn => (CID2_CHARGE_MOSFET, vec![0]),
            Self::ChargeMosfetOff => (CID2_CHARGE_MOSFET, vec![1]),
            Self::DischargeMosfetOn => (CID2_DISCHARGE_MOSFET, vec![0]),
            Self::DischargeMosfetOff => (CID2_DISCHARGE_MOSFET, vec![1]),
            Self::Sleep => (CID2_SLEEP, vec![]),
            Self::BalancingOn => (CID2_CONTROL_CATEGORY, vec![0x02]),
            Self::BalancingOff => (CID2_CONTROL_CATEGORY, vec![0x03]),
            Self::LedAlarmOn => (CID2_CONTROL_CATEGORY, vec![0x06]),
            Self::LedAlarmOff => (CID2_CONTROL_CATEGORY, vec![0x07]),
            Self::BuzzerOn => (CID2_CONTROL_CATEGORY, vec![0x0C]),
            Self::BuzzerOff => (CID2_CONTROL_CATEGORY, vec![0x0D]),
            Self::SystemLockOff => (CID2_CONTROL_CATEGORY, vec![0x04]),
            Self::SystemLockOn => (CID2_CONTROL_CATEGORY, vec![0x05]),
            Self::ClearHistory => (CID2_CLEAR_HISTORY, vec![]),
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::ChargeMosfetOn => "Charge MOSFET on",
            Self::ChargeMosfetOff => "Charge MOSFET off",
            Self::DischargeMosfetOn => "Discharge MOSFET on",
            Self::DischargeMosfetOff => "Discharge MOSFET off",
            Self::Sleep => "Sleep",
            Self::BalancingOn => "Static balancing on",
            Self::BalancingOff => "Static balancing off",
            Self::LedAlarmOn => "LED alarm on",
            Self::LedAlarmOff => "LED alarm off",
            Self::BuzzerOn => "Buzzer alarm on",
            Self::BuzzerOff => "Buzzer alarm off",
            Self::SystemLockOff => "Unlock BMS (system lock off)",
            Self::SystemLockOn => "Lock BMS (system lock on)",
            Self::ClearHistory => "Clear history",
        }
    }

    /// For the system lock: whether 0x44 control flag SYSTEM_LOCK_CONTROL_FLAG should be set afterwards.
    /// The pack (P16S100A 1.70, tested 2026-12-08) does not reply to an unlock when it is already unlocked.
    pub fn expected_system_lock(self) -> Option<bool> {
        match self {
            Self::SystemLockOn => Some(true),
            Self::SystemLockOff => Some(false),
            _ => None,
        }
    }
}

/// Bit in the 0x44 control flags that is set while the system lock is on (seen on COM8: 05 sets it, 04 clears it).
pub const SYSTEM_LOCK_CONTROL_FLAG: u8 = 0x40;

// --- Serial numbers ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SerialNumberKind {
    Bms,
    Pack,
}

/// C3 (BMS) / C4 (pack): the SN as ASCII, padded with zeros to 20 bytes (as PBmsTools for ≤ 20 chars).
pub fn build_serial_number_request(kind: SerialNumberKind, serial_number: &str) -> Result<(u8, Vec<u8>), String> {
    let serial_number = serial_number.trim();
    if serial_number.is_empty() || serial_number.len() > SERIAL_NUMBER_LENGTH {
        return Err(format!("the serial number must be 1–{SERIAL_NUMBER_LENGTH} characters"));
    }
    if !serial_number.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_') {
        return Err("the serial number may hold only letters, digits, - and _".into());
    }
    let mut info = serial_number.as_bytes().to_vec();
    info.resize(SERIAL_NUMBER_LENGTH, 0);
    let cid2 = match kind {
        SerialNumberKind::Bms => CID2_SET_BMS_SERIAL_NUMBER,
        SerialNumberKind::Pack => CID2_SET_PACK_SERIAL_NUMBER,
    };
    Ok((cid2, info))
}

// --- History log ---

/// One A1 record (`case 161` in OT057_HL_UART_HS001_V17.cs).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryRecord {
    pub index: u16,
    pub time: String,
    pub cell_voltages_mv: Vec<u16>,
    pub temperatures_celsius: Vec<f64>,
    pub current_ma: i32,
    pub pack_voltage_mv: u32,
    pub remaining_capacity_mah: u32,
    pub full_capacity_mah: u32,
    pub alarms: Vec<String>,
    /// Bit 0 of the second reason byte = boot.
    pub is_boot_record: bool,
}

/// A1 INFO: index as u16.
pub fn build_history_request(index: u16) -> Vec<u8> {
    index.to_be_bytes().to_vec()
}

pub fn parse_history_record(index: u16, info: &[u8]) -> Result<HistoryRecord, String> {
    let mut position = 0usize;
    let read_u8 = |position: &mut usize| -> Result<u8, String> {
        let byte = *info.get(*position).ok_or(format!("history record too short at byte {position}"))?;
        *position += 1;
        Ok(byte)
    };
    let mut fields = Vec::new();
    for _ in 0..6 {
        fields.push(read_u8(&mut position)?);
    }
    let time = parse_clock(&fields)?.to_text();
    let read_u16 = |position: &mut usize| -> Result<u16, String> { Ok(u16::from_be_bytes([read_u8(position)?, read_u8(position)?])) };
    let cell_count = info.get(position).copied().ok_or("history record has no cell count")? as usize;
    position += 1;
    let cell_voltages_mv = (0..cell_count).map(|_| read_u16(&mut position)).collect::<Result<Vec<_>, _>>()?;
    let temperature_count = info.get(position).copied().ok_or("history record has no temperature count")? as usize;
    position += 1;
    let temperatures_celsius = (0..temperature_count)
        .map(|_| read_u16(&mut position).map(|raw| (raw as f64 - 2730.0) / 10.0))
        .collect::<Result<Vec<_>, _>>()?;
    let current_ma = read_u16(&mut position)? as i16 as i32 * 10;
    let pack_voltage_mv = read_u16(&mut position)? as u32;
    let remaining_capacity_mah = read_u16(&mut position)? as u32 * 10;
    let full_capacity_mah = read_u16(&mut position)? as u32 * 10;
    let mut status = [0u8; 5];
    for byte in status.iter_mut() {
        *byte = info.get(position).copied().ok_or("history record has no status bytes")?;
        position += 1;
    }
    // Optional tail: instruction flags (MOSFETs; PBmsTools passes it as `status3` of `GetProtectStr`),
    // two skipped bytes, fault 2, fault 3, two reason bytes. Records hold no protection 3.
    let optional = |offset: usize| info.get(position + offset).copied().unwrap_or(0);
    let alarm_data = AlarmData {
        cell_states: Vec::new(),
        temperature_states: Vec::new(),
        charge_current_state: ItemState::Normal,
        pack_voltage_state: ItemState::Normal,
        discharge_current_state: ItemState::Normal,
        protection_flags_1: status[0],
        protection_flags_2: status[1],
        instruction_flags: optional(0),
        control_flags: 0,
        fault_flags_1: status[2],
        balancing_flags: 0,
        warning_flags_1: status[3],
        warning_flags_2: status[4],
        fault_flags_2: optional(3),
        protection_flags_3: 0,
        fault_flags_3: optional(4),
    };
    Ok(HistoryRecord {
        index,
        time,
        cell_voltages_mv,
        temperatures_celsius,
        current_ma,
        pack_voltage_mv,
        remaining_capacity_mah,
        full_capacity_mah,
        alarms: pace_commands::list_active_alarms(&alarm_data).iter().map(|alarm| alarm.text.to_string()).collect(),
        is_boot_record: optional(6) & 0x01 != 0,
    })
}

pub fn history_csv(records: &[HistoryRecord]) -> String {
    let cell_count = records.iter().map(|record| record.cell_voltages_mv.len()).max().unwrap_or(0);
    let temperature_count = records.iter().map(|record| record.temperatures_celsius.len()).max().unwrap_or(0);
    let mut text = String::from("Index,Time,Pack voltage (V),Current (A),Remaining (Ah),Full (Ah)");
    for cell in 1..=cell_count {
        let _ = write!(text, ",Cell {cell} (mV)");
    }
    for sensor in 1..=temperature_count {
        let _ = write!(text, ",Temperature {sensor} (°C)");
    }
    text.push_str(",Alarms,Boot\r\n");
    for record in records {
        let _ = write!(
            text,
            "{},{},{:.3},{:.2},{:.2},{:.2}",
            record.index,
            record.time,
            record.pack_voltage_mv as f64 / 1000.0,
            record.current_ma as f64 / 1000.0,
            record.remaining_capacity_mah as f64 / 1000.0,
            record.full_capacity_mah as f64 / 1000.0
        );
        for cell in 0..cell_count {
            text.push(',');
            if let Some(voltage) = record.cell_voltages_mv.get(cell) {
                let _ = write!(text, "{voltage}");
            }
        }
        for sensor in 0..temperature_count {
            text.push(',');
            if let Some(temperature) = record.temperatures_celsius.get(sensor) {
                let _ = write!(text, "{temperature:.1}");
            }
        }
        let _ = write!(text, ",\"{}\",{}\r\n", record.alarms.join("; "), if record.is_boot_record { "yes" } else { "" });
    }
    text
}

// --- I/O ---

/// Sends a read (up to `READ_ATTEMPTS` times) and returns the INFO of an RTN 0 reply.
pub fn read_info(link: &mut SerialLink, address: u8, cid2: u8, request_info: &[u8]) -> Result<Vec<u8>, String> {
    let mut problem = String::from("no reply");
    for attempt in 0..READ_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(PAUSE_BEFORE_RETRY);
        }
        let (raw, frame) = link.request_pace(address, cid2, request_info, READ_REPLY_TIMEOUT);
        let Some(frame) = frame else {
            if !raw.is_empty() {
                problem = format!("{} bytes but no valid frame: {}", raw.len(), String::from_utf8_lossy(&raw[..raw.len().min(80)]).trim());
            }
            continue;
        };
        match pace_frame::parse_reply(&frame) {
            Ok(reply) if reply.return_code == 0 => return Ok(reply.info),
            Ok(reply) => problem = format!("answered {}", pace_frame::return_code_text(reply.return_code)),
            Err(error) => problem = format!("bad frame: {error}"),
        }
    }
    Err(format!("{cid2:#04X}: {problem}"))
}

/// WRITES one command, once (never repeated), and requires RTN 0.
pub fn send_write(link: &mut SerialLink, address: u8, cid2: u8, info: &[u8]) -> Result<(), String> {
    let (_raw, frame) = link.request_pace(address, cid2, info, WRITE_REPLY_TIMEOUT);
    let reply = pace_frame::parse_reply(&frame.ok_or(format!("no reply to {cid2:02X}"))?)?;
    if reply.return_code != 0 {
        return Err(format!("{cid2:02X} refused: {}", pace_frame::return_code_text(reply.return_code)));
    }
    Ok(())
}

pub fn read_capacity(link: &mut SerialLink, address: u8) -> Result<CapacityInfo, String> {
    parse_capacity(&read_info(link, address, CID2_READ_CAPACITY, &[])?)
}

pub fn read_clock(link: &mut SerialLink, address: u8) -> Result<ClockTime, String> {
    parse_clock(&read_info(link, address, CID2_READ_CLOCK, &[])?)
}

/// Reads one history record (read-only). `Ok(None)`: past the end of the log
/// (an empty reply, or a refused one after record 0, as some firmware does).
pub fn read_history_record(link: &mut SerialLink, address: u8, index: u16) -> Result<Option<HistoryRecord>, String> {
    match read_info(link, address, CID2_READ_HISTORY_RECORD, &build_history_request(index)) {
        Ok(info) if info.is_empty() => Ok(None),
        Ok(info) => parse_history_record(index, &info).map(Some).map_err(|problem| format!("record {index}: {problem}")),
        Err(_) if index > 0 => Ok(None),
        Err(problem) => Err(problem),
    }
}

/// Reads records 0, 1, 2… until the end of the log (read-only).
/// `on_record` sees each one as it arrives; return `false` from it to stop.
pub fn read_history(
    link: &mut SerialLink,
    address: u8,
    on_record: &mut dyn FnMut(&HistoryRecord) -> bool,
) -> (Vec<HistoryRecord>, Option<String>) {
    let mut records = Vec::new();
    for index in 0..MAXIMUM_HISTORY_RECORDS as u16 {
        match read_history_record(link, address, index) {
            Ok(Some(record)) => {
                let should_continue = on_record(&record);
                records.push(record);
                if !should_continue {
                    break;
                }
            }
            Ok(None) => break,
            Err(problem) => return (records, Some(problem)),
        }
    }
    (records, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_info(name: &str) -> Vec<u8> {
        let text = std::fs::read_to_string(format!("{}/tests/fixtures/{name}.txt", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let line = text.lines().find(|line| line.starts_with("raw ")).unwrap();
        let frame = line.trim_start_matches("raw ").replace("\\r", "\r");
        pace_frame::parse_reply(frame.as_bytes()).unwrap().info
    }

    fn fixture_analog() -> AnalogData {
        pace_commands::parse_analog(&fixture_info("42")).unwrap()
    }

    fn analog_with_current(current_ma: i32) -> AnalogData {
        AnalogData { current_ma, ..fixture_analog() }
    }

    #[test]
    fn maps_lfp_resting_voltage_to_state_of_charge() {
        assert_eq!(lfp_state_of_charge_for_resting_voltage(2000), 0);
        assert_eq!(lfp_state_of_charge_for_resting_voltage(2500), 0);
        assert_eq!(lfp_state_of_charge_for_resting_voltage(2750), 5);
        assert_eq!(lfp_state_of_charge_for_resting_voltage(3260), 50);
        assert_eq!(lfp_state_of_charge_for_resting_voltage(3375), 95);
        assert_eq!(lfp_state_of_charge_for_resting_voltage(3400), 100);
        assert_eq!(lfp_state_of_charge_for_resting_voltage(3600), 100);
    }

    #[test]
    fn estimates_state_of_charge_from_voltage() {
        let full = AnalogData { cell_voltages_mv: vec![3400, 3420, 3410, 3410], current_ma: 200, ..fixture_analog() };
        let estimate = estimate_state_of_charge_from_voltage(&full).unwrap();
        assert_eq!(estimate.average_cell_voltage_mv, 3410);
        assert_eq!(estimate.state_of_charge_percent, 100);
        assert!(estimate.is_resting);
        assert!(!estimate.is_in_flat_range);

        let middle = AnalogData { cell_voltages_mv: vec![3260; 16], current_ma: -5000, ..fixture_analog() };
        let estimate = estimate_state_of_charge_from_voltage(&middle).unwrap();
        assert_eq!(estimate.state_of_charge_percent, 50);
        assert!(!estimate.is_resting);
        assert!(estimate.is_in_flat_range);

        let no_cells = AnalogData { cell_voltages_mv: vec![], ..fixture_analog() };
        assert!(estimate_state_of_charge_from_voltage(&no_cells).is_none());
    }

    #[test]
    fn parses_the_test_pack_capacity() {
        let capacity = parse_capacity(&fixture_info("A6")).unwrap();
        assert_eq!(
            capacity,
            CapacityInfo { remaining_capacity_mah: 29_910, full_capacity_mah: 100_800, design_capacity_mah: 105_000 }
        );
        assert_eq!(build_capacity_info(&capacity).unwrap(), fixture_info("A6"));
    }

    #[test]
    fn refuses_impossible_capacities() {
        let capacity = parse_capacity(&fixture_info("A6")).unwrap();
        assert!(build_capacity_info(&CapacityInfo { remaining_capacity_mah: 200_000, ..capacity }).is_err());
        assert!(build_capacity_info(&CapacityInfo { full_capacity_mah: 0, ..capacity }).is_err());
        assert!(build_capacity_info(&CapacityInfo { full_capacity_mah: 200_000, remaining_capacity_mah: 0, ..capacity }).is_err());
    }

    #[test]
    fn soc_sets_the_remaining_capacity() {
        let capacity = parse_capacity(&fixture_info("A6")).unwrap();
        let changed = capacity_for_state_of_charge(&capacity, 50).unwrap();
        assert_eq!(changed.remaining_capacity_mah, 50_400);
        assert_eq!(changed.full_capacity_mah, capacity.full_capacity_mah);
        assert!(capacity_for_state_of_charge(&capacity, 101).is_err());
    }

    #[test]
    fn parses_and_builds_the_clock() {
        let time = parse_clock(&fixture_info("B1")).unwrap();
        assert_eq!(time.to_text(), "2026-10-29 16:37:32");
        assert_eq!(build_clock_info(&time).unwrap(), fixture_info("B1"));
        assert!(build_clock_info(&ClockTime { month: 13, ..time }).is_err());
    }

    #[test]
    fn pack_voltage_calibration_sends_mv() {
        let analog = fixture_analog();
        assert_eq!(analog.pack_voltage_mv, 51_404);
        assert_eq!(build_calibration_info(CalibrationTarget::PackVoltage, 51_500, &analog).unwrap(), 51_500u16.to_be_bytes());
        // 51.7 typed as volts, or a value 10 % off, is refused.
        assert!(build_calibration_info(CalibrationTarget::PackVoltage, 52, &analog).is_err());
        assert!(build_calibration_info(CalibrationTarget::PackVoltage, 46_000, &analog).is_err());
    }

    #[test]
    fn cell_reference_calibration_checks_the_average_cell() {
        let analog = fixture_analog();
        assert_eq!(build_calibration_info(CalibrationTarget::CellReference, 3230, &analog).unwrap(), 3230u16.to_be_bytes());
        assert!(build_calibration_info(CalibrationTarget::CellReference, 3600, &analog).is_err());
    }

    #[test]
    fn current_calibration_needs_current_in_the_right_direction() {
        let charging = analog_with_current(20_000);
        assert_eq!(build_calibration_info(CalibrationTarget::ChargeCurrent, 20_500, &charging).unwrap(), 2050u16.to_be_bytes());
        assert!(build_calibration_info(CalibrationTarget::DischargeCurrent, 20_500, &charging).is_err());
        let discharging = analog_with_current(-30_000);
        assert_eq!(build_calibration_info(CalibrationTarget::DischargeCurrent, 29_000, &discharging).unwrap(), 2900u16.to_be_bytes());
        assert!(build_calibration_info(CalibrationTarget::DischargeCurrent, 40_000, &discharging).is_err());
        assert!(build_calibration_info(CalibrationTarget::ChargeCurrent, 20_000, &fixture_analog()).is_err());
    }

    #[test]
    fn zero_current_needs_a_quiet_pack() {
        assert_eq!(build_calibration_info(CalibrationTarget::ZeroCurrent, 0, &analog_with_current(-400)).unwrap(), vec![0, 0]);
        assert!(build_calibration_info(CalibrationTarget::ZeroCurrent, 0, &analog_with_current(-10_000)).is_err());
    }

    #[test]
    fn control_requests_match_pbmstools() {
        assert_eq!(ControlAction::ChargeMosfetOff.request(), (0x9A, vec![1]));
        assert_eq!(ControlAction::DischargeMosfetOn.request(), (0x9B, vec![0]));
        assert_eq!(ControlAction::BalancingOn.request(), (0x99, vec![0x02]));
        assert_eq!(ControlAction::BuzzerOff.request(), (0x99, vec![0x0D]));
        assert_eq!(ControlAction::SystemLockOff.request(), (0x99, vec![0x04]));
        assert_eq!(ControlAction::SystemLockOn.request(), (0x99, vec![0x05]));
        assert_eq!(ControlAction::Sleep.request(), (0x9C, vec![]));
        assert_eq!(ControlAction::ClearHistory.request(), (0xB3, vec![]));
    }

    #[test]
    fn serial_numbers_are_padded_to_20_bytes() {
        let (cid2, info) = build_serial_number_request(SerialNumberKind::Pack, "4060050264100191").unwrap();
        assert_eq!(cid2, 0xC4);
        assert_eq!(info.len(), 20);
        assert_eq!(&info[..16], b"4060050264100191");
        assert!(info[16..].iter().all(|byte| *byte == 0));
        assert!(build_serial_number_request(SerialNumberKind::Bms, "").is_err());
        assert!(build_serial_number_request(SerialNumberKind::Bms, "123456789012345678901").is_err());
        assert!(build_serial_number_request(SerialNumberKind::Bms, "SN 1").is_err());
    }

    #[test]
    fn intermittent_charge_limit_is_75_to_96() {
        assert_eq!(build_intermittent_charge_limit_info(90).unwrap(), vec![90]);
        assert!(build_intermittent_charge_limit_info(50).is_err());
    }

    fn sample_history_info() -> Vec<u8> {
        let mut info = vec![26, 10, 29, 16, 37, 32, 2];
        info.extend_from_slice(&3300u16.to_be_bytes());
        info.extend_from_slice(&3310u16.to_be_bytes());
        info.push(1);
        info.extend_from_slice(&2980u16.to_be_bytes()); // 25.0 °C
        info.extend_from_slice(&(-150i16 as u16).to_be_bytes()); // −1.5 A
        info.extend_from_slice(&6610u16.to_be_bytes());
        info.extend_from_slice(&5000u16.to_be_bytes());
        info.extend_from_slice(&10_080u16.to_be_bytes());
        // protection 1 (cell under-voltage), protection 2, fault 1, warning 1, warning 2.
        info.extend_from_slice(&[0x02, 0, 0, 0, 0x80]);
        // instruction (both MOSFETs on), two skipped, fault 2, fault 3, reason 1, reason 2 (boot).
        info.extend_from_slice(&[0x06, 0, 0, 0, 0, 0, 0x01]);
        info
    }

    #[test]
    fn parses_a_history_record() {
        let record = parse_history_record(3, &sample_history_info()).unwrap();
        assert_eq!(record.time, "2026-10-29 16:37:32");
        assert_eq!(record.cell_voltages_mv, vec![3300, 3310]);
        assert_eq!(record.temperatures_celsius, vec![25.0]);
        assert_eq!((record.current_ma, record.pack_voltage_mv), (-1500, 6610));
        assert_eq!((record.remaining_capacity_mah, record.full_capacity_mah), (50_000, 100_800));
        assert_eq!(record.alarms, vec!["Cell under-voltage", "SOC low"]);
        assert!(record.is_boot_record);
        let csv = history_csv(&[record]);
        assert!(csv.starts_with("Index,Time,Pack voltage (V),Current (A),Remaining (Ah),Full (Ah),Cell 1 (mV),Cell 2 (mV),Temperature 1 (°C),Alarms,Boot\r\n"));
        assert!(csv.contains("3,2026-10-29 16:37:32,6.610,-1.50,50.00,100.80,3300,3310,25.0,\"Cell under-voltage; SOC low\",yes\r\n"));
    }

    #[test]
    fn parses_the_test_pack_history_record() {
        let record = parse_history_record(0, &fixture_info("A1")).unwrap();
        assert_eq!(record.time, "2026-10-28 15:32:13");
        assert_eq!(record.cell_voltages_mv.len(), 16);
        assert_eq!(record.cell_voltages_mv[0], 3138);
        assert_eq!(record.temperatures_celsius.len(), 6);
        assert_eq!((record.current_ma, record.pack_voltage_mv), (0, 50_072));
        assert_eq!((record.remaining_capacity_mah, record.full_capacity_mah), (0, 100_800));
        assert_eq!(record.alarms, vec!["SOC low"]);
        assert!(!record.is_boot_record);
    }

    #[test]
    fn a_short_history_record_is_still_read() {
        let mut info = sample_history_info();
        info.truncate(info.len() - 7);
        let record = parse_history_record(0, &info).unwrap();
        assert!(!record.is_boot_record);
        info.truncate(10);
        assert!(parse_history_record(0, &info).is_err());
    }
}
