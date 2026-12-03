//! Package 6 check, read-only: reads capacity (A6), the clock (B1) and the history log (A1),
//! shows what each calibration would send for the live readings, and saves the log as CSV.
//!
//! Usage: `cargo run --example calibration -- COM7 [baud=9600] [address=1] [history.csv] [max records]`
//!
//! This sends only 0x42, A6, B1 and A1. It never writes; the calibration INFO is only printed.
//! Record 0 is saved as `tests/fixtures/A1.txt`.

use std::time::{Duration, Instant};

use solis_storage_tools::pace_calibration::{self, CalibrationTarget};
use solis_storage_tools::pace_commands;
use solis_storage_tools::pace_frame;
use solis_storage_tools::serial_link::SerialLink;

fn main() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let port_name = arguments.first().ok_or("usage: calibration COM7 [baud] [address] [history.csv] [max records]")?;
    let baud_rate: u32 = arguments.get(1).map_or(Ok(9600), |text| text.parse()).map_err(|_| "bad baud")?;
    let address: u8 = arguments.get(2).map_or(Ok(1), |text| text.parse()).map_err(|_| "bad address")?;
    let maximum_records: usize = arguments
        .get(4)
        .map_or(Ok(pace_calibration::MAXIMUM_HISTORY_RECORDS), |text| text.parse())
        .map_err(|_| "bad max records")?;

    let mut link = SerialLink::open(port_name, baud_rate)?;
    let analog = pace_commands::parse_analog(&pace_calibration::read_info(&mut link, address, pace_commands::CID2_ANALOG, &[1])?)?;
    println!(
        "Live: {} mV, {} mA, remaining {} / full {} mAh",
        analog.pack_voltage_mv, analog.current_ma, analog.remaining_capacity_mah, analog.full_capacity_mah
    );

    let capacity = pace_calibration::read_capacity(&mut link, address)?;
    println!(
        "A6 capacity: remaining {} mAh, full {} mAh, design {} mAh; our checks: {}",
        capacity.remaining_capacity_mah,
        capacity.full_capacity_mah,
        capacity.design_capacity_mah,
        pace_calibration::check_capacity(&capacity).map_or_else(|problem| problem, |_| "pass".into())
    );
    println!("B1 clock: {}", pace_calibration::read_clock(&mut link, address)?.to_text());

    println!("What each calibration would send for a meter that agrees with the pack (NOT sent):");
    for target in [
        CalibrationTarget::PackVoltage,
        CalibrationTarget::CellReference,
        CalibrationTarget::ChargeCurrent,
        CalibrationTarget::DischargeCurrent,
        CalibrationTarget::ZeroCurrent,
    ] {
        let reading = target.live_reading(&analog);
        let outcome = pace_calibration::build_calibration_info(target, reading, &analog)
            .map_or_else(|problem| format!("refused: {problem}"), |info| pace_frame::bytes_to_hex(&info));
        println!("  {:<24} {:02X} reading {reading:>6} → {outcome}", target.title(), target.cid2());
    }

    let request_info = pace_calibration::build_history_request(0);
    let request = pace_frame::build_request(address, pace_calibration::CID2_READ_HISTORY_RECORD, &request_info);
    let (raw, frame) =
        link.request_pace(address, pace_calibration::CID2_READ_HISTORY_RECORD, &request_info, Duration::from_millis(1500));
    let parsed = frame.as_deref().map_or("no reply".to_string(), |frame| match pace_frame::parse_reply(frame) {
        Ok(reply) => format!(
            "RTN {:02X} ({}), {} INFO bytes: {}",
            reply.return_code,
            pace_frame::return_code_text(reply.return_code),
            reply.info.len(),
            pace_frame::bytes_to_hex(&reply.info)
        ),
        Err(error) => format!("bad frame: {error}"),
    });
    let show_carriage_return = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace('\r', "\\r");
    let fixture = format!(
        "# {port_name} {baud_rate} ADR {address:02X}\nrequest {}\nraw {}\nparsed {parsed}\n",
        show_carriage_return(&request),
        show_carriage_return(&raw)
    );
    std::fs::write("tests/fixtures/A1.txt", fixture).map_err(|error| error.to_string())?;

    let started = Instant::now();
    let (records, problem) = pace_calibration::read_history(&mut link, address, &mut |record| {
        if record.index < 3 {
            println!(
                "  record {}: {} {} mV {} mA alarms {:?}",
                record.index, record.time, record.pack_voltage_mv, record.current_ma, record.alarms
            );
        }
        (record.index as usize + 1) < maximum_records
    });
    println!(
        "A1 history: {} record(s) in {} ms{}",
        records.len(),
        started.elapsed().as_millis(),
        problem.map_or(String::new(), |problem| format!(", stopped: {problem}"))
    );
    if let Some(path) = arguments.get(3) {
        std::fs::write(path, pace_calibration::history_csv(&records)).map_err(|error| error.to_string())?;
        println!("Saved {path}");
    }
    Ok(())
}
