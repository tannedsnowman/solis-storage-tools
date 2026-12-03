//! TEST HARNESS for the one-click "Unlock battery" button. WRITES TO A BATTERY.
//! Only run it with the owner's OK (AGENTS.md).
//!
//! The unlock button refuses on a healthy pack ("No rescue needed"), so to test it the pack has to
//! be pushed under its own under-voltage limits first. This raises ONLY the `cell_under_voltage`
//! group (D3/D2) above the present cell voltage, so the unlock has something to rescue, and puts
//! the original bytes back afterwards.
//!
//! Usage:
//!   cargo run --example trip_test -- status  COM8
//!   cargo run --example trip_test -- record  COM8
//!   cargo run --example trip_test -- soft    COM8 <expected SN> --yes
//!   cargo run --example trip_test -- real    COM8 <expected SN> --yes
//!   cargo run --example trip_test -- restore COM8 <expected SN> --yes
//!
//! `soft` raises alarm / recover / alarm-recover above the present cell voltage but LEAVES PROTECT
//! LOW: the BMS flags under-voltage, the unlock button's rescue runs for real, but the MOSFETs
//! never open. `real` raises PROTECT above the present cell voltage too: the pack really trips.
//! Neither one touches the 2nd-level limits (those can latch) or the sleep voltage.
//!
//! `record` and `restore` use `Documents\Solis Storage Tools\backups\<SN>_before_trip_test_*.json`,
//! which holds every group's INFO bytes as read before anything was written.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};


use solis_storage_tools::pace_calibration::{self, ControlAction};
use solis_storage_tools::pace_frame;
use solis_storage_tools::pace_settings::{self, SettingValues, SETTING_GROUPS};
use solis_storage_tools::serial_link::SerialLink;
use solis_storage_tools::pace_commands;
use solis_storage_tools::port_scanner;
use solis_storage_tools::{live_data, low_voltage_rescue};

const BAUD_RATE: u32 = 9600;
const ADDRESS: u8 = 1;
const BACKUP_PREFIX: &str = "_before_trip_test_";
/// The highest the cell under-voltage fields may be set to (`CELL_UNDER_VOLTAGE_RANGE.1`).
const HIGHEST_LIMIT_MV: i64 = 3300;

fn main() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let is_confirmed = arguments.iter().any(|argument| argument == "--yes");
    let plain: Vec<&String> = arguments.iter().filter(|argument| !argument.starts_with("--")).collect();
    let (command, port_name) = match plain.as_slice() {
        [command, port_name, ..] => (command.as_str(), port_name.as_str()),
        _ => return Err("usage: trip_test <status|record|soft|real|restore> COM8 [expected SN] [--yes]".into()),
    };
    let expected_serial_number = plain.get(2).map(|text| text.as_str());

    // These run before anything else: the pack may be off, so there is no SN to check against yet.
    if command == "catch" {
        return catch(port_name, is_confirmed);
    }
    if command == "watch" {
        return watch(port_name);
    }

    let mut link = SerialLink::open(port_name, BAUD_RATE)?;
    let (model, serial_number) = live_data::read_model_and_serial_number(&mut link, ADDRESS)?;
    println!("Battery on {port_name}: {model}, SN {serial_number}");
    if let Some(expected) = expected_serial_number {
        if expected != serial_number {
            return Err(format!("SN {serial_number} is not the expected {expected}; nothing written"));
        }
    }

    match command {
        "status" => show_status(&mut link),
        "record" => record(&mut link, &serial_number, &model, port_name).map(|path| println!("Backup: {}", path.display())),
        "soft" | "real" => trip(&mut link, &serial_number, &model, port_name, command == "real", is_confirmed),
        "unlock" => unlock(&mut link, is_confirmed),
        "restore" => restore(&mut link, &serial_number, plain.get(3).map(|text| text.as_str()), is_confirmed),
        other => Err(format!("unknown command {other}")),
    }
}

// --- Reading ---

/// The live readings and the cell under-voltage limits, read-only.
fn show_status(link: &mut SerialLink) -> Result<(), String> {
    let live = live_data::read_live_data(link, ADDRESS)?;
    let lowest_mv = live.analog.cell_voltages_mv[live.lowest_cell_index];
    let highest_mv = live.analog.cell_voltages_mv[live.highest_cell_index];
    println!(
        "Cells: lowest {} mV (cell {}), highest {} mV (cell {}), spread {} mV",
        lowest_mv,
        live.lowest_cell_index + 1,
        highest_mv,
        live.highest_cell_index + 1,
        live.cell_spread_mv
    );
    println!(
        "Pack: {:.2} V, {:.2} A, SOC {} %, {:.0} W",
        live.analog.pack_voltage_mv as f64 / 1000.0,
        live.analog.current_ma as f64 / 1000.0,
        live.analog.state_of_charge_percent.map_or("?".to_string(), |percent| percent.to_string()),
        live.power_w
    );
    match &live.status {
        Some(status) => println!(
            "MOSFETs: charge {}, discharge {}{}",
            if status.is_charge_mosfet_on { "ON" } else { "OFF" },
            if status.is_discharge_mosfet_on { "ON" } else { "OFF" },
            if status.is_fully_charged { ", fully charged" } else { "" }
        ),
        None => println!("MOSFETs: 0x44 did not answer"),
    }
    if live.active_alarms.is_empty() {
        println!("Alarms: none");
    } else {
        for alarm in &live.active_alarms {
            println!("Alarm: {} ({:?})", alarm.text, alarm.severity);
        }
    }
    print_rescue_groups(link)?;
    Ok(())
}

/// The 5 groups a rescue touches, as they are on the pack now. Read-only, writes no backup file.
fn print_rescue_groups(link: &mut SerialLink) -> Result<(), String> {
    for group_key in low_voltage_rescue::RESCUE_GROUP_KEYS {
        let group = pace_settings::find_group(group_key).ok_or(format!("no {group_key} group"))?;
        let info = pace_settings::read_group_info(link, ADDRESS, group)?;
        println!("{} (read {:02X}):", group.title, group.read_cid2);
        for (key, value) in pace_settings::decode_group(group, &info)? {
            let field = group.fields.iter().find(|field| key.ends_with(&format!(".{}", field.key))).unwrap();
            if field.unit == "V" || field.key == "cell_voltage" || field.key == "delay" {
                println!("  {:<22} {value} {}", field.label, field.unit);
            }
        }
    }
    Ok(())
}

// --- The backup file ---

fn backup_folder() -> Result<PathBuf, String> {
    let home = std::env::var("USERPROFILE").map_err(|_| "no USERPROFILE")?;
    let folder = Path::new(&home).join("Documents").join("Solis Storage Tools").join("backups");
    std::fs::create_dir_all(&folder).map_err(|error| format!("cannot make {}: {error}", folder.display()))?;
    Ok(folder)
}

fn timestamp() -> String {
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs());
    format!("{seconds}")
}

/// Reads every group and saves the INFO bytes plus the decoded values as JSON. Read-only.
fn record(link: &mut SerialLink, serial_number: &str, model: &str, port_name: &str) -> Result<PathBuf, String> {
    let read = pace_settings::read_all_groups(link, ADDRESS);
    if !read.problems.is_empty() {
        return Err(format!("read problems, nothing recorded: {:?}", read.problems));
    }
    println!("Read {} of {} groups", read.infos.len(), SETTING_GROUPS.len());
    let live = live_data::read_live_data(link, ADDRESS)?;
    let values = pace_settings::decode_all(&read.infos);
    let infos_hex: BTreeMap<&String, String> = read.infos.iter().map(|(key, info)| (key, pace_frame::bytes_to_hex(info))).collect();
    let document = serde_json::json!({
        "serial_number": serial_number,
        "model": model,
        "port_name": port_name,
        "saved_at_unix_seconds": timestamp(),
        "lowest_cell_voltage_mv": live.analog.cell_voltages_mv[live.lowest_cell_index],
        "pack_voltage_mv": live.analog.pack_voltage_mv,
        "original_infos": infos_hex,
        "original_values": values,
    });
    let path = backup_folder()?.join(format!("{serial_number}{BACKUP_PREFIX}{}.json", timestamp()));
    std::fs::write(&path, serde_json::to_string_pretty(&document).unwrap()).map_err(|error| format!("cannot write: {error}"))?;
    Ok(path)
}

/// The newest `<SN>_before_trip_test_*.json`.
fn find_backup(serial_number: &str) -> Result<(PathBuf, BTreeMap<String, Vec<u8>>), String> {
    let prefix = format!("{serial_number}{BACKUP_PREFIX}");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(backup_folder()?)
        .map_err(|error| format!("cannot list backups: {error}"))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with(&prefix)))
        .collect();
    paths.sort();
    let path = paths.pop().ok_or_else(|| format!("no {prefix}*.json in {}", backup_folder().unwrap().display()))?;
    read_backup(&path)
}

/// The `original_infos` of one backup file. Works on a `record` file and on the app's own
/// `<SN>_rescue_<date>.json`, because both use the same field name.
fn read_backup(path: &Path) -> Result<(PathBuf, BTreeMap<String, Vec<u8>>), String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let document: serde_json::Value = serde_json::from_str(&text).map_err(|error| format!("bad JSON: {error}"))?;
    let infos = document["original_infos"]
        .as_object()
        .ok_or("no original_infos")?
        .iter()
        .map(|(key, value)| pace_frame::hex_to_bytes(value.as_str().unwrap_or_default()).map(|info| (key.clone(), info)))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    Ok((path.to_path_buf(), infos))
}

// --- The trip ---

/// The limits step by this much, so protect < recover ≤ alarm-recover still holds in mV.
const STEP_MV: i64 = 10;

/// The cell under-voltage values that put the pack under its limits. `is_real` moves PROTECT too.
///
/// The limits are stacked down from the 3.30 V ceiling rather than up from the cells, because a
/// charged pack leaves only tens of mV of room. Whichever value has to end up above the lowest
/// cell (protect for a real trip, protect-recover for a soft one) is checked against it.
fn trip_values(old_values: &SettingValues, lowest_cell_mv: i64, is_real: bool) -> Result<SettingValues, String> {
    let wanted_top_mv = lowest_cell_mv + if is_real { 100 } else { 50 };
    let alarm_recover_mv = wanted_top_mv.min(HIGHEST_LIMIT_MV);
    let recover_mv = alarm_recover_mv - STEP_MV;
    let protect_mv = recover_mv - STEP_MV;
    let must_be_above_lowest_mv = if is_real { protect_mv } else { recover_mv };
    if must_be_above_lowest_mv <= lowest_cell_mv {
        return Err(format!(
            "The lowest cell is {lowest_cell_mv} mV and the limits stop at {HIGHEST_LIMIT_MV} mV, so the {} would land at \
             {must_be_above_lowest_mv} mV, not above the cells. Discharge the pack below about {} mV per cell and try again.",
            if is_real { "protect" } else { "protect recover" },
            HIGHEST_LIMIT_MV - if is_real { 3 } else { 2 } * STEP_MV
        ));
    }
    let millivolts = |mv: i64| mv as f64 / 1000.0;
    let mut values = old_values.clone();
    values.insert("cell_under_voltage.recover".into(), millivolts(recover_mv));
    values.insert("cell_under_voltage.alarm".into(), millivolts(recover_mv));
    values.insert("cell_under_voltage.alarm_recover".into(), millivolts(alarm_recover_mv));
    if is_real {
        // Protect above the cells: the BMS trips, and recover is above them too so it cannot clear itself.
        values.insert("cell_under_voltage.protect".into(), millivolts(protect_mv));
    }
    // Soft: protect stays where it was, so the MOSFETs never open; only the alarm side moves up.
    Ok(values)
}

fn trip(link: &mut SerialLink, serial_number: &str, model: &str, port_name: &str, is_real: bool, is_confirmed: bool) -> Result<(), String> {
    let path = record(link, serial_number, model, port_name)?;
    println!("Backup: {}", path.display());

    let live = live_data::read_live_data(link, ADDRESS)?;
    let lowest_cell_mv = live.analog.cell_voltages_mv[live.lowest_cell_index] as i64;
    println!("Lowest cell: {lowest_cell_mv} mV (cell {})", live.lowest_cell_index + 1);

    let group = pace_settings::find_group("cell_under_voltage").ok_or("no cell_under_voltage group")?;
    let old_info = pace_settings::read_group_info(link, ADDRESS, group)?[..group.info_length].to_vec();
    let infos = BTreeMap::from([("cell_under_voltage".to_string(), old_info)]);
    let old_values = pace_settings::decode_all(&infos);
    if old_values.get("cell_under_voltage.enable").copied().unwrap_or(1.0) == 0.0 {
        println!("WARNING: cell under-voltage protection is switched off on this pack; it will not trip.");
    }

    let values = trip_values(&old_values, lowest_cell_mv, is_real)?;
    let plan = pace_settings::plan_write(&infos, &values);
    if let Some(problem) = plan.problems.first() {
        return Err(format!("not written: {}", problem.message));
    }
    let [change] = &plan.changes[..] else {
        return Err(format!("expected one changed group, got {}", plan.changes.len()));
    };
    println!("{} trip, writing {} ({:02X}):", if is_real { "REAL" } else { "Soft" }, change.title, change.write_cid2);
    for field in &change.field_changes {
        println!("  {:<22} {:.3} → {:.3} {}", field.label, field.old_value, field.new_value, field.unit);
    }
    if !is_confirmed {
        println!("Nothing written (add --yes to write).");
        return Ok(());
    }
    let result = pace_settings::write_group(link, ADDRESS, change);
    report_write(&result);
    Ok(())
}

// --- The one-click unlock, exactly as the button does it ---

/// The same steps as `lower_limits_and_switch_on` in `main.rs`: work out the rescue from the live
/// readings, WRITE the under-voltage groups in order with a read-back each, then switch both
/// MOSFETs on. The app's own backup files are not touched; `record`/`restore` here cover that.
fn unlock(link: &mut SerialLink, is_confirmed: bool) -> Result<(), String> {
    let live = live_data::read_live_data(link, ADDRESS)?;
    let lowest_cell_mv = live.analog.cell_voltages_mv[live.lowest_cell_index];
    println!("Lowest cell: {lowest_cell_mv} mV, pack {:.2} V", live.analog.pack_voltage_mv as f64 / 1000.0);
    let old_infos = low_voltage_rescue::read_rescue_groups(link, ADDRESS)?;

    let plan = match low_voltage_rescue::plan_rescue(lowest_cell_mv, live.analog.pack_voltage_mv, &old_infos) {
        Ok(plan) => Some(plan),
        Err(reason) => {
            println!("Limits left as they are: {reason}");
            None
        }
    };
    if let Some(plan) = &plan {
        println!("Rescue limits:");
        for change in &plan.changes {
            println!("  {} ({:02X}):", change.title, change.write_cid2);
            for field in &change.field_changes {
                println!("    {:<22} {:.3} → {:.3} {}", field.label, field.old_value, field.new_value, field.unit);
            }
        }
    }
    if !is_confirmed {
        println!("Nothing written (add --yes to write).");
        return Ok(());
    }
    if let Some(plan) = &plan {
        low_voltage_rescue::write_in_order(link, ADDRESS, &plan.changes, report_write);
    }
    // The MOSFETs go on even when no limits were written: that is the point of the button.
    for action in [ControlAction::ChargeMosfetOn, ControlAction::DischargeMosfetOn] {
        let (cid2, info) = action.request();
        match pace_calibration::send_write(link, ADDRESS, cid2, &info) {
            Ok(()) => println!("  {}: accepted (RTN 0)", action.title()),
            Err(problem) => println!("  {} FAILED: {problem}", action.title()),
        }
    }
    Ok(())
}

// --- Measuring the window: how long the pack answers before it switches off ---

/// Polls 0x42 as fast as the port allows and times every alive/quiet stretch. READ-ONLY: it never
/// writes, so it can be left running across power cycles. The number that matters is "answered for
/// N ms" after a power-up, because that is the window a rescue has to fit into.
fn watch(port_name: &str) -> Result<(), String> {
    println!("Watching {port_name} at {BAUD_RATE} baud, read-only. Power-cycle the pack. Ctrl+C to stop.");
    let mut is_alive = false;
    let mut changed_at = Instant::now();
    let mut reply_count = 0u32;
    loop {
        let is_answering = SerialLink::open(port_name, BAUD_RATE).is_ok_and(|mut link| {
            let (_raw, frame) = link.request_pace(ADDRESS, pace_commands::CID2_ANALOG, &[1], CATCH_PROBE_TIMEOUT);
            port_scanner::check_analog_reply(frame.as_deref()).is_ok()
        });
        if is_answering {
            reply_count += 1;
        }
        if is_answering != is_alive {
            let held_for_ms = changed_at.elapsed().as_millis();
            if is_alive {
                println!("QUIET  after {held_for_ms} ms awake ({reply_count} replies) <-- that is the window");
            } else {
                println!("AWAKE  after {held_for_ms} ms quiet");
            }
            is_alive = is_answering;
            changed_at = Instant::now();
            reply_count = 0;
        }
        if !is_answering {
            std::thread::sleep(CATCH_RETRY_PAUSE);
        }
    }
}

// --- Catch a dying pack, timed ---

/// How long to wait for the 0x42 probe while listening for the pack to power up.
const CATCH_PROBE_TIMEOUT: Duration = Duration::from_millis(300);
/// How long to wait before opening the port again after a failed probe.
const CATCH_RETRY_PAUSE: Duration = Duration::from_millis(150);

/// Opens the port over and over until the pack answers 0x42, then WRITES the rescue limits and
/// switches both MOSFETs on as fast as possible, printing the elapsed time at every step.
///
/// Leaner than the app's catch mode on purpose: it reuses the analog reply from the probe instead
/// of polling again, and skips the model/SN read, the 0x44 alarm read and the cell-limits refresh.
/// Those are the three things that cost round-trips inside the window.
fn catch(port_name: &str, is_confirmed: bool) -> Result<(), String> {
    if !is_confirmed {
        return Err("catch WRITES to the pack the moment it answers: add --yes".into());
    }
    println!("Listening on {port_name} at {BAUD_RATE} baud. Power the pack up now. Ctrl+C to stop.");
    let mut attempt_count = 0u32;
    loop {
        attempt_count += 1;
        let Ok(mut link) = SerialLink::open(port_name, BAUD_RATE) else {
            std::thread::sleep(CATCH_RETRY_PAUSE);
            continue;
        };
        let (_raw, frame) = link.request_pace(ADDRESS, pace_commands::CID2_ANALOG, &[1], CATCH_PROBE_TIMEOUT);
        let Ok(analog) = port_scanner::check_analog_reply(frame.as_deref()) else {
            drop(link);
            std::thread::sleep(CATCH_RETRY_PAUSE);
            continue;
        };
        let caught_at = Instant::now();
        let lowest_cell_mv = analog.cell_voltages_mv.iter().copied().min().unwrap_or(0);
        println!("CAUGHT after {attempt_count} tries: lowest cell {lowest_cell_mv} mV, pack {:.2} V", analog.pack_voltage_mv as f64 / 1000.0);

        let old_infos = low_voltage_rescue::read_rescue_groups(&mut link, ADDRESS)?;
        println!("  +{:>5} ms  read the 5 under-voltage groups", caught_at.elapsed().as_millis());
        match low_voltage_rescue::plan_rescue(lowest_cell_mv, analog.pack_voltage_mv, &old_infos) {
            Ok(plan) => {
                for change in &plan.changes {
                    let result = pace_settings::write_group(&mut link, ADDRESS, change);
                    let state = match (&result.problem, result.does_read_back_match) {
                        (Some(problem), _) => format!("FAILED: {problem}"),
                        (None, true) => "written, read back OK".into(),
                        (None, false) => "written but the read-back DIFFERS".into(),
                    };
                    println!("  +{:>5} ms  {} {state}", caught_at.elapsed().as_millis(), change.group_key);
                    if result.problem.is_some() || !result.does_read_back_match {
                        break;
                    }
                }
            }
            Err(reason) => println!("  +{:>5} ms  limits left alone: {reason}", caught_at.elapsed().as_millis()),
        }
        for action in [ControlAction::ChargeMosfetOn, ControlAction::DischargeMosfetOn] {
            let (cid2, info) = action.request();
            let state = match pace_calibration::send_write(&mut link, ADDRESS, cid2, &info) {
                Ok(()) => "accepted (RTN 0)".to_string(),
                Err(problem) => format!("FAILED: {problem}"),
            };
            println!("  +{:>5} ms  {} {state}", caught_at.elapsed().as_millis(), action.title());
        }
        let is_still_awake = port_scanner::read_analog(&mut link, ADDRESS).is_ok();
        println!("  +{:>5} ms  done; pack {}", caught_at.elapsed().as_millis(), if is_still_awake { "IS STILL AWAKE" } else { "went quiet again" });
        if is_still_awake {
            return Ok(());
        }
        drop(link);
        println!("It switched off again. Waiting for the next power-up.");
        std::thread::sleep(CATCH_RETRY_PAUSE);
    }
}

// --- Putting it back ---

/// Writes the recorded bytes back over the 5 under-voltage groups, in the rescue restore order.
fn restore(link: &mut SerialLink, serial_number: &str, backup_path: Option<&str>, is_confirmed: bool) -> Result<(), String> {
    let (path, saved_infos) = match backup_path {
        Some(path) => read_backup(Path::new(path))?,
        None => find_backup(serial_number)?,
    };
    println!("Backup: {}", path.display());
    let current_infos = low_voltage_rescue::read_rescue_groups(link, ADDRESS)?;
    let changes = low_voltage_rescue::plan_restore(&saved_infos, &current_infos)?;
    if changes.is_empty() {
        println!("Already back to the recorded limits: nothing to write.");
        return Ok(());
    }
    for change in &changes {
        println!("{} ({:02X}):", change.title, change.write_cid2);
        for field in &change.field_changes {
            println!("  {:<22} {:.3} → {:.3} {}", field.label, field.old_value, field.new_value, field.unit);
        }
    }
    if !is_confirmed {
        println!("Nothing written (add --yes to write).");
        return Ok(());
    }
    low_voltage_rescue::write_in_order(link, ADDRESS, &changes, report_write);
    Ok(())
}

fn report_write(result: &pace_settings::GroupWriteResult) {
    match &result.problem {
        Some(problem) => println!("  {} FAILED: {problem}", result.group_key),
        None if result.does_read_back_match => println!("  {} written, read back OK", result.group_key),
        None => println!("  {} written but the read-back does NOT match", result.group_key),
    }
}
