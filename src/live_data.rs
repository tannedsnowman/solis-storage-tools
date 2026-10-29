//! One poll round (0x42 + 0x44), the values the Live tab shows, and CSV rows. No Tauri types here.

use std::fmt::Write as _;
use std::time::Duration;

use serde::Serialize;

use crate::pace_commands::{self, ActiveAlarm, AlarmData, AnalogData, PackStatus, VoltageThresholds};
use crate::pace_frame;
use crate::serial_link::SerialLink;

const PACK_NUMBER: u8 = 0x01;
const POLL_REPLY_TIMEOUT: Duration = Duration::from_millis(800);
const POLL_ATTEMPTS: usize = 2;

pub const DEFAULT_POLL_INTERVAL_MS: u64 = 1000;
pub const MINIMUM_POLL_INTERVAL_MS: u64 = 300;
pub const MAXIMUM_POLL_INTERVAL_MS: u64 = 3_600_000;
/// Version and SN are re-read this often while polling.
pub const IDENTITY_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// Everything one poll round gives, plus the values worked out from it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LiveData {
    pub address: u8,
    pub analog: AnalogData,
    /// `None` if 0x44 did not answer this round.
    pub alarms: Option<AlarmData>,
    pub active_alarms: Vec<ActiveAlarm>,
    pub status: Option<PackStatus>,
    pub balancing_cells: Vec<bool>,
    /// + = charging, − = discharging.
    pub power_w: f64,
    pub lowest_cell_index: usize,
    pub highest_cell_index: usize,
    pub cell_spread_mv: u16,
    pub minutes_to_empty: Option<u32>,
    pub minutes_to_full: Option<u32>,
}

/// Works out power, min/max cell, spread and time to empty/full.
pub fn summarize(address: u8, analog: AnalogData, alarms: Option<AlarmData>) -> LiveData {
    let cells = &analog.cell_voltages_mv;
    let lowest_cell_index = (0..cells.len()).min_by_key(|&index| cells[index]).unwrap_or(0);
    // On a tie, the first cell wins (as for the lowest).
    let highest_cell_index = (0..cells.len()).max_by_key(|&index| (cells[index], std::cmp::Reverse(index))).unwrap_or(0);
    let cell_spread_mv = cells.get(highest_cell_index).zip(cells.get(lowest_cell_index)).map_or(0, |(high, low)| high - low);
    let power_w = analog.pack_voltage_mv as f64 * analog.current_ma as f64 / 1_000_000.0;
    let current_ma = analog.current_ma.unsigned_abs();
    let minutes_for = |capacity_mah: u32| (capacity_mah as u64 * 60 / current_ma as u64) as u32;
    let (minutes_to_empty, minutes_to_full) = match analog.current_ma {
        0 => (None, None),
        current if current < 0 => (Some(minutes_for(analog.remaining_capacity_mah)), None),
        _ => (None, Some(minutes_for(analog.full_capacity_mah.saturating_sub(analog.remaining_capacity_mah)))),
    };
    let balancing_cells = (0..cells.len())
        .map(|index| alarms.as_ref().is_some_and(|alarms| index < 16 && alarms.balancing_flags & (1 << index) != 0))
        .collect();
    LiveData {
        address,
        active_alarms: alarms.as_ref().map(pace_commands::list_active_alarms).unwrap_or_default(),
        status: alarms.as_ref().map(pace_commands::read_pack_status),
        alarms,
        balancing_cells,
        power_w,
        lowest_cell_index,
        highest_cell_index,
        cell_spread_mv,
        minutes_to_empty,
        minutes_to_full,
        analog,
    }
}

/// Sends a read (up to `POLL_ATTEMPTS` times) and returns the INFO of an RTN 0 reply.
fn read_info(link: &mut SerialLink, address: u8, cid2: u8, request_info: &[u8]) -> Result<Vec<u8>, String> {
    let mut problem = String::from("no reply");
    for _ in 0..POLL_ATTEMPTS {
        let (_raw, frame) = link.request_pace(address, cid2, request_info, POLL_REPLY_TIMEOUT);
        let Some(frame) = frame else { continue };
        match pace_frame::parse_reply(&frame) {
            Ok(reply) if reply.return_code == 0 => return Ok(reply.info),
            Ok(reply) => problem = format!("answered {}", pace_frame::return_code_text(reply.return_code)),
            Err(error) => problem = format!("bad frame: {error}"),
        }
    }
    Err(format!("{cid2:#04X}: {problem}"))
}

/// One poll round: 0x42 (must answer) and 0x44 (may fail).
pub fn read_live_data(link: &mut SerialLink, address: u8) -> Result<LiveData, String> {
    let analog = pace_commands::parse_analog(&read_info(link, address, pace_commands::CID2_ANALOG, &[PACK_NUMBER])?)?;
    let alarms = read_info(link, address, pace_commands::CID2_ALARMS, &[PACK_NUMBER])
        .and_then(|info| pace_commands::parse_alarms(&info))
        .ok();
    Ok(summarize(address, analog, alarms))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CellVoltageLimits {
    pub over_voltage: VoltageThresholds,
    pub under_voltage: VoltageThresholds,
}

/// Reads D1/D3 once, so the cell grid can colour each cell by how close it is to a limit.
pub fn read_cell_voltage_limits(link: &mut SerialLink, address: u8) -> Result<CellVoltageLimits, String> {
    let over_voltage = pace_commands::parse_voltage_thresholds(&read_info(link, address, pace_commands::CID2_CELL_OVER_VOLTAGE, &[])?)?;
    let under_voltage = pace_commands::parse_voltage_thresholds(&read_info(link, address, pace_commands::CID2_CELL_UNDER_VOLTAGE, &[])?)?;
    Ok(CellVoltageLimits { over_voltage, under_voltage })
}

/// Model (0xC1) and SN (0xC2, the pack SN, else the BMS SN).
pub fn read_model_and_serial_number(link: &mut SerialLink, address: u8) -> Result<(String, String), String> {
    let model = pace_commands::parse_ascii_text(&read_info(link, address, pace_commands::CID2_SOFTWARE_VERSION, &[])?);
    let serial_numbers = pace_commands::parse_serial_numbers(&read_info(link, address, pace_commands::CID2_SERIAL_NUMBER, &[])?);
    let serial_number =
        if serial_numbers.pack_serial_number.is_empty() { serial_numbers.bms_serial_number } else { serial_numbers.pack_serial_number };
    Ok((model, serial_number))
}

/// `YYYY-MM-DD hh:mm:ss` for a Unix time shifted by `utc_offset_minutes` (no time-zone crate needed).
pub fn format_timestamp(unix_seconds: i64, utc_offset_minutes: i32) -> String {
    let local_seconds = unix_seconds + utc_offset_minutes as i64 * 60;
    let days = local_seconds.div_euclid(86_400);
    let seconds_of_day = local_seconds.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let shifted_days = days + 719_468;
    let era = shifted_days.div_euclid(146_097);
    let day_of_era = shifted_days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        seconds_of_day / 3600,
        seconds_of_day / 60 % 60,
        seconds_of_day % 60
    )
}

pub fn csv_header(live: &LiveData) -> String {
    let mut header = String::from(
        "time,address,pack_voltage_V,current_A,power_W,soc_percent,soh_percent,remaining_Ah,full_Ah,cycles,\
         lowest_cell_mV,highest_cell_mV,cell_spread_mV",
    );
    for cell in 1..=live.analog.cell_voltages_mv.len() {
        let _ = write!(header, ",cell{cell}_mV");
    }
    for sensor in 1..=live.analog.temperatures_celsius.len() {
        let _ = write!(header, ",temperature{sensor}_C");
    }
    header.push_str(",charge_mosfet,discharge_mosfet,balancing_cells,alarms\n");
    header
}

pub fn csv_row(live: &LiveData, timestamp: &str) -> String {
    let analog = &live.analog;
    let cells = &analog.cell_voltages_mv;
    let optional = |value: Option<u8>| value.map(|value| value.to_string()).unwrap_or_default();
    let mut row = format!(
        "{timestamp},{},{:.3},{:.2},{:.1},{},{},{:.2},{:.2},{},{},{},{}",
        live.address,
        analog.pack_voltage_mv as f64 / 1000.0,
        analog.current_ma as f64 / 1000.0,
        live.power_w,
        optional(analog.state_of_charge_percent),
        optional(analog.state_of_health_percent),
        analog.remaining_capacity_mah as f64 / 1000.0,
        analog.full_capacity_mah as f64 / 1000.0,
        analog.cycle_count,
        cells.get(live.lowest_cell_index).copied().unwrap_or(0),
        cells.get(live.highest_cell_index).copied().unwrap_or(0),
        live.cell_spread_mv,
    );
    for voltage in cells {
        let _ = write!(row, ",{voltage}");
    }
    for temperature in &analog.temperatures_celsius {
        let _ = write!(row, ",{temperature:.1}");
    }
    let on_off = |is_on: Option<bool>| match is_on {
        Some(true) => "on",
        Some(false) => "off",
        None => "",
    };
    let balancing: Vec<String> =
        live.balancing_cells.iter().enumerate().filter(|(_, is_balancing)| **is_balancing).map(|(index, _)| (index + 1).to_string()).collect();
    let alarm_texts: Vec<&str> = live.active_alarms.iter().map(|alarm| alarm.text).collect();
    let _ = writeln!(
        row,
        ",{},{},{},{}",
        on_off(live.status.map(|status| status.is_charge_mosfet_on)),
        on_off(live.status.map(|status| status.is_discharge_mosfet_on)),
        balancing.join(" "),
        alarm_texts.join("; ")
    );
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pace_frame::parse_reply;

    fn fixture_info(cid2: &str) -> Vec<u8> {
        let text = std::fs::read_to_string(format!("{}/tests/fixtures/{cid2}.txt", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let raw = text.lines().find_map(|line| line.strip_prefix("raw ")).unwrap().replace("\\r", "\r");
        parse_reply(raw.as_bytes()).unwrap().info
    }

    fn test_pack_live_data() -> LiveData {
        let analog = pace_commands::parse_analog(&fixture_info("42")).unwrap();
        let alarms = pace_commands::parse_alarms(&fixture_info("44")).unwrap();
        summarize(1, analog, Some(alarms))
    }

    #[test]
    fn summarizes_the_test_pack() {
        let live = test_pack_live_data();
        // Cells are 0x0C88 (3208) to 0x0C8D (3213) mV; the first 3208 is cell 2.
        assert_eq!(live.lowest_cell_index, 1);
        assert_eq!(live.highest_cell_index, 0);
        assert_eq!(live.cell_spread_mv, 5);
        assert_eq!(live.power_w, 0.0);
        assert_eq!((live.minutes_to_empty, live.minutes_to_full), (None, None));
        assert_eq!(live.balancing_cells, vec![false; 16]);
        assert!(live.status.unwrap().is_charge_mosfet_on);
        assert!(live.active_alarms.is_empty());
    }

    #[test]
    fn works_out_power_and_time() {
        let mut analog = pace_commands::parse_analog(&fixture_info("42")).unwrap();
        analog.current_ma = -20_000;
        let discharging = summarize(1, analog.clone(), None);
        assert!((discharging.power_w - (-1028.08)).abs() < 0.01);
        // 29.91 Ah at 20 A = 89.7 minutes.
        assert_eq!(discharging.minutes_to_empty, Some(89));
        assert_eq!(discharging.minutes_to_full, None);
        assert!(discharging.status.is_none());
        analog.current_ma = 10_000;
        // (100.8 − 29.91) Ah at 10 A = 425.3 minutes.
        assert_eq!(summarize(1, analog, None).minutes_to_full, Some(425));
    }

    #[test]
    fn formats_timestamps() {
        assert_eq!(format_timestamp(0, 0), "1970-01-01 00:00:00");
        // 2026-10-29 12:34:56 UTC, shown at UTC+1 and UTC−5.
        assert_eq!(format_timestamp(1_793_277_296, 60), "2026-10-29 13:34:56");
        assert_eq!(format_timestamp(1_793_277_296, -300), "2026-10-29 07:34:56");
        assert_eq!(format_timestamp(951_782_400, 0), "2000-02-29 00:00:00");
    }

    #[test]
    fn writes_csv_header_and_row_with_the_same_columns() {
        let live = test_pack_live_data();
        let header = csv_header(&live);
        let row = csv_row(&live, "2026-10-29 12:00:00");
        assert_eq!(header.split(',').count(), row.split(',').count());
        assert!(header.contains(",cell16_mV,temperature1_C,"));
        assert!(row.starts_with("2026-10-29 12:00:00,1,51.404,0.00,0.0,30,100,29.91,100.80,18,3208,3213,5,3213,3208,"));
        assert!(row.ends_with(",on,on,,\n"));
    }
}
