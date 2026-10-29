//! PACE BMS repair: Tauri commands and events only. The protocol code is in the library.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Mutex;

use pace_bms_repair::bootloader::{JobReporter, Repairer};
use pace_bms_repair::port_scanner::{self, Connection, FoundBattery, PortCandidate};
use tauri::{AppHandle, Emitter, Manager, State};

const LAST_PORT_FILE: &str = "last_port.txt";

/// Sends job output to the UI as `log` and `progress` events.
struct EventReporter {
    app: AppHandle,
}

impl JobReporter for EventReporter {
    fn log(&self, text: &str) {
        let _ = self.app.emit("log", text.to_string());
    }

    fn progress(&self, percent: f64) {
        let _ = self.app.emit("progress", percent);
    }
}

/// The open battery port, and the other batteries a scan found until the user picks one.
#[derive(Default)]
struct AppState {
    connection: Mutex<Option<Connection>>,
    unchosen_connections: Mutex<Vec<Connection>>,
}

#[derive(serde::Serialize)]
struct ConnectResult {
    connected: Option<FoundBattery>,
    /// Two or more batteries answered: the user picks one with `choose_battery`.
    choices: Vec<FoundBattery>,
}

fn last_port_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path().app_config_dir().ok().map(|directory| directory.join(LAST_PORT_FILE))
}

fn read_last_port(app: &AppHandle) -> Option<String> {
    std::fs::read_to_string(last_port_path(app)?).ok().map(|text| text.trim().to_string())
}

fn remember_last_port(app: &AppHandle, port_name: &str) {
    if let Some(path) = last_port_path(app) {
        let _ = path.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(path, port_name);
    }
}

/// Keeps `connection` open as the active battery and tells the UI.
fn set_connection(app: &AppHandle, state: &AppState, connection: Connection) -> FoundBattery {
    let battery = connection.battery.clone();
    remember_last_port(app, &battery.port_name);
    *state.connection.lock().unwrap() = Some(connection);
    let _ = app.emit("connection", Some(battery.clone()));
    battery
}

fn close_connections(app: &AppHandle, state: &AppState) {
    state.unchosen_connections.lock().unwrap().clear();
    if state.connection.lock().unwrap().take().is_some() {
        let _ = app.emit("connection", None::<FoundBattery>);
    }
}

#[tauri::command]
fn list_ports() -> Vec<PortCandidate> {
    port_scanner::list_candidate_ports()
}

/// Probes every port (read-only) and connects to the battery found; emits `scan-update` per port.
#[tauri::command]
async fn connect_auto(app: AppHandle) -> Result<ConnectResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        close_connections(&app, &state);
        let candidates = port_scanner::list_candidate_ports();
        let last_port = read_last_port(&app);
        let mut connections = port_scanner::scan_ports(&candidates, last_port.as_deref(), &|update| {
            let _ = app.emit("scan-update", update);
        });
        if connections.len() == 1 {
            let connected = set_connection(&app, &state, connections.remove(0));
            return ConnectResult { connected: Some(connected), choices: Vec::new() };
        }
        let choices = connections.iter().map(|connection| connection.battery.clone()).collect();
        *state.unchosen_connections.lock().unwrap() = connections;
        ConnectResult { connected: None, choices }
    })
    .await
    .map_err(|error| error.to_string())
}

#[tauri::command]
fn choose_battery(app: AppHandle, state: State<AppState>, port_name: String) -> Result<FoundBattery, String> {
    let mut unchosen = std::mem::take(&mut *state.unchosen_connections.lock().unwrap());
    let index = unchosen
        .iter()
        .position(|connection| connection.battery.port_name == port_name)
        .ok_or(format!("{port_name} is no longer open; scan again"))?;
    Ok(set_connection(&app, &state, unchosen.swap_remove(index)))
}

#[tauri::command]
async fn connect_manual(app: AppHandle, port_name: String, baud_rate: u32, address: u8) -> Result<FoundBattery, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        close_connections(&app, &state);
        let description = port_scanner::list_candidate_ports()
            .into_iter()
            .find(|candidate| candidate.port_name == port_name)
            .map(|candidate| candidate.description)
            .unwrap_or_default();
        let connection = port_scanner::connect_manual(&PortCandidate { port_name, description }, baud_rate, address)?;
        Ok(set_connection(&app, &state, connection))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// RS485: talk to another pack on the same port.
#[tauri::command]
fn select_address(app: AppHandle, state: State<AppState>, address: u8) -> Result<FoundBattery, String> {
    let mut connection = state.connection.lock().unwrap();
    let connection = connection.as_mut().ok_or("not connected")?;
    connection.battery.address = address;
    let battery = connection.battery.clone();
    let _ = app.emit("connection", Some(battery.clone()));
    Ok(battery)
}

#[tauri::command]
fn disconnect(app: AppHandle, state: State<AppState>) {
    close_connections(&app, &state);
}

#[tauri::command]
async fn repair(app: AppHandle, port_name: String, image: Vec<u8>) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        // The recovery opens the port itself, so let go of it first.
        close_connections(&app, &app.state::<AppState>());
        let reporter = EventReporter { app };
        reporter.log(&format!("File: {} bytes", image.len()));
        Repairer::new(&reporter, port_name).run(&image)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn main() {
    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            list_ports,
            connect_auto,
            choose_battery,
            connect_manual,
            select_address,
            disconnect,
            repair
        ])
        .run(tauri::generate_context!())
        .expect("failed to start");
}
