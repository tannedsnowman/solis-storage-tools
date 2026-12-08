//! Solis Storage Tools: Tauri commands and events only. The protocol code is in the library.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use solis_storage_tools::access_control::{AccessLevel, AccessSession, AccessStatus, PasswordStore};
use solis_storage_tools::bootloader::{self, BootloaderConsole, JobReporter, Repairer, SweepPlan};
use solis_storage_tools::firmware_file::{self, FirmwareCheck};
use solis_storage_tools::live_data::{self, LiveData};
use solis_storage_tools::low_voltage_rescue::{self, RescueBackup, RescuePlan};
use solis_storage_tools::pace_calibration::{
    self, CalibrationTarget, CapacityInfo, ClockTime, ControlAction, HistoryRecord, SerialNumberKind,
};
use solis_storage_tools::pace_commands::{self, AnalogData};
use solis_storage_tools::pace_settings::{self, GroupDescription, GroupWriteResult, SettingValues, WritePlan};
use solis_storage_tools::settings_xml::{self, ImportedSettings};
use solis_storage_tools::self_update;
use solis_storage_tools::port_scanner::{self, BatteryState, Connection, FoundBattery, PortCandidate};
use tauri::{AppHandle, Emitter, Manager, State};

const LAST_PORT_FILE: &str = "last_port.txt";
const PASSWORDS_FILE: &str = "passwords.txt";
const RECORDINGS_FOLDER: &str = "Solis Storage Tools";
const BACKUPS_FOLDER: &str = "backups";
/// The pack needs a moment after A4 before it answers again.
const RESTORE_DEFAULTS_SETTLE_TIME: Duration = Duration::from_secs(1);
/// The pack needs a moment after a calibration before its readings settle.
const CALIBRATION_SETTLE_TIME: Duration = Duration::from_millis(1500);
const HISTORY_FOLDER: &str = "history";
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

/// The last settings read, and which pack it came from (a write needs a read of the same pack).
struct SettingsSnapshot {
    port_name: String,
    address: u8,
    serial_number: String,
    infos: BTreeMap<String, Vec<u8>>,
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
    settings_snapshot: Mutex<Option<SettingsSnapshot>>,
    /// The last imported XML: exports keep its layout. `None`: the built-in example.
    settings_xml_template: Mutex<Option<String>>,
    /// The last history log read, for the CSV export.
    history_records: Mutex<Vec<HistoryRecord>>,
    is_history_read_cancelled: AtomicBool,
    /// The rescue the user is looking at in the confirm box; the write uses exactly this plan.
    pending_rescue: Mutex<Option<PendingRescue>>,
    /// Catch mode: `true` while the catch thread opens the port again and again.
    is_catching: AtomicBool,
    /// Each catch thread runs while this still equals the value it started with.
    catch_generation: AtomicU64,
    /// Recovery: the port the bootloader console has open.
    bootloader_console: Mutex<Option<BootloaderConsole>>,
    is_console_sweep_cancelled: AtomicBool,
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
            settings_snapshot: Mutex::default(),
            settings_xml_template: Mutex::default(),
            history_records: Mutex::default(),
            is_history_read_cancelled: AtomicBool::new(false),
            pending_rescue: Mutex::default(),
            is_catching: AtomicBool::new(false),
            catch_generation: AtomicU64::new(0),
            bootloader_console: Mutex::default(),
            is_console_sweep_cancelled: AtomicBool::new(false),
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
    state.is_catching.store(false, Ordering::SeqCst);
    *state.settings_snapshot.lock().unwrap() = None;
    *state.pending_rescue.lock().unwrap() = None;
    state.unchosen_connections.lock().unwrap().clear();
    if state.connection.lock().unwrap().take().is_some() {
        let _ = app.emit("connection", None::<FoundBattery>);
    }
}

#[tauri::command]
fn list_ports() -> Vec<PortCandidate> {
    port_scanner::list_candidate_ports()
}

/// The port of the last battery this app connected to, so the UI can offer it first.
#[tauri::command]
fn get_last_port(app: AppHandle) -> Option<String> {
    read_last_port(&app).filter(|port_name| !port_name.is_empty())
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

/// Starts writing every poll to `Documents\Solis Storage Tools\<file_name>.csv`; returns the full path.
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

// --- Settings ---

#[derive(serde::Serialize)]
struct SettingsReadResult {
    values: SettingValues,
    /// Groups that did not answer.
    problems: Vec<String>,
}

#[derive(serde::Serialize)]
struct SettingsWriteReport {
    backup_path: String,
    results: Vec<GroupWriteResult>,
    /// Every value after the write (read-back where there was one).
    values: SettingValues,
}

/// `Documents\Solis Storage Tools\<sub_folder>`, created if needed.
fn documents_folder(app: &AppHandle, sub_folder: &str) -> Result<std::path::PathBuf, String> {
    let folder = app.path().document_dir().map_err(|error| error.to_string())?.join(RECORDINGS_FOLDER).join(sub_folder);
    std::fs::create_dir_all(&folder).map_err(|error| format!("cannot create {}: {error}", folder.display()))?;
    Ok(folder)
}

/// `<SN>_<label>_<YYYYMMDD_hhmmss>.xml`, local time.
fn settings_file_name(serial_number: &str, label: &str, utc_offset_minutes: i32) -> String {
    let unix_seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs() as i64);
    let stamp: String = live_data::format_timestamp(unix_seconds, utc_offset_minutes)
        .chars()
        .filter_map(|character| match character {
            '-' | ':' => None,
            ' ' => Some('_'),
            other => Some(other),
        })
        .collect();
    format!("{}_{label}_{stamp}.xml", file_name_serial_number(serial_number))
}

/// The SN as it starts every file name: letters and digits only, "pack" if there is none.
fn file_name_serial_number(serial_number: &str) -> String {
    let serial_number: String = serial_number.chars().filter(char::is_ascii_alphanumeric).collect();
    if serial_number.is_empty() { "pack".to_string() } else { serial_number }
}

/// Saves the pack's settings as they were last read, before anything is written.
fn save_settings_backup(app: &AppHandle, snapshot: &SettingsSnapshot, label: &str, utc_offset_minutes: i32) -> Result<String, String> {
    let document = settings_xml::export_values(settings_xml::EXAMPLE_TEMPLATE, &pace_settings::decode_all(&snapshot.infos))
        .map_err(|error| format!("backup not possible ({error})"))?;
    let path = documents_folder(app, BACKUPS_FOLDER)?.join(settings_file_name(&snapshot.serial_number, label, utc_offset_minutes));
    std::fs::write(&path, document).map_err(|error| format!("cannot save the backup {}: {error}", path.display()))?;
    Ok(path.display().to_string())
}

/// The snapshot, if it was read from the pack that is connected now.
fn current_snapshot<'a>(snapshot: &'a mut Option<SettingsSnapshot>, connection: &Connection) -> Result<&'a mut SettingsSnapshot, String> {
    snapshot
        .as_mut()
        .filter(|snapshot| {
            snapshot.port_name == connection.battery.port_name
                && snapshot.address == connection.battery.address
                && snapshot.serial_number == connection.battery.serial_number
        })
        .ok_or_else(|| "read the settings of this pack first".to_string())
}

#[tauri::command]
fn get_settings_layout() -> Vec<GroupDescription> {
    pace_settings::describe_groups()
}

/// Reads every settings group (read-only); polling pauses while the port is in use.
#[tauri::command]
async fn read_settings(app: AppHandle) -> Result<SettingsReadResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = connection
            .as_mut()
            .filter(|connection| connection.battery.state == BatteryState::AppRunning)
            .ok_or("not connected to a running pack")?;
        let read = pace_settings::read_all_groups(&mut connection.link, connection.battery.address);
        for problem in &read.problems {
            let _ = app.emit("log", format!("Settings read: {problem}"));
        }
        let values = pace_settings::decode_all(&read.infos);
        *state.settings_snapshot.lock().unwrap() = Some(SettingsSnapshot {
            port_name: connection.battery.port_name.clone(),
            address: connection.battery.address,
            serial_number: connection.battery.serial_number.clone(),
            infos: read.infos,
        });
        Ok(SettingsReadResult { values, problems: read.problems })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// What a write would send, and every problem that blocks it (our limits and ordering rules).
#[tauri::command]
fn check_settings(state: State<AppState>, values: SettingValues) -> Result<WritePlan, String> {
    let snapshot = state.settings_snapshot.lock().unwrap();
    let snapshot = snapshot.as_ref().ok_or("read the settings first")?;
    Ok(pace_settings::plan_write(&snapshot.infos, &values))
}

/// Admin: saves a backup, WRITES the changed groups, then reads each one back.
#[tauri::command]
async fn write_settings(app: AppHandle, values: SettingValues, utc_offset_minutes: i32) -> Result<SettingsWriteReport, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = connection.as_mut().ok_or("not connected")?;
        let mut snapshot = state.settings_snapshot.lock().unwrap();
        let snapshot = current_snapshot(&mut snapshot, connection)?;
        let plan = pace_settings::plan_write(&snapshot.infos, &values);
        if let Some(problem) = plan.problems.first() {
            return Err(format!("not written: {}", problem.message));
        }
        if plan.changes.is_empty() {
            return Err("nothing changed".into());
        }
        let backup_path = save_settings_backup(&app, snapshot, "settings", utc_offset_minutes)?;
        let _ = app.emit("log", format!("Backup saved: {backup_path}"));
        let address = connection.battery.address;
        let mut results = Vec::new();
        for change in &plan.changes {
            let _ = app.emit("log", format!("Writing {} ({:02X})…", change.title, change.write_cid2));
            let result = pace_settings::write_group(&mut connection.link, address, change);
            let outcome = match (&result.problem, result.does_read_back_match) {
                (None, true) => "written, read-back matches".to_string(),
                (Some(problem), _) => problem.clone(),
                (None, false) => "read-back differs".to_string(),
            };
            let _ = app.emit("log", format!("{}: {outcome}", change.title));
            if let Some(info) = &result.read_back_info {
                snapshot.infos.insert(change.group_key.clone(), info.clone());
            }
            results.push(result);
        }
        Ok(SettingsWriteReport { backup_path, results, values: pace_settings::decode_all(&snapshot.infos) })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Admin: saves a backup, WRITES A4 (factory defaults), then reads everything again.
#[tauri::command]
async fn restore_default_settings(app: AppHandle, utc_offset_minutes: i32) -> Result<SettingsReadResult, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = connection.as_mut().ok_or("not connected")?;
        let mut snapshot = state.settings_snapshot.lock().unwrap();
        let snapshot = current_snapshot(&mut snapshot, connection)?;
        let backup_path = save_settings_backup(&app, snapshot, "before_defaults", utc_offset_minutes)?;
        let _ = app.emit("log", format!("Backup saved: {backup_path}"));
        let address = connection.battery.address;
        pace_settings::restore_defaults(&mut connection.link, address)?;
        let _ = app.emit("log", "Factory defaults restored (A4). Reading the settings again…");
        std::thread::sleep(RESTORE_DEFAULTS_SETTLE_TIME);
        let read = pace_settings::read_all_groups(&mut connection.link, address);
        let values = pace_settings::decode_all(&read.infos);
        snapshot.infos = read.infos;
        Ok(SettingsReadResult { values, problems: read.problems })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Saves `values` as a PBmsTools XML in `Documents\Solis Storage Tools`; returns the path.
#[tauri::command]
fn export_settings_xml(app: AppHandle, state: State<AppState>, values: SettingValues, utc_offset_minutes: i32) -> Result<String, String> {
    let template = state.settings_xml_template.lock().unwrap().clone();
    let document = settings_xml::export_values(template.as_deref().unwrap_or(settings_xml::EXAMPLE_TEMPLATE), &values)?;
    let serial_number =
        state.connection.lock().unwrap().as_ref().map(|connection| connection.battery.serial_number.clone()).unwrap_or_default();
    let path = documents_folder(&app, "")?.join(settings_file_name(&serial_number, "settings", utc_offset_minutes));
    std::fs::write(&path, document).map_err(|error| format!("cannot save {}: {error}", path.display()))?;
    Ok(path.display().to_string())
}

/// Reads the values from a PBmsTools XML. Nothing is written to the pack.
#[tauri::command]
fn import_settings_xml(state: State<AppState>, document: String) -> Result<ImportedSettings, String> {
    let imported = settings_xml::import_values(&document)?;
    *state.settings_xml_template.lock().unwrap() = Some(document);
    Ok(imported)
}

// --- Low-voltage rescue ---

/// A rescue plan shown in the confirm box, and the pack and group values it was made from.
struct PendingRescue {
    port_name: String,
    address: u8,
    serial_number: String,
    old_infos: BTreeMap<String, Vec<u8>>,
    plan: RescuePlan,
}

#[derive(serde::Serialize)]
struct RescuePreview {
    pack: String,
    plan: RescuePlan,
}

#[derive(serde::Serialize)]
struct RescueStatus {
    /// `false`: no backup, the restore writes the safe defaults.
    has_backup: bool,
    backup_path: String,
    saved_at: String,
    restore_above_cell_voltage_mv: u32,
    restore_above_pack_voltage_mv: u32,
}

#[derive(serde::Serialize)]
struct LimitsWriteReport {
    backup_path: String,
    results: Vec<GroupWriteResult>,
    /// Every group was written and read back the same.
    is_complete: bool,
}

const RESTORED_SUFFIX: &str = "_restored.json";

/// The newest `backups/<SN>_rescue_*.json` that has not been restored yet.
fn find_active_rescue_backup(app: &AppHandle, serial_number: &str) -> Option<(std::path::PathBuf, RescueBackup)> {
    let prefix = format!("{}_rescue_", file_name_serial_number(serial_number));
    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(documents_folder(app, BACKUPS_FOLDER).ok()?)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            name.starts_with(&prefix) && name.ends_with(".json") && !name.ends_with(RESTORED_SUFFIX)
        })
        .collect();
    paths.sort();
    let path = paths.pop()?;
    let backup = RescueBackup::from_json(&std::fs::read_to_string(&path).ok()?).ok()?;
    Some((path, backup))
}

fn connected_serial_number(state: &AppState) -> Option<String> {
    state.connection.lock().unwrap().as_ref().map(|connection| connection.battery.serial_number.clone())
}

fn lowest_cell_voltage_mv(live: &LiveData) -> Result<u16, String> {
    live.analog.cell_voltages_mv.get(live.lowest_cell_index).copied().ok_or_else(|| "the pack reported no cells".to_string())
}

/// Every write was accepted and read back the same.
fn is_every_write_good(results: &[GroupWriteResult], planned_count: usize) -> bool {
    results.len() == planned_count && results.iter().all(|result| result.problem.is_none() && result.does_read_back_match)
}

/// A "group: outcome" log line for one write.
fn log_write_result(app: &AppHandle, result: &GroupWriteResult) {
    let outcome = match (&result.problem, result.does_read_back_match) {
        (None, true) => "written, read-back matches".to_string(),
        (Some(problem), _) => problem.clone(),
        (None, false) => "read-back differs".to_string(),
    };
    let _ = app.emit("log", format!("{}: {outcome}", result.title));
}

/// Reads the live values and the under-voltage groups (read-only) and works out the rescue limits.
#[tauri::command]
async fn plan_low_voltage_rescue(app: AppHandle) -> Result<RescuePreview, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        if find_active_rescue_backup(&app, &connected_serial_number(&state).unwrap_or_default()).is_some() {
            return Err("Rescue limits are already active on this pack: restore the normal limits first.".into());
        }
        let mut connection = state.connection.lock().unwrap();
        let connection = running_connection(&mut connection)?;
        let address = connection.battery.address;
        let live = live_data::read_live_data(&mut connection.link, address)?;
        let old_infos = low_voltage_rescue::read_rescue_groups(&mut connection.link, address)?;
        let plan = low_voltage_rescue::plan_rescue(lowest_cell_voltage_mv(&live)?, live.analog.pack_voltage_mv, &old_infos)?;
        *state.pending_rescue.lock().unwrap() = Some(PendingRescue {
            port_name: connection.battery.port_name.clone(),
            address,
            serial_number: connection.battery.serial_number.clone(),
            old_infos,
            plan: plan.clone(),
        });
        Ok(RescuePreview { pack: describe_pack(connection), plan })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// What a rescue may take its time over. The one-click button has all the time it needs; catch
/// mode has only the few seconds a dying pack stays awake, so it skips the slow full settings
/// copy and may try again on a pack that already has rescue limits on it.
#[derive(Clone, Copy)]
struct RescueOptions {
    /// Save a PBmsTools XML of every setting first (about twenty group reads).
    is_full_settings_copy_wanted: bool,
    /// Lower the limits again even when a rescue backup of this pack is already active.
    is_repeat_allowed: bool,
}

/// Saves a copy of every setting as a PBmsTools XML (unless the options say not to) and the old
/// under-voltage limits as a rescue backup JSON, then WRITES `plan` group by group in order, each
/// read back. Shared by the Low battery rescue confirm box, the one-click button and catch mode.
fn save_backups_and_write_limits(
    app: &AppHandle,
    state: &AppState,
    connection: &mut Connection,
    old_infos: &BTreeMap<String, Vec<u8>>,
    plan: &RescuePlan,
    utc_offset_minutes: i32,
    options: RescueOptions,
) -> Result<LimitsWriteReport, String> {
    let battery = connection.battery.clone();
    if options.is_full_settings_copy_wanted {
        let settings = pace_settings::read_all_groups(&mut connection.link, battery.address);
        if let Some(problem) = settings.problems.first() {
            return Err(format!("could not copy the settings ({problem}): nothing written"));
        }
        let settings_copy = SettingsSnapshot {
            port_name: battery.port_name.clone(),
            address: battery.address,
            serial_number: battery.serial_number.clone(),
            infos: settings.infos,
        };
        let settings_path = save_settings_backup(app, &settings_copy, "before_rescue", utc_offset_minutes)?;
        let _ = app.emit("log", format!("Settings copied to {settings_path}"));
    }
    // One backup per rescue: a repeat on the same pack keeps the first file, because that is the
    // one holding the limits the pack had before any rescue.
    let kept_backup_path = find_active_rescue_backup(app, &battery.serial_number).map(|(path, _)| path);
    let is_new_backup = kept_backup_path.is_none();
    let path = match kept_backup_path {
        Some(path) => path,
        None => {
            let unix_seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs() as i64);
            let backup = RescueBackup::new(
                plan,
                old_infos,
                &battery.serial_number,
                &battery.model,
                &battery.port_name,
                &live_data::format_timestamp(unix_seconds, utc_offset_minutes),
            )?;
            let file_name = settings_file_name(&battery.serial_number, "rescue", utc_offset_minutes).replace(".xml", ".json");
            let path = documents_folder(app, BACKUPS_FOLDER)?.join(file_name);
            std::fs::write(&path, backup.to_json())
                .map_err(|error| format!("cannot save the backup {} ({error}): nothing written", path.display()))?;
            path
        }
    };
    let mut backup_path = path.display().to_string();
    let _ = app.emit("log", format!("Rescue on {}: old limits saved to {backup_path}", describe_pack(connection)));
    let results = low_voltage_rescue::write_in_order(&mut connection.link, battery.address, &plan.changes, |result| log_write_result(app, result));
    let is_complete = is_every_write_good(&results, plan.changes.len());
    let _ = app.emit("cell-limits", live_data::read_cell_voltage_limits(&mut connection.link, battery.address).ok());
    // The first write failed and the read-back shows the pack unchanged: no rescue is active.
    if let [first_result] = results.as_slice() {
        if is_new_backup && !first_result.is_accepted && first_result.read_back_info.as_ref() == Some(&plan.changes[0].old_info) {
            let _ = std::fs::remove_file(&path);
            backup_path = String::new();
        }
    }
    // The Settings tab must read again before it can write.
    *state.settings_snapshot.lock().unwrap() = None;
    Ok(LimitsWriteReport { backup_path, results, is_complete })
}

/// Admin: saves the old limits as JSON, then WRITES the planned rescue limits in order.
#[tauri::command]
async fn run_low_voltage_rescue(app: AppHandle, utc_offset_minutes: i32) -> Result<LimitsWriteReport, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let pending = state.pending_rescue.lock().unwrap().take().ok_or("work out the rescue first")?;
        let mut connection = state.connection.lock().unwrap();
        let connection = running_connection(&mut connection)?;
        let battery = connection.battery.clone();
        if (&battery.port_name, battery.address, &battery.serial_number) != (&pending.port_name, pending.address, &pending.serial_number) {
            return Err("a different pack is connected now: nothing written".into());
        }
        // The limits must still be what the plan was made from.
        if low_voltage_rescue::read_rescue_groups(&mut connection.link, battery.address)? != pending.old_infos {
            return Err("the limits changed since the rescue was worked out: nothing written".into());
        }
        let options = RescueOptions { is_full_settings_copy_wanted: true, is_repeat_allowed: false };
        save_backups_and_write_limits(&app, &state, connection, &pending.old_infos, &pending.plan, utc_offset_minutes, options)
    })
    .await
    .map_err(|error| error.to_string())?
}

// --- One-click unlock ---

/// What the one-click button did.
#[derive(serde::Serialize)]
struct OneClickReport {
    /// The battery it ran on.
    pack: String,
    /// The limit writes, or `None` when none were attempted.
    limits: Option<LimitsWriteReport>,
    /// Why no limits were written, or why the write could not start (empty when they were written).
    limits_note: String,
    /// Why a MOSFET did not switch on (empty when both were accepted).
    switch_on_problem: String,
    /// Both MOSFETs are on and every limit write that was attempted read back the same.
    is_complete: bool,
}

/// WRITES the two control commands that switch the charge and discharge MOSFETs on.
fn switch_both_mosfets_on(app: &AppHandle, connection: &mut Connection) -> Result<(), String> {
    let address = connection.battery.address;
    for action in [ControlAction::ChargeMosfetOn, ControlAction::DischargeMosfetOn] {
        let (cid2, info) = action.request();
        pace_calibration::send_write(&mut connection.link, address, cid2, &info).map_err(|problem| format!("{}: {problem}", action.title()))?;
        let _ = app.emit("log", format!("{}: accepted (RTN 0)", action.title()));
    }
    Ok(())
}

/// Reads the live values and the under-voltage groups (read-only) and works out the rescue limits.
fn plan_rescue_from_pack(connection: &mut Connection) -> Result<(BTreeMap<String, Vec<u8>>, RescuePlan), String> {
    let address = connection.battery.address;
    let live = live_data::read_live_data(&mut connection.link, address)?;
    let old_infos = low_voltage_rescue::read_rescue_groups(&mut connection.link, address)?;
    let plan = low_voltage_rescue::plan_rescue(lowest_cell_voltage_mv(&live)?, live.analog.pack_voltage_mv, &old_infos)?;
    Ok((old_infos, plan))
}

/// Lowers the under-voltage protect and recover limits to just below the voltage the pack reads
/// now, then switches both MOSFETs on so the battery reconnects. WRITES to the battery. The
/// MOSFETs are switched on even when the limits are left alone or a write fails, because that is
/// the point. Shared by the one-click button and catch mode.
fn lower_limits_and_switch_on(
    app: &AppHandle,
    state: &AppState,
    connection: &mut Connection,
    utc_offset_minutes: i32,
    options: RescueOptions,
) -> OneClickReport {
    let pack = describe_pack(connection);
    let mut limits = None;
    let mut limits_note = String::new();
    // A second rescue would hide the first backup, so the limits are normally left alone when one
    // is active; catch mode is allowed to try again, and then the first backup file is kept.
    let has_active_backup = find_active_rescue_backup(app, &connection.battery.serial_number).is_some();
    if has_active_backup && !options.is_repeat_allowed {
        limits_note = "Rescue limits are already active on this pack: the limits were left alone.".into();
    } else {
        match plan_rescue_from_pack(connection) {
            Ok((old_infos, plan)) => {
                match save_backups_and_write_limits(app, state, connection, &old_infos, &plan, utc_offset_minutes, options) {
                    Ok(report) => limits = Some(report),
                    Err(problem) => limits_note = format!("Limits not written: {problem}"),
                }
            }
            Err(reason) => limits_note = format!("Limits left as they are: {reason}"),
        }
    }
    if !limits_note.is_empty() {
        let _ = app.emit("log", limits_note.clone());
    }
    let switch_on_problem = switch_both_mosfets_on(app, connection).err().unwrap_or_default();
    if !switch_on_problem.is_empty() {
        let _ = app.emit("log", format!("Could not switch the output on - {switch_on_problem}"));
    }
    let is_complete = switch_on_problem.is_empty() && limits.as_ref().is_none_or(|report| report.is_complete);
    OneClickReport { pack, limits, limits_note, switch_on_problem, is_complete }
}

/// One click, no password and no confirm box: lowers the under-voltage protect and recover limits
/// to just below the voltage the pack reads now (saving a copy of every setting and the old limits
/// first, exactly as the Low battery rescue does), then switches both MOSFETs on so the battery
/// reconnects. WRITES to the battery.
#[tauri::command]
async fn lower_limits_and_switch_mosfets_on(app: AppHandle, utc_offset_minutes: i32) -> Result<OneClickReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = running_connection(&mut connection)?;
        let _ = app.emit("log", format!("One-click unlock on {}...", describe_pack(connection)));
        let options = RescueOptions { is_full_settings_copy_wanted: true, is_repeat_allowed: false };
        Ok(lower_limits_and_switch_on(&app, &state, connection, utc_offset_minutes, options))
    })
    .await
    .map_err(|error| error.to_string())?
}

// --- Catch mode: wait for a dying pack to wake up, then write at once ---

/// How long the catch thread waits before opening the port again.
const CATCH_RETRY_PAUSE: Duration = Duration::from_millis(150);

/// What catch mode tries, over and over, until it is stopped.
#[derive(Clone)]
struct CatchRequest {
    /// The port to watch; empty means every port that is there.
    port_name: String,
    /// 0 means try every PACE baud rate.
    baud_rate: u32,
    address: u8,
    utc_offset_minutes: i32,
}

/// What the UI shows while catch mode runs.
#[derive(Clone, serde::Serialize)]
struct CatchStatus {
    is_running: bool,
    attempt_count: u32,
    note: String,
}

fn report_catch_status(app: &AppHandle, is_running: bool, attempt_count: u32, note: &str) {
    let _ = app.emit("catch-status", CatchStatus { is_running, attempt_count, note: note.to_string() });
}

/// The ports worth trying this round. A named port that is not there yet gives an empty list,
/// which is normal: a pack that switches off takes its USB serial port with it.
fn catch_candidates(port_name: &str) -> Vec<PortCandidate> {
    let candidates = port_scanner::list_candidate_ports();
    if port_name.is_empty() {
        return candidates;
    }
    candidates.into_iter().filter(|candidate| candidate.port_name == port_name).collect()
}

/// One log line saying what catch mode managed in the few seconds it had.
fn describe_one_click_report(report: &OneClickReport) -> String {
    let limits = match &report.limits {
        Some(limits) if limits.is_complete => "limits lowered and read back".to_string(),
        Some(limits) => format!("limits only part written ({})", describe_write_failure(limits)),
        None => report.limits_note.clone(),
    };
    let output = if report.switch_on_problem.is_empty() {
        "both MOSFETs switched on".to_string()
    } else {
        format!("output NOT switched on: {}", report.switch_on_problem)
    };
    format!("{limits}; {output}")
}

/// The first group that was refused or did not read back the same.
fn describe_write_failure(report: &LimitsWriteReport) -> String {
    report
        .results
        .iter()
        .find(|result| result.problem.is_some() || !result.does_read_back_match)
        .map(|result| format!("{}: {}", result.title, result.problem.clone().unwrap_or_else(|| "read-back differs".into())))
        .unwrap_or_else(|| "not every group was written".into())
}

/// Opens the port again and again until a battery answers, then WRITES the rescue limits and
/// switches both MOSFETs on straight away, with no password and no confirm box: arming catch mode
/// is the consent. A pack that is still awake afterwards stays connected and catch mode stops; a
/// pack that switched off again mid-write is simply caught the next time it powers up.
fn catch_until_stopped(app: AppHandle, request: CatchRequest, generation: u64) {
    let state = app.state::<AppState>();
    let is_current =
        || state.is_catching.load(Ordering::SeqCst) && state.catch_generation.load(Ordering::SeqCst) == generation;
    let baud_rates: Vec<u32> = if request.baud_rate == 0 {
        port_scanner::PACE_BAUD_RATES.to_vec()
    } else {
        vec![request.baud_rate]
    };
    let watched = if request.port_name.is_empty() { "any port".to_string() } else { request.port_name.clone() };
    let mut attempt_count = 0u32;
    while is_current() {
        let candidates = catch_candidates(&request.port_name);
        if candidates.is_empty() {
            report_catch_status(&app, true, attempt_count, &format!("waiting for {watched} to appear"));
            std::thread::sleep(CATCH_RETRY_PAUSE);
            continue;
        }
        for candidate in candidates {
            if !is_current() {
                break;
            }
            attempt_count += 1;
            report_catch_status(&app, true, attempt_count, &format!("listening on {}", candidate.port_name));
            let Ok(mut connection) = port_scanner::catch_waking_battery(&candidate, &baud_rates, request.address) else {
                continue;
            };
            let pack = describe_pack(&connection);
            let _ = app.emit("log", format!("Caught {pack} after {attempt_count} tries: writing now."));
            report_catch_status(&app, true, attempt_count, &format!("caught {pack}: writing"));
            let options = RescueOptions { is_full_settings_copy_wanted: false, is_repeat_allowed: true };
            let report = lower_limits_and_switch_on(&app, &state, &mut connection, request.utc_offset_minutes, options);
            let address = connection.battery.address;
            let is_still_awake = port_scanner::read_analog(&mut connection.link, address).is_ok();
            let _ = app.emit("log", format!("Catch: {}.", describe_one_click_report(&report)));
            if is_still_awake {
                state.is_catching.store(false, Ordering::SeqCst);
                let _ = app.emit("log", format!("{pack} is still awake: catch mode stopped, the pack is connected."));
                report_catch_status(&app, false, attempt_count, &format!("caught {pack}"));
                set_connection(&app, &state, connection);
                return;
            }
            // It switched off again: the port closes with the connection and the next round waits
            // for the pack to power up once more.
            let _ = app.emit("log", "The pack switched off again. Waiting for it to power up.".to_string());
        }
        std::thread::sleep(CATCH_RETRY_PAUSE);
    }
    report_catch_status(&app, false, attempt_count, "stopped");
}

/// Arms catch mode. Closes the battery connection (the port must be free), then opens the port
/// over and over; the first battery that answers is WRITTEN to at once, with no password and no
/// confirm box. For a pack that switches itself off seconds after it is powered up.
#[tauri::command]
fn start_catching(
    app: AppHandle,
    state: State<AppState>,
    port_name: String,
    baud_rate: u32,
    address: u8,
    utc_offset_minutes: i32,
) -> Result<(), String> {
    // Also stops any catch thread that is already running.
    close_connections(&app, &state);
    let generation = state.catch_generation.fetch_add(1, Ordering::SeqCst) + 1;
    state.is_catching.store(true, Ordering::SeqCst);
    let watched = if port_name.is_empty() { "every port".to_string() } else { port_name.clone() };
    let _ = app.emit(
        "log",
        format!("Catch mode armed on {watched}: the next battery that answers gets the rescue limits and both MOSFETs on."),
    );
    report_catch_status(&app, true, 0, &format!("listening on {watched}"));
    let request = CatchRequest { port_name, baud_rate, address, utc_offset_minutes };
    let app_for_thread = app.clone();
    std::thread::spawn(move || catch_until_stopped(app_for_thread, request, generation));
    Ok(())
}

#[tauri::command]
fn stop_catching(app: AppHandle, state: State<AppState>) {
    let was_running = state.is_catching.swap(false, Ordering::SeqCst);
    if was_running {
        let _ = app.emit("log", "Catch mode stopped.");
    }
    report_catch_status(&app, false, 0, "off");
}

/// What Restore will write back, with no serial I/O: the rescue backup of the connected pack, or,
/// without one, the safe defaults when the cell protect the poll read is below them.
#[tauri::command]
fn get_rescue_status(app: AppHandle, state: State<AppState>, cell_under_voltage_protect_mv: Option<u16>) -> Option<RescueStatus> {
    if let Some((path, backup)) = find_active_rescue_backup(&app, &connected_serial_number(&state)?) {
        return Some(RescueStatus {
            has_backup: true,
            backup_path: path.display().to_string(),
            saved_at: backup.saved_at,
            restore_above_cell_voltage_mv: backup.restore_above_cell_voltage_mv,
            restore_above_pack_voltage_mv: backup.restore_above_pack_voltage_mv,
        });
    }
    if !low_voltage_rescue::is_below_safe_defaults(cell_under_voltage_protect_mv?) {
        return None;
    }
    let (cell_mv, pack_mv) = low_voltage_rescue::safe_default_restore_thresholds_mv();
    Some(RescueStatus {
        has_backup: false,
        backup_path: String::new(),
        saved_at: String::new(),
        restore_above_cell_voltage_mv: cell_mv,
        restore_above_pack_voltage_mv: pack_mv,
    })
}

/// Anyone: once the pack is charged above the recover values, WRITES the saved limits back,
/// or the safe defaults when there is no backup.
#[tauri::command]
async fn restore_normal_limits(app: AppHandle) -> Result<LimitsWriteReport, String> {
    // No password: it only puts the safer limits back (the 1-click wake-up has no password either).
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = running_connection(&mut connection)?;
        let backup = find_active_rescue_backup(&app, &connection.battery.serial_number);
        let (restore_above_cell_mv, restore_above_pack_mv) = match &backup {
            Some((_, backup)) => (backup.restore_above_cell_voltage_mv, backup.restore_above_pack_voltage_mv),
            None => low_voltage_rescue::safe_default_restore_thresholds_mv(),
        };
        let address = connection.battery.address;
        let live = live_data::read_live_data(&mut connection.link, address)?;
        let lowest_cell_mv = lowest_cell_voltage_mv(&live)?;
        if lowest_cell_mv as u32 <= restore_above_cell_mv || live.analog.pack_voltage_mv <= restore_above_pack_mv {
            return Err(format!(
                "Charge first: the lowest cell must be above {:.3} V and the pack above {:.2} V (now {:.3} V, {:.2} V).",
                restore_above_cell_mv as f64 / 1000.0,
                restore_above_pack_mv as f64 / 1000.0,
                lowest_cell_mv as f64 / 1000.0,
                live.analog.pack_voltage_mv as f64 / 1000.0
            ));
        }
        let current_infos = low_voltage_rescue::read_rescue_groups(&mut connection.link, address)?;
        let changes = match &backup {
            Some((path, backup)) => {
                let _ = app.emit("log", format!("Restoring the saved limits on {} from {}", describe_pack(connection), path.display()));
                low_voltage_rescue::plan_restore(&backup.original_infos()?, &current_infos)?
            }
            None => {
                let _ = app.emit("log", format!("No rescue backup: restoring the safe default limits on {}", describe_pack(connection)));
                low_voltage_rescue::plan_restore_safe_defaults(&current_infos)?
            }
        };
        let results = low_voltage_rescue::write_in_order(&mut connection.link, address, &changes, |result| log_write_result(&app, result));
        let is_complete = is_every_write_good(&results, changes.len());
        let mut backup_path = String::new();
        if let Some((path, _)) = &backup {
            backup_path = path.display().to_string();
            if is_complete {
                // Renamed, so the banner no longer shows for this pack.
                let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default().replace(".json", RESTORED_SUFFIX);
                let restored_path = path.with_file_name(file_name);
                if std::fs::rename(path, &restored_path).is_ok() {
                    backup_path = restored_path.display().to_string();
                }
            }
        }
        if is_complete {
            let _ = app.emit("log", "Normal limits restored.");
            // The cell grid colours and the banner check use the new limits.
            let _ = app.emit("cell-limits", live_data::read_cell_voltage_limits(&mut connection.link, address).ok());
        }
        *state.settings_snapshot.lock().unwrap() = None;
        Ok(LimitsWriteReport { backup_path, results, is_complete })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// The model of the connected pack, if its app is running (a pack in the bootloader cannot say).
fn connected_pack_model(state: &AppState) -> Option<String> {
    let connection = state.connection.lock().unwrap();
    connection
        .as_ref()
        .filter(|connection| connection.battery.state == BatteryState::AppRunning && !connection.battery.model.is_empty())
        .map(|connection| connection.battery.model.clone())
}

/// The file checks (read-only): OTA unwrap, vector table, size, version, model.
#[tauri::command]
fn check_firmware_file(state: State<AppState>, file_name: String, bytes: Vec<u8>) -> FirmwareCheck {
    firmware_file::check_firmware_file(&file_name, &bytes, connected_pack_model(&state).as_deref())
}

/// Checks the file again (with the connected pack's model); `Err` lists why it is refused.
fn check_file_before_sending(state: &AppState, file_name: &str, bytes: &[u8]) -> Result<FirmwareCheck, String> {
    let check = firmware_file::check_firmware_file(file_name, bytes, connected_pack_model(state).as_deref());
    if !check.is_usable {
        let problems: Vec<String> = check.items.iter().filter(|item| !item.is_ok).map(|item| format!("{}: {}", item.name, item.detail)).collect();
        return Err(format!("file refused, nothing sent. {}", problems.join("; ")));
    }
    Ok(check)
}

fn log_file_to_send(reporter: &EventReporter, file_name: &str, check: &FirmwareCheck) {
    reporter.log(&format!(
        "File: {file_name}, {:?}, sending {} bytes, version {}, SHA-256 {}",
        check.kind,
        check.image.len(),
        check.version.as_deref().unwrap_or("?"),
        check.image_sha256
    ));
}

/// Technician: the normal update of the connected pack. The app is told to jump to the bootloader,
/// then only the plain image is sent (an OTA wrapper is removed first). No unstick routine.
#[tauri::command]
async fn update_firmware(app: AppHandle, file_name: String, bytes: Vec<u8>) -> Result<bool, String> {
    let state = app.state::<AppState>();
    require_access(&state, AccessLevel::Technician)?;
    let battery = state.connection.lock().unwrap().as_ref().map(|connection| connection.battery.clone()).ok_or("connect to the battery first")?;
    let check = check_file_before_sending(&state, &file_name, &bytes)?;
    let model_code = check.model_code.clone().ok_or("the file name has no PACE model code (like P21939V400-52488)")?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        // The update opens the port itself, so let go of it first.
        close_connections(&app, &state);
        *state.bootloader_console.lock().unwrap() = None;
        let reporter = EventReporter { app };
        log_file_to_send(&reporter, &file_name, &check);
        let is_in_bootloader = battery.state == BatteryState::InBootloader;
        Repairer::new(&reporter, battery.port_name).update(battery.address, battery.baud_rate, &model_code, &check.image, is_in_bootloader)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Technician: recovery of a pack stuck in the bootloader (with the unstick routine).
#[tauri::command]
async fn repair(app: AppHandle, port_name: String, file_name: String, bytes: Vec<u8>) -> Result<bool, String> {
    let state = app.state::<AppState>();
    require_access(&state, AccessLevel::Technician)?;
    let check = check_file_before_sending(&state, &file_name, &bytes)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        // The recovery opens the port itself, so let go of it first.
        close_connections(&app, &state);
        *state.bootloader_console.lock().unwrap() = None;
        let reporter = EventReporter { app };
        log_file_to_send(&reporter, &file_name, &check);
        Repairer::new(&reporter, port_name).recover(&check.image)
    })
    .await
    .map_err(|error| error.to_string())?
}

// --- Recovery: bootloader console ---

/// Admin: opens the port for sending bootloader commands by hand (closes the battery connection).
#[tauri::command]
async fn console_open(app: AppHandle, port_name: String, baud_rate: u32) -> Result<String, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        close_connections(&app, &state);
        let mut console = state.bootloader_console.try_lock().map_err(|_| "the console is busy (a sweep is running)".to_string())?;
        *console = None;
        *console = Some(BootloaderConsole::open(&port_name, baud_rate)?);
        Ok(format!("Console open on {port_name} at {baud_rate} baud."))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Stops a running sweep; the port closes when it has stopped.
#[tauri::command]
fn console_close(state: State<AppState>) {
    state.is_console_sweep_cancelled.store(true, Ordering::SeqCst);
    *state.bootloader_console.lock().unwrap() = None;
}

fn with_console<T>(state: &AppState, action: impl FnOnce(&mut BootloaderConsole) -> Result<T, String>) -> Result<T, String> {
    let mut console = state.bootloader_console.try_lock().map_err(|_| "the console is busy (a sweep is running)".to_string())?;
    action(console.as_mut().ok_or("open the console first")?)
}

/// Admin: sends `AA 55 command LEN data XOR` and returns the exchange as one log line.
#[tauri::command]
async fn console_send_command(app: AppHandle, command: u8, data_hex: String, timeout_ms: u64) -> Result<String, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    let data = bootloader::parse_hex_bytes(&data_hex)?;
    if data.len() > 255 {
        return Err(format!("{} data bytes; a frame holds at most 255", data.len()));
    }
    tauri::async_runtime::spawn_blocking(move || {
        with_console(&app.state::<AppState>(), |console| {
            let exchange = console.send_command(command, &data, Duration::from_millis(timeout_ms))?;
            Ok(format!("{command:02X} {}", exchange.describe()))
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Admin: sends raw bytes as typed (e.g. 140 × FF, or a PACE `~` frame) and returns the exchange.
#[tauri::command]
async fn console_send_raw(app: AppHandle, bytes_hex: String, timeout_ms: u64) -> Result<String, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    let bytes = bootloader::parse_hex_bytes(&bytes_hex)?;
    if bytes.is_empty() {
        return Err("nothing to send".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        with_console(&app.state::<AppState>(), |console| Ok(format!("raw {}", console.send_raw(&bytes, Duration::from_millis(timeout_ms))?.describe())))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Admin: sends a range of commands once each; every reply goes to the log. Stop with `console_stop`.
#[tauri::command]
async fn console_sweep(app: AppHandle, plan: SweepPlan) -> Result<(), String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    if plan.first_command > plan.last_command {
        return Err("the first command is after the last".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        state.is_console_sweep_cancelled.store(false, Ordering::SeqCst);
        let reporter = EventReporter { app: app.clone() };
        with_console(&state, |console| console.sweep(&plan, &reporter, &|| state.is_console_sweep_cancelled.load(Ordering::SeqCst)))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn console_stop(state: State<AppState>) {
    state.is_console_sweep_cancelled.store(true, Ordering::SeqCst);
}

/// Console preset data from the checked image: the length for 0x62 and one block for 0x63.
#[derive(serde::Serialize)]
struct ConsoleFileData {
    length_hex: String,
    block_hex: String,
}

#[tauri::command]
fn console_file_data(state: State<AppState>, file_name: String, bytes: Vec<u8>, offset: usize) -> Result<ConsoleFileData, String> {
    let check = check_file_before_sending(&state, &file_name, &bytes)?;
    if offset >= check.image.len() || offset % bootloader::BLOCK_SIZE != 0 {
        return Err(format!("the offset must be a multiple of 128 below {}", check.image.len()));
    }
    Ok(ConsoleFileData {
        length_hex: bootloader::hex_with_spaces(&(check.image.len() as u32).to_be_bytes(), 4),
        block_hex: bootloader::hex_with_spaces(&bootloader::build_block_data(&check.image, offset), usize::MAX),
    })
}

// --- Calibration and control ---

#[derive(serde::Serialize)]
struct CalibrationValues {
    analog: Option<AnalogData>,
    capacity: Option<CapacityInfo>,
    clock: Option<ClockTime>,
    voltage_state_of_charge: Option<pace_calibration::VoltageStateOfChargeEstimate>,
    problems: Vec<String>,
}

/// One write and what the pack reads for that item before and after it.
#[derive(serde::Serialize)]
struct BeforeAfter<T: serde::Serialize> {
    title: String,
    before: T,
    after: T,
}

/// The connected pack with its app running (calibration and control need it).
fn running_connection(connection: &mut Option<Connection>) -> Result<&mut Connection, String> {
    connection
        .as_mut()
        .filter(|connection| connection.battery.state == BatteryState::AppRunning)
        .ok_or_else(|| "not connected to a running pack".to_string())
}

/// "model SN … on COMx ADR n", for the log line of every write.
fn describe_pack(connection: &Connection) -> String {
    let battery = &connection.battery;
    format!("{} SN {} on {} ADR {}", battery.model, battery.serial_number, battery.port_name, battery.address)
}

fn read_analog(connection: &mut Connection) -> Result<AnalogData, String> {
    let address = connection.battery.address;
    pace_commands::parse_analog(&pace_calibration::read_info(&mut connection.link, address, pace_commands::CID2_ANALOG, &[1])?)
}

/// Live readings, capacity (A6) and clock (B1); read-only.
#[tauri::command]
async fn read_calibration_values(app: AppHandle) -> Result<CalibrationValues, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = running_connection(&mut connection)?;
        let address = connection.battery.address;
        let mut problems = Vec::new();
        // Not fatal: capacity and clock (and so Set SOC) still work when 0x42 does not answer here.
        let analog = read_analog(connection).map_err(|problem| problems.push(problem)).ok();
        let capacity = pace_calibration::read_capacity(&mut connection.link, address).map_err(|problem| problems.push(problem)).ok();
        let clock = pace_calibration::read_clock(&mut connection.link, address).map_err(|problem| problems.push(problem)).ok();
        let voltage_state_of_charge = analog.as_ref().and_then(pace_calibration::estimate_state_of_charge_from_voltage);
        Ok(CalibrationValues { analog, capacity, clock, voltage_state_of_charge, problems })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Admin: checks the measured value against the live reading, WRITES the calibration, re-reads.
#[tauri::command]
async fn calibrate(app: AppHandle, target: CalibrationTarget, measured: i64) -> Result<BeforeAfter<i64>, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = running_connection(&mut connection)?;
        let before = read_analog(connection)?;
        let info = pace_calibration::build_calibration_info(target, measured, &before)?;
        let _ = app.emit("log", format!("Calibrating {} to {measured} on {}…", target.title(), describe_pack(connection)));
        let address = connection.battery.address;
        pace_calibration::send_write(&mut connection.link, address, target.cid2(), &info)?;
        std::thread::sleep(CALIBRATION_SETTLE_TIME);
        let after = read_analog(connection)?;
        let report = BeforeAfter { title: target.title().into(), before: target.live_reading(&before), after: target.live_reading(&after) };
        let _ = app.emit("log", format!("{}: {} → {}", report.title, report.before, report.after));
        Ok(report)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Admin: WRITES remaining/full/design capacity (A7), or only the SOC when `state_of_charge_percent` is given.
#[tauri::command]
async fn write_capacity(
    app: AppHandle,
    capacity: Option<CapacityInfo>,
    state_of_charge_percent: Option<u8>,
) -> Result<BeforeAfter<CapacityInfo>, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = running_connection(&mut connection)?;
        let address = connection.battery.address;
        let before = pace_calibration::read_capacity(&mut connection.link, address)?;
        let new_capacity = match (capacity, state_of_charge_percent) {
            (_, Some(percent)) => pace_calibration::capacity_for_state_of_charge(&before, percent)?,
            (Some(capacity), None) => capacity,
            (None, None) => return Err("nothing to write".into()),
        };
        let info = pace_calibration::build_capacity_info(&new_capacity)?;
        let _ = app.emit("log", format!("Writing capacity (A7) {new_capacity:?} on {}…", describe_pack(connection)));
        pace_calibration::send_write(&mut connection.link, address, pace_calibration::CID2_SET_CAPACITY, &info)?;
        let after = pace_calibration::read_capacity(&mut connection.link, address)?;
        let _ = app.emit("log", format!("Capacity: {before:?} → {after:?}"));
        Ok(BeforeAfter { title: "Capacity".into(), before, after })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Admin: WRITES the pack clock (B2), then reads it back.
#[tauri::command]
async fn set_clock(app: AppHandle, time: ClockTime) -> Result<BeforeAfter<String>, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = running_connection(&mut connection)?;
        let address = connection.battery.address;
        let info = pace_calibration::build_clock_info(&time)?;
        let before = pace_calibration::read_clock(&mut connection.link, address).map_or_else(|problem| problem, |clock| clock.to_text());
        let _ = app.emit("log", format!("Setting the clock to {} on {}…", time.to_text(), describe_pack(connection)));
        pace_calibration::send_write(&mut connection.link, address, pace_calibration::CID2_SET_CLOCK, &info)?;
        let after = pace_calibration::read_clock(&mut connection.link, address)?.to_text();
        let _ = app.emit("log", format!("Clock: {before} → {after}"));
        Ok(BeforeAfter { title: "Clock".into(), before, after })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Admin: WRITES one control command (MOSFETs, sleep, balancing, LED, buzzer, clear history).
#[tauri::command]
async fn run_control_action(app: AppHandle, action: ControlAction) -> Result<(), String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = running_connection(&mut connection)?;
        let address = connection.battery.address;
        let (cid2, info) = action.request();
        let _ = app.emit("log", format!("{} ({cid2:02X}) on {}…", action.title(), describe_pack(connection)));
        let write_result = pace_calibration::send_write(&mut connection.link, address, cid2, &info);
        if let Some(should_be_locked) = action.expected_system_lock() {
            // The pack stays silent when the lock is already in the asked state, so check the flag instead.
            let alarms = pace_commands::parse_alarms(&pace_calibration::read_info(&mut connection.link, address, pace_commands::CID2_ALARMS, &[1])?)?;
            let is_locked = alarms.control_flags & pace_calibration::SYSTEM_LOCK_CONTROL_FLAG != 0;
            if is_locked != should_be_locked {
                return Err(format!("{}: lock is still {}", action.title(), if is_locked { "on" } else { "off" }));
            }
            let _ = app.emit("log", format!("{}: done, system lock is {}", action.title(), if is_locked { "on" } else { "off" }));
            return Ok(());
        }
        write_result?;
        let _ = app.emit("log", format!("{}: accepted (RTN 0)", action.title()));
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Admin: WRITES the BMS SN (C3) or pack SN (C4), then reads both back (C2).
#[tauri::command]
async fn write_serial_number(app: AppHandle, kind: SerialNumberKind, serial_number: String) -> Result<FoundBattery, String> {
    require_access(&app.state::<AppState>(), AccessLevel::Admin)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut connection = state.connection.lock().unwrap();
        let connection = running_connection(&mut connection)?;
        let address = connection.battery.address;
        let (cid2, info) = pace_calibration::build_serial_number_request(kind, &serial_number)?;
        let _ = app.emit("log", format!("Writing {kind:?} SN {serial_number} ({cid2:02X}) on {}…", describe_pack(connection)));
        pace_calibration::send_write(&mut connection.link, address, cid2, &info)?;
        let (model, read_back) = live_data::read_model_and_serial_number(&mut connection.link, address)?;
        let _ = app.emit("log", format!("Pack SN now reads {read_back}"));
        connection.battery.model = model;
        connection.battery.serial_number = read_back;
        let _ = app.emit("connection", Some(connection.battery.clone()));
        Ok(connection.battery.clone())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Reads the history log (A1, read-only); emits `history-record` per record.
/// The port is held for one record at a time, so polling and Disconnect still get a turn.
#[tauri::command]
async fn read_history(app: AppHandle) -> Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        state.is_history_read_cancelled.store(false, Ordering::SeqCst);
        let pack_identity = |connection: &Connection| (connection.battery.port_name.clone(), connection.battery.address);
        let started_on = pack_identity(running_connection(&mut state.connection.lock().unwrap())?);
        let mut records = Vec::new();
        let mut problem = None;
        for index in 0..pace_calibration::MAXIMUM_HISTORY_RECORDS as u16 {
            if state.is_history_read_cancelled.load(Ordering::SeqCst) {
                break;
            }
            let mut connection = state.connection.lock().unwrap();
            let Ok(connection) = running_connection(&mut connection) else {
                problem = Some("disconnected".to_string());
                break;
            };
            if pack_identity(connection) != started_on {
                problem = Some("another pack was selected".to_string());
                break;
            }
            let address = connection.battery.address;
            match pace_calibration::read_history_record(&mut connection.link, address, index) {
                Ok(Some(record)) => {
                    let _ = app.emit("history-record", &record);
                    records.push(record);
                }
                Ok(None) => break,
                Err(error) => {
                    problem = Some(error);
                    break;
                }
            }
        }
        if let Some(problem) = &problem {
            let _ = app.emit("log", format!("History read stopped: {problem}"));
        }
        let count = records.len();
        *state.history_records.lock().unwrap() = records;
        match problem {
            Some(problem) if count == 0 => Err(problem),
            _ => Ok(count),
        }
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn stop_history_read(state: State<AppState>) {
    state.is_history_read_cancelled.store(true, Ordering::SeqCst);
}

/// Saves the last history read as `Documents\Solis Storage Tools\history\<SN>_history_<date>.csv`.
#[tauri::command]
fn export_history_csv(app: AppHandle, state: State<AppState>, utc_offset_minutes: i32) -> Result<String, String> {
    let records = state.history_records.lock().unwrap();
    if records.is_empty() {
        return Err("read the history first".into());
    }
    let serial_number =
        state.connection.lock().unwrap().as_ref().map(|connection| connection.battery.serial_number.clone()).unwrap_or_default();
    let file_name = settings_file_name(&serial_number, "history", utc_offset_minutes).replace(".xml", ".csv");
    let path = documents_folder(&app, HISTORY_FOLDER)?.join(file_name);
    std::fs::write(&path, pace_calibration::history_csv(&records)).map_err(|error| format!("cannot save {}: {error}", path.display()))?;
    Ok(path.display().to_string())
}

/// Asks GitHub for the latest release. Errors (offline) are shown quietly by the UI.
#[tauri::command]
async fn check_for_update() -> Result<self_update::UpdateCheck, String> {
    tauri::async_runtime::spawn_blocking(|| self_update::check_for_update(env!("CARGO_PKG_VERSION")))
        .await
        .map_err(|error| error.to_string())?
}

/// Downloads the latest exe, swaps it in place of this one and restarts. Only while disconnected,
/// so it never cuts off a write or firmware update.
#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    {
        let state = app.state::<AppState>();
        let is_connected = state.connection.try_lock().map_or(true, |connection| connection.is_some());
        if is_connected {
            return Err("Disconnect from the battery first".into());
        }
    }
    tauri::async_runtime::spawn_blocking(move || {
        let check = self_update::check_for_update(env!("CARGO_PKG_VERSION"))?;
        let download_url = match (check.is_update_available, check.download_url) {
            (true, Some(url)) => url,
            _ => return Err(format!("Already up to date ({})", check.current_version)),
        };
        let exe_path = std::env::current_exe().map_err(|error| error.to_string())?;
        let _ = app.emit("log", format!("Downloading version {}…", check.latest_version));
        self_update::download_and_replace(&exe_path, &download_url)?;
        let _ = app.emit("log", format!("Updated to {}, restarting…", check.latest_version));
        std::process::Command::new(&exe_path).spawn().map_err(|error| format!("updated, but cannot restart: {error}"))?;
        app.exit(0);
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

fn main() {
    if let Ok(exe_path) = std::env::current_exe() {
        std::thread::spawn(move || self_update::remove_old_exe(&exe_path));
    }
    tauri::Builder::default()
        .manage(AppState::default())
        .setup(|app| {
            let store = load_password_store(app.handle());
            *app.state::<AppState>().password_store.lock().unwrap() = store;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_ports,
            get_last_port,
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
            get_settings_layout,
            read_settings,
            check_settings,
            write_settings,
            restore_default_settings,
            export_settings_xml,
            import_settings_xml,
            read_calibration_values,
            calibrate,
            write_capacity,
            set_clock,
            run_control_action,
            write_serial_number,
            read_history,
            stop_history_read,
            export_history_csv,
            plan_low_voltage_rescue,
            run_low_voltage_rescue,
            lower_limits_and_switch_mosfets_on,
            start_catching,
            stop_catching,
            get_rescue_status,
            restore_normal_limits,
            check_firmware_file,
            update_firmware,
            repair,
            console_open,
            console_close,
            console_send_command,
            console_send_raw,
            console_sweep,
            console_stop,
            console_file_data,
            check_for_update,
            install_update
        ])
        .run(tauri::generate_context!())
        .expect("failed to start");
}
