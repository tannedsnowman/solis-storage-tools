//! PACE BMS protocol and serial code, kept free of Tauri so it can be tested on its own.

pub mod access_control;
pub mod bootloader;
pub mod firmware_file;
pub mod live_data;
pub mod low_voltage_rescue;
pub mod pace_calibration;
pub mod pace_commands;
pub mod pace_frame;
pub mod pace_settings;
pub mod port_scanner;
pub mod self_update;
pub mod serial_link;
pub mod settings_xml;
