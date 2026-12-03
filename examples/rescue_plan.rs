//! Package 7 check, read-only: reads the live values and the under-voltage groups, and prints the
//! low-voltage rescue the app would offer (or why it refuses).
//!
//! Usage: `cargo run --example rescue_plan -- COM7 [baud=9600] [address=1] [assumed lowest cell mV]`
//!
//! With an assumed lowest cell (e.g. 2600), the pack voltage is taken as 16 × that, to see the plan a
//! flat pack would get. This sends only reads (0x42, 0x44 and the read CID2s of the rescue groups). It never writes.

use solis_storage_tools::live_data;
use solis_storage_tools::low_voltage_rescue::{self, CELL_COUNT};
use solis_storage_tools::serial_link::SerialLink;

fn main() -> Result<(), String> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let port_name = arguments.first().ok_or("usage: rescue_plan COM7 [baud] [address] [assumed lowest cell mV]")?;
    let baud_rate: u32 = arguments.get(1).map_or(Ok(9600), |text| text.parse()).map_err(|_| "bad baud")?;
    let address: u8 = arguments.get(2).map_or(Ok(1), |text| text.parse()).map_err(|_| "bad address")?;
    let assumed_lowest_cell_mv: Option<u16> = arguments.get(3).map(|text| text.parse()).transpose().map_err(|_| "bad mV")?;

    let mut link = SerialLink::open(port_name, baud_rate)?;
    let live = live_data::read_live_data(&mut link, address)?;
    let measured_lowest_cell_mv = live.analog.cell_voltages_mv[live.lowest_cell_index];
    println!("Pack: lowest cell {measured_lowest_cell_mv} mV (cell {}), pack {} mV", live.lowest_cell_index + 1, live.analog.pack_voltage_mv);
    let old_infos = low_voltage_rescue::read_rescue_groups(&mut link, address)?;

    let (lowest_cell_mv, pack_mv) = match assumed_lowest_cell_mv {
        Some(cell_mv) => (cell_mv, cell_mv as u32 * CELL_COUNT as u32),
        None => (measured_lowest_cell_mv, live.analog.pack_voltage_mv),
    };
    println!("Planning for lowest cell {lowest_cell_mv} mV, pack {pack_mv} mV");
    match low_voltage_rescue::plan_rescue(lowest_cell_mv, pack_mv, &old_infos) {
        Err(problem) => println!("Refused: {problem}"),
        Ok(plan) => {
            for change in &plan.changes {
                println!("{} ({:02X}):", change.title, change.write_cid2);
                for field in &change.field_changes {
                    println!("  {:<18} {:.3} → {:.3} {}", field.label, field.old_value, field.new_value, field.unit);
                }
            }
            println!(
                "Restore allowed above {} mV per cell and {} mV pack",
                plan.restore_above_cell_voltage_mv, plan.restore_above_pack_voltage_mv
            );
        }
    }
    Ok(())
}
