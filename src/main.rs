//! PACE BMS repair: Tauri commands and events only. The protocol code is in the library.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pace_bms_repair::access_control::{AccessLevel, AccessSession, AccessStatus, PasswordStore};
use pace_bms_repair::bootloader::{JobReporter, Repairer};
use pace_bms_repair::live_data::{self, LiveData};
use pace_bms_repair::port_scanner::{self, BatteryState, Connection, FoundBattery, PortCandidate};
use tauri::{AppHandle, Emitter, Manager, State};

const LAST_PORT_FILE: &str = "last_port.txt";
const PASSWORDS_FILE: &str = "passwords.txt";
const RECORDINGS_FOLDER: &str = "PACE BMS Repair";
/// The poll thread checks this often whether it should stop or the interval changed.
const POLL_SLEEP_STEP: Duration = Duration::from_millis(50);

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

/// A CSV file that gets one row per poll.
struct CsvRecording {
    file: std::fs::File,
    path: std::path::PathBuf,
    utc_offset_minutes: i32,
    has_header: bool,
}

/// The open battery port, and the other batteries a scan found until the user picks one.
struct AppState {
    connection: Mutex<Option<Connection>>,
    unchosen_connections: Mutex<Vec<Connection>>,
    poll_interval_ms: AtomicU64,
    /// Each poll thread runs while this still equals the value it started with.
    polling_generation: AtomicU64,
    csv_recording: Mutex<Option<CsvRecording>>,
    password_store: Mutex<PasswordStore>,
    access_session: Mutex<AccessSession>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            connection: Mutex::default(),
            unchosen_connections: Mutex::default(),
            poll_interval_ms: AtomicU64::new(live_data::DEFAULT_POLL_INTERVAL_MS),
            polling_generation: AtomicU64::new(0),
            csv_recording: Mutex::default(),
            password_store: Mutex::default(),
            access_session: Mutex::default(),
        }
    }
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

fn passwords_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path().app_config_dir().ok().map(|directory| directory.join(PASSWORDS_FILE))
}

/// Loads the password hashes; on first start, saves the default ones so the file always exists.
fn load_password_store(app: &AppHandle) -> PasswordStore {
    let Some(path) = passwords_path(app) else { return PasswordStore::default() };
    if let Ok(text) = std::fs::read_to_string(&path) {
        return PasswordStore::from_config_text(&text);
    }
    let store = PasswordStore::default();
    let _ = save_password_store(app, &store);
    store
}

fn save_password_store(app: &AppHandle, store: &PasswordStore) -> Result<(), String> {
    let path = passwords_path(app).ok_or("no config folder")?;
    let _ = path.parent().map(std::fs::create_dir_all);
    std::fs::write(&path, store.to_config_text()).map_err(|error| format!("cannot save {}: {error}", path.display()))
}

/// `Ok` if the app is unlocked at `required` or higher; counts as activity for the idle lock.
fn require_access(state: &AppState, required: AccessLevel) -> Result<(), String> {
    state.access_session.lock().unwrap().require(required, Instant::now())
}

/// Keeps `connection` open as the active battery and tells the UI.
fn set_connection(app: &AppHandle, state: &AppState, connection: Connection) -> FoundBattery {
    let battery = connection.battery.clone();
    remember_last_port(app, &battery.port_name);
    *state.connection.lock().unwrap() = Some(connection);
    let _ = app.emit("connection", Some(battery.clone()));
    if battery.state == BatteryState::AppRunning {
        start_polling(app, state);
    }
    battery
}

fn stop_polling(state: &AppState) {
    state.polling_generation.fetch_add(1, Ordering::SeqCst);
}

/// Starts a new poll thread (any older one stops at its next check).
fn start_polling(app: &AppHandle, state: &AppState) {
    let generation = state.polling_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    std::thread::spawn(move || poll_until_stopped(app, generation));
}

/// Polls the connected pack (and, on RS485, one other pack per round) and emits `live-data`,
/// `live-error` and, once, `cell-limits`. Holds the port only during a round.
fn poll_until_stopped(app: AppHandle, generation: u64) {
    let state = app.state::<AppState>();
    let is_current = || state.polling_generation.load(Ordering::SeqCst) == generation;
    let mut is_first_round = true;
    let mut last_identity_read = Instant::now();
    let mut other_pack_round = 0usize;
    while is_current() {
        let round_started = Instant::now();
        let mut results: Vec<Result<LiveData, String>> = Vec::new();
        {
            let mut connection = state.connection.lock().unwrap();
            let Some(connection) = connection.as_mut().filter(|connection| connection.battery.state == BatteryState::AppRunning) else { break };
            if !is_current() {
                break;
            }
            let address = connection.battery.address;
            if is_first_round {
                let limits = live_data::read_cell_voltage_limits(&mut connection.link, address).ok();
                let _ = app.emit("cell-limits", limits);
                is_first_round = false;
            }
            results.push(live_data::read_live_data(&mut connection.link, address));
            let other_addresses: Vec<u8> =
                connection.battery.rs485_addresses.iter().copied().filter(|other| *other != address).collect();
            if !other_addresses.is_empty() {
                let other_address = other_addresses[other_pack_round % other_addresses.len()];
                other_pack_round += 1;
                results.push(live_data::read_live_data(&mut connection.link, other_address));
            }
            if last_identity_read.elapsed() >= live_data::IDENTITY_REFRESH_INTERVAL {
                last_identity_read = Instant::now();
                if let Ok((model, serial_number)) = live_data::read_model_and_serial_number(&mut connection.link, address) {
                    if model != connection.battery.model || serial_number != connection.battery.serial_number {
                        connection.battery.model = model;
                        connection.battery.serial_number = serial_number;
                        let _ = app.emit("connection", Some(connection.battery.clone()));
                    }
                }
            }
        }
        for result in results {
            match result {
                Ok(live) => {
                    record_csv_row(&app, &state, &live);
                    let _ = app.emit("live-data", live);
                }
                Err(problem) => {
                    let _ = app.emit("live-error", problem);
                }
            }
        }
        let interval = || Duration::from_millis(state.poll_interval_ms.load(Ordering::SeqCst));
        while is_current() && round_started.elapsed() < interval() {
            std::thread::sleep(POLL_SLEEP_STEP);
        }
    }
}

fn record_csv_row(app: &AppHandle, state: &AppState, live: &LiveData) {
    let mut recording = state.csv_recording.lock().unwrap();
    let Some(csv) = recording.as_mut() else { return };
    let unix_seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs() as i64);
    let mut text = String::new();
    if !csv.has_header {
        text.push_str(&live_data::csv_header(live));
        csv.has_header = true;
    }
    text.push_str(&live_data::csv_row(live, &live_data::format_timestamp(unix_seconds, csv.utc_offset_minutes)));
    if let Err(error) = csv.file.write_all(text.as_bytes()) {
        let _ = app.emit("log", format!("CSV recording stopped: {error}"));
        *recording = None;
        let _ = app.emit("csv-recording", None::<String>);
    }
}

fn close_connections(app: &AppHandle, state: &AppState) {
    stop_polling(state);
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
    if battery.state == BatteryState::AppRunning {
        start_polling(&app, &state);
    }
    Ok(battery)
}

#[tauri::command]
fn set_poll_interval(state: State<AppState>, interval_ms: u64) -> u64 {
    let interval_ms = interval_ms.clamp(live_data::MINIMUM_POLL_INTERVAL_MS, live_data::MAXIMUM_POLL_INTERVAL_MS);
    state.poll_interval_ms.store(interval_ms, Ordering::SeqCst);
    interval_ms
}

/// Starts writing every poll to `Documents\PACE BMS Repair\<file_name>.csv`; returns the full path.
#[tauri::command]
fn start_csv_recording(app: AppHandle, state: State<AppState>, file_name: String, utc_offset_minutes: i32) -> Result<String, String> {
    let file_name: String = file_name.chars().filter(|character| !r#"\/:*?"<>|"#.contains(*character)).collect();
    let file_name = file_name.trim();
    if file_name.is_empty() {
        return Err("give the CSV file a name".into());
    }
    let file_name = if file_name.to_lowercase().ends_with(".csv") { file_name.to_string() } else { format!("{file_name}.csv") };
    let folder = app.path().document_dir().map_err(|error| error.to_string())?.join(RECORDINGS_FOLDER);
    std::fs::create_dir_all(&folder).map_err(|error| format!("cannot create {}: {error}", folder.display()))?;
    let path = folder.join(file_name);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let has_header = file.metadata().map(|metadata| metadata.len() > 0).unwrap_or(false);
    let path_text = path.display().to_string();
    *state.csv_recording.lock().unwrap() = Some(CsvRecording { file, path, utc_offset_minutes, has_header });
    let _ = app.emit("csv-recording", Some(path_text.clone()));
    Ok(path_text)
}

#[tauri::command]
fn stop_csv_recording(app: AppHandle, state: State<AppState>) -> Option<String> {
    let recording = state.csv_recording.lock().unwrap().take();
    let _ = app.emit("csv-recording", None::<String>);
    recording.map(|recording| recording.path.display().to_string())
}

#[tauri::command]
fn disconnect(app: AppHandle, state: State<AppState>) {
    close_connections(&app, &state);
}

#[tauri::command]
fn get_access_status(state: State<AppState>) -> AccessStatus {
    state.access_session.lock().unwrap().status(Instant::now())
}

#[tauri::command]
fn unlock(app: AppHandle, state: State<AppState>, password: String) -> Result<AccessStatus, String> {
    let store = state.password_store.lock().unwrap().clone();
    let mut session = state.access_session.lock().unwrap();
    let level = session.unlock(&store, &password, Instant::now())?;
    let _ = app.emit("log", format!("Unlocked as {}.", level.name()));
    Ok(session.status(Instant::now()))
}

#[tauri::command]
fn lock(app: AppHandle, state: State<AppState>) -> AccessStatus {
    let mut session = state.access_session.lock().unwrap();
    session.lock();
    let _ = app.emit("log", "Locked.");
    session.status(Instant::now())
}

/// The user clicked or typed: restart the 30-minute idle timer.
#[tauri::command]
fn record_activity(state: State<AppState>) -> AccessStatus {
    let mut session = state.access_session.lock().unwrap();
    session.record_activity(Instant::now());
    session.status(Instant::now())
}

/// Admin only: sets the technician or admin password and saves the new hash.
#[tauri::command]
fn change_password(app: AppHandle, state: State<AppState>, level: AccessLevel, new_password: String) -> Result<(), String> {
    require_access(&state, AccessLevel::Admin)?;
    let mut store = state.password_store.lock().unwrap();
    let mut changed = store.clone();
    changed.change_password(level, &new_password)?;
    save_password_store(&app, &changed)?;
    *store = changed;
    let _ = app.emit("log", format!("The {} password was changed.", level.name()));
    Ok(())
}

#[tauri::command]
async fn repair(app: AppHandle, port_name: String, image: Vec<u8>) -> Result<bool, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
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
        .setup(|app| {
            let store = load_password_store(app.handle());
            *app.state::<AppState>().password_store.lock().unwrap() = store;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_ports,
            connect_auto,
            choose_battery,
            connect_manual,
            select_address,
            set_poll_interval,
            start_csv_recording,
            stop_csv_recording,
            disconnect,
            get_access_status,
            unlock,
            lock,
            record_activity,
            change_password,
            repair
        ])
        .run(tauri::generate_context!())
        .expect("failed to start");
}
