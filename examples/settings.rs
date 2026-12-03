//! Package 5 check, read-only: reads every settings group, runs our checks, and compares an XML
//! export with `docs/reference/settings-export-example.xml`.
//!
//! Usage: `cargo run --example settings -- COM7 [baud=9600] [address=1] [export.xml]`
//!
//! This sends only the read CID2s of `pace_settings::SETTING_GROUPS`. It never writes.

use std::time::Instant;

use solis_storage_tools::pace_settings::{self, SETTING_GROUPS};
use solis_storage_tools::serial_link::SerialLink;
use solis_storage_tools::settings_xml;

fn main() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let port_name = arguments.first().ok_or("usage: settings COM7 [baud] [address] [export.xml]")?;
    let baud_rate: u32 = arguments.get(1).map_or(Ok(9600), |text| text.parse()).map_err(|_| "bad baud")?;
    let address: u8 = arguments.get(2).map_or(Ok(1), |text| text.parse()).map_err(|_| "bad address")?;

    let mut link = SerialLink::open(port_name, baud_rate)?;
    let started = Instant::now();
    let read = pace_settings::read_all_groups(&mut link, address);
    println!("Read {} of {} groups in {} ms", read.infos.len(), SETTING_GROUPS.len(), started.elapsed().as_millis());
    for problem in &read.problems {
        println!("  problem: {problem}");
    }

    let values = pace_settings::decode_all(&read.infos);
    for group in &SETTING_GROUPS {
        let Some(info) = read.infos.get(group.key) else { continue };
        println!("{} ({:02X}):", group.title, group.read_cid2);
        for (key, value) in pace_settings::decode_group(group, info)? {
            let field = group.fields.iter().find(|field| key.ends_with(&format!(".{}", field.key))).unwrap();
            println!("  {:<34} {value} {}", field.label, field.unit);
        }
    }

    let problems = pace_settings::check_values(&values);
    println!("Our checks: {}", if problems.is_empty() { "all pass".to_string() } else { format!("{} problem(s)", problems.len()) });
    for problem in &problems {
        println!("  {}", problem.message);
    }

    let exported = settings_xml::export_values(settings_xml::EXAMPLE_TEMPLATE, &values)?;
    let changed_lines: Vec<(&str, &str)> =
        settings_xml::EXAMPLE_TEMPLATE.lines().zip(exported.lines()).filter(|(old, new)| old != new).collect();
    println!("Export vs. the example XML: {} line(s) differ", changed_lines.len());
    for (old, new) in changed_lines {
        println!("  {} → {}", old.trim(), new.trim());
    }
    if let Some(path) = arguments.get(3) {
        std::fs::write(path, exported).map_err(|error| error.to_string())?;
        println!("Saved {path}");
    }
    Ok(())
}
