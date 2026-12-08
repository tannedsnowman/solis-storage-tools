//! WRITES TO A BATTERY: the clock, or one calibration. Only run it with the owner's OK (AGENTS.md).
//!
//! Usage:
//! - `cargo run --example calibration_write -- COM7 <expected SN> clock` sets the pack clock to PC (local) time.
//! - `... -- COM7 <expected SN> pack-sn <new SN>` (or `bms-sn`) writes a serial number (C4 / C3).
//! - `cargo run --example calibration_write -- COM7 <expected SN> <target> <measured mV or mA>`
//!   with target PackVoltage, CellReference, ChargeCurrent, DischargeCurrent or ZeroCurrent.
//!
//! It refuses if the pack's SN is not the expected one or our checks fail, then reads back.

use std::time::Duration;

use solis_storage_tools::live_data;
use solis_storage_tools::pace_calibration::{self, CalibrationTarget, ClockTime, SerialNumberKind};
use solis_storage_tools::pace_commands;
use solis_storage_tools::pace_frame;
use solis_storage_tools::serial_link::SerialLink;

const BAUD_RATE: u32 = 9600;
const ADDRESS: u8 = 1;
const CALIBRATION_SETTLE_TIME: Duration = Duration::from_millis(1500);

/// Local time of this PC, read from PowerShell (the library has no time-zone code).
fn local_pc_time() -> Result<ClockTime, String> {
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", "Get-Date -Format 'yyyy M d H m s'"])
        .output()
        .map_err(|error| error.to_string())?;
    let parts: Vec<u16> = String::from_utf8_lossy(&output.stdout).split_whitespace().filter_map(|part| part.parse().ok()).collect();
    let [year, month, day, hour, minute, second] = parts[..] else { return Err("cannot read the PC time".into()) };
    Ok(ClockTime { year, month: month as u8, day: day as u8, hour: hour as u8, minute: minute as u8, second: second as u8 })
}

fn read_analog(link: &mut SerialLink) -> Result<pace_commands::AnalogData, String> {
    pace_commands::parse_analog(&pace_calibration::read_info(link, ADDRESS, pace_commands::CID2_ANALOG, &[1])?)
}

fn main() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (port_name, expected_serial_number, what) = match &arguments[..] {
        [port_name, serial_number, what, ..] => (port_name, serial_number, what.as_str()),
        _ => return Err("usage: calibration_write COM7 <expected SN> clock | <target> <measured>".into()),
    };

    let mut link = SerialLink::open(port_name, BAUD_RATE)?;
    let (model, serial_number) = live_data::read_model_and_serial_number(&mut link, ADDRESS)?;
    println!("Pack on {port_name}: {model}, SN {serial_number}");
    if &serial_number != expected_serial_number {
        return Err(format!("SN {serial_number} is not the expected {expected_serial_number}; nothing written"));
    }

    if what == "clock" {
        let time = local_pc_time()?;
        let info = pace_calibration::build_clock_info(&time)?;
        println!("Clock before: {}", pace_calibration::read_clock(&mut link, ADDRESS)?.to_text());
        println!("Writing B2 {info:02X?} ({})", time.to_text());
        pace_calibration::send_write(&mut link, ADDRESS, pace_calibration::CID2_SET_CLOCK, &info)?;
        println!("Clock after:  {}", pace_calibration::read_clock(&mut link, ADDRESS)?.to_text());
        return Ok(());
    }

    if what == "flags" {
        let alarms = pace_commands::parse_alarms(&pace_calibration::read_info(&mut link, ADDRESS, pace_commands::CID2_ALARMS, &[1])?)?;
        println!(
            "instruction {:#04X}, control {:#04X}, fault 1/2/3 {:#04X}/{:#04X}/{:#04X}",
            alarms.instruction_flags, alarms.control_flags, alarms.fault_flags_1, alarms.fault_flags_2, alarms.fault_flags_3
        );
        return Ok(());
    }

    if let Some(action) = match what {
        "lock-on" => Some(pace_calibration::ControlAction::SystemLockOn),
        "lock-off" => Some(pace_calibration::ControlAction::SystemLockOff),
        _ => None,
    } {
        let show_alarms = |link: &mut SerialLink, when: &str| -> Result<(), String> {
            let alarms = pace_commands::parse_alarms(&pace_calibration::read_info(link, ADDRESS, pace_commands::CID2_ALARMS, &[1])?)?;
            let texts: Vec<&str> = pace_commands::list_active_alarms(&alarms).iter().map(|alarm| alarm.text).collect();
            println!(
                "{when}: instruction {:#04X}, control {:#04X}, fault 1/2/3 {:#04X}/{:#04X}/{:#04X}, alarms {texts:?}",
                alarms.instruction_flags, alarms.control_flags, alarms.fault_flags_1, alarms.fault_flags_2, alarms.fault_flags_3
            );
            Ok(())
        };
        show_alarms(&mut link, "Before")?;
        let (cid2, info) = action.request();
        println!("Writing {cid2:02X} {} ({})", pace_frame::bytes_to_hex(&info), action.title());
        pace_calibration::send_write(&mut link, ADDRESS, cid2, &info)?;
        for _ in 0..3 {
            std::thread::sleep(Duration::from_secs(1));
            show_alarms(&mut link, "After")?;
        }
        return Ok(());
    }

    if let Some(kind) = match what {
        "bms-sn" => Some(SerialNumberKind::Bms),
        "pack-sn" => Some(SerialNumberKind::Pack),
        _ => None,
    } {
        let new_serial_number = arguments.get(3).ok_or("give the new serial number")?;
        let (cid2, info) = pace_calibration::build_serial_number_request(kind, new_serial_number)?;
        println!("C2 before: {}", pace_frame::bytes_to_hex(&pace_calibration::read_info(&mut link, ADDRESS, pace_commands::CID2_SERIAL_NUMBER, &[])?));
        println!("Writing {cid2:02X} {}", pace_frame::bytes_to_hex(&info));
        pace_calibration::send_write(&mut link, ADDRESS, cid2, &info)?;
        println!("C2 after:  {}", pace_frame::bytes_to_hex(&pace_calibration::read_info(&mut link, ADDRESS, pace_commands::CID2_SERIAL_NUMBER, &[])?));
        println!("{:?}", live_data::read_model_and_serial_number(&mut link, ADDRESS)?);
        return Ok(());
    }

    let target = match what {
        "PackVoltage" => CalibrationTarget::PackVoltage,
        "CellReference" => CalibrationTarget::CellReference,
        "ChargeCurrent" => CalibrationTarget::ChargeCurrent,
        "DischargeCurrent" => CalibrationTarget::DischargeCurrent,
        "ZeroCurrent" => CalibrationTarget::ZeroCurrent,
        other => return Err(format!("unknown target {other}")),
    };
    let measured: i64 = arguments.get(3).map_or(Ok(0), |text| text.parse()).map_err(|_| "bad measured value")?;
    let before = read_analog(&mut link)?;
    let info = pace_calibration::build_calibration_info(target, measured, &before)?;
    println!("{} before: {}", target.title(), target.live_reading(&before));
    println!("Writing {:02X} {info:02X?} (measured {measured})", target.cid2());
    pace_calibration::send_write(&mut link, ADDRESS, target.cid2(), &info)?;
    std::thread::sleep(CALIBRATION_SETTLE_TIME);
    for _ in 0..3 {
        println!("{} after:  {}", target.title(), target.live_reading(&read_analog(&mut link)?));
        std::thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}
