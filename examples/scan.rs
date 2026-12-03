//! Auto-connect scan (package 2), read-only: probes every COM port and prints what answers.
//!
//! Usage: `cargo run --example scan -- [last-good-port]`

use std::time::Instant;

use solis_storage_tools::port_scanner::{self, PortStatus};

fn main() {
    let preferred_port = std::env::args().nth(1);
    let candidates = port_scanner::list_candidate_ports();
    println!("Scanning {} ports (read-only)", candidates.len());
    let started = Instant::now();
    let connections = port_scanner::scan_ports(&candidates, preferred_port.as_deref(), &|update| {
        let status = match update.status {
            PortStatus::Trying => "trying...".to_string(),
            PortStatus::NoReply(problem) => format!("no battery ({problem})"),
            PortStatus::BatteryFound(battery) => format!("battery found: {battery:?}"),
        };
        println!("{:>6.2} s  {} {}: {status}", started.elapsed().as_secs_f64(), update.port_name, update.description);
    });
    println!("{} battery(ies) in {:.2} s", connections.len(), started.elapsed().as_secs_f64());
}
