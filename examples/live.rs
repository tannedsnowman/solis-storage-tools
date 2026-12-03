//! Read-only: polls a pack a few times with the Live tab's round (0x42 + 0x44) and prints it.
//! Usage: `cargo run --example live -- COM7 [baud] [rounds]`

use solis_storage_tools::live_data;
use solis_storage_tools::serial_link::SerialLink;

fn main() -> Result<(), String> {
    let mut arguments = std::env::args().skip(1);
    let port_name = arguments.next().ok_or("usage: live <COM port> [baud] [rounds]")?;
    let baud_rate = arguments.next().map_or(Ok(9600), |text| text.parse()).map_err(|error| format!("baud: {error}"))?;
    let rounds: usize = arguments.next().map_or(Ok(3), |text| text.parse()).map_err(|error| format!("rounds: {error}"))?;
    let mut link = SerialLink::open(&port_name, baud_rate)?;
    let address = 0x01;

    println!("limits: {:?}", live_data::read_cell_voltage_limits(&mut link, address));
    println!("identity: {:?}", live_data::read_model_and_serial_number(&mut link, address));
    for round in 1..=rounds {
        let started = std::time::Instant::now();
        let live = live_data::read_live_data(&mut link, address)?;
        let analog = &live.analog;
        println!(
            "round {round} ({} ms): {:.3} V, {:.2} A, {:.0} W, SOC {:?}%, SOH {:?}%, cells {}..{} mV (spread {} mV), temps {:?}",
            started.elapsed().as_millis(),
            analog.pack_voltage_mv as f64 / 1000.0,
            analog.current_ma as f64 / 1000.0,
            live.power_w,
            analog.state_of_charge_percent,
            analog.state_of_health_percent,
            analog.cell_voltages_mv[live.lowest_cell_index],
            analog.cell_voltages_mv[live.highest_cell_index],
            live.cell_spread_mv,
            analog.temperatures_celsius,
        );
        println!("  status {:?}", live.status);
        println!("  alarms {:?}, balancing {:?}", live.active_alarms, live.balancing_cells);
        if round == 1 {
            print!("  csv: {}", live_data::csv_header(&live));
            print!("  csv: {}", live_data::csv_row(&live, "now"));
        }
    }
    Ok(())
}
