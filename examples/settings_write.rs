//! WRITES ONE SETTING TO A BATTERY. Only run it with the owner's OK (AGENTS.md).
//!
//! Usage: `cargo run --example settings_write -- COM7 <expected SN> <field key> <value>`
//! e.g. `cargo run --example settings_write -- COM7 4060050264100191 sleep.delay 31`
//!
//! It refuses if the pack's SN is not the expected one, or if our checks find a problem.
//! It reads all groups, writes only the group of that field, then reads it back.

use solis_storage_tools::live_data;
use solis_storage_tools::pace_settings;
use solis_storage_tools::serial_link::SerialLink;

const BAUD_RATE: u32 = 9600;
const ADDRESS: u8 = 1;

fn main() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [port_name, expected_serial_number, key, value] = &arguments[..] else {
        return Err("usage: settings_write COM7 <expected SN> <field key> <value>".into());
    };
    let value: f64 = value.parse().map_err(|_| "bad value")?;

    let mut link = SerialLink::open(port_name, BAUD_RATE)?;
    let (model, serial_number) = live_data::read_model_and_serial_number(&mut link, ADDRESS)?;
    println!("Pack on {port_name}: {model}, SN {serial_number}");
    if &serial_number != expected_serial_number {
        return Err(format!("SN {serial_number} is not the expected {expected_serial_number}; nothing written"));
    }

    let read = pace_settings::read_all_groups(&mut link, ADDRESS);
    if !read.problems.is_empty() {
        return Err(format!("read problems, nothing written: {:?}", read.problems));
    }
    let mut values = pace_settings::decode_all(&read.infos);
    let old_value = *values.get(key).ok_or(format!("unknown field {key}"))?;
    values.insert(key.clone(), value);
    let plan = pace_settings::plan_write(&read.infos, &values);
    if let Some(problem) = plan.problems.first() {
        return Err(format!("not written: {}", problem.message));
    }
    let [change] = &plan.changes[..] else {
        return Err(format!("expected one changed group, got {}", plan.changes.len()));
    };
    println!("{key}: {old_value} → {value}");
    println!("Writing {} ({:02X}) {:02X?} → {:02X?}", change.title, change.write_cid2, change.old_info, change.new_info);
    let result = pace_settings::write_group(&mut link, ADDRESS, change);
    println!("{result:#?}");
    if let Some(info) = &result.read_back_info {
        let group = pace_settings::find_group(&change.group_key).unwrap();
        println!("Read back: {:?}", pace_settings::decode_group(group, info)?);
    }
    Ok(())
}
