//! Low-voltage rescue: lowers the under-voltage limits below the present voltage so a deep-discharged
//! pack stays awake long enough to be charged, and later puts the saved limits back. No Tauri types here.
//!
//! The calculation is pure (unit-tested on the COM7 fixtures). Every value only ever goes down, and the
//! result must pass the same limits and ordering rules as the Settings tab.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::pace_frame;
use crate::pace_settings::{self, GroupChange, GroupWriteResult, SettingValues};
use crate::serial_link::SerialLink;

/// The groups the rescue changes, in the rescue write order: the lowest limits go down first, so after
/// every single write the sleep voltage stays below the 1st-level protect and the 2nd level below the
/// 1st. Restore writes them in the reverse order.
pub const RESCUE_GROUP_KEYS: [&str; 5] =
    ["sleep", "second_cell_under_voltage", "second_pack_under_voltage", "cell_under_voltage", "pack_under_voltage"];

pub const CELL_COUNT: i64 = 16;
/// Below this there is no room for protect, recover and the 2nd level above 2.00 V: refuse.
pub const MINIMUM_RESCUE_CELL_VOLTAGE_MV: i64 = 2150;
/// The 2nd level and the sleep voltage never go below this.
const LOWEST_CELL_LIMIT_MV: i64 = 2000;
/// The 1st-level protect never goes below this, so the 2nd level still fits under it.
const LOWEST_CELL_PROTECT_MV: i64 = 2050;
const PROTECT_BELOW_PRESENT_MV: i64 = 150;
const RECOVER_BELOW_PRESENT_MV: i64 = 100;
const RECOVER_ABOVE_PROTECT_MV: i64 = 50;
const SECOND_LEVEL_BELOW_FIRST_MV: i64 = 100;
const SLEEP_BELOW_PROTECT_MV: i64 = 50;

/// One under-voltage group in mV (per cell, or for the whole pack).
#[derive(Debug, Clone, Copy, PartialEq)]
struct UnderVoltageLimits {
    alarm_mv: i64,
    protect_mv: i64,
    recover_mv: i64,
    alarm_recover_mv: i64,
}

impl UnderVoltageLimits {
    fn fields(&self) -> [(&'static str, i64); 4] {
        [("alarm", self.alarm_mv), ("protect", self.protect_mv), ("recover", self.recover_mv), ("alarm_recover", self.alarm_recover_mv)]
    }
}

/// 1st level: protect 150 mV/cell below the present voltage (not under the floor), recover 50 mV/cell
/// above protect or 100 mV/cell below the present voltage, whichever is higher; alarms at recover.
fn first_level_limits(present_mv: i64, cell_count: i64) -> UnderVoltageLimits {
    let protect_mv = (present_mv - PROTECT_BELOW_PRESENT_MV * cell_count).max(LOWEST_CELL_PROTECT_MV * cell_count);
    let recover_mv = (protect_mv + RECOVER_ABOVE_PROTECT_MV * cell_count).max(present_mv - RECOVER_BELOW_PRESENT_MV * cell_count);
    UnderVoltageLimits { alarm_mv: recover_mv, protect_mv, recover_mv, alarm_recover_mv: recover_mv }
}

/// 2nd level: 100 mV/cell below the 1st level, not under 2.00 V/cell, and still in order.
fn second_level_limits(first: &UnderVoltageLimits, cell_count: i64) -> UnderVoltageLimits {
    let gap_mv = SECOND_LEVEL_BELOW_FIRST_MV * cell_count;
    let protect_mv = (first.protect_mv - gap_mv).max(LOWEST_CELL_LIMIT_MV * cell_count);
    let recover_mv = (first.recover_mv - gap_mv).max(protect_mv + RECOVER_ABOVE_PROTECT_MV * cell_count);
    UnderVoltageLimits {
        alarm_mv: (first.alarm_mv - gap_mv).max(protect_mv),
        protect_mv,
        recover_mv,
        alarm_recover_mv: (first.alarm_recover_mv - gap_mv).max(recover_mv),
    }
}

fn volts_to_millivolts(volts: f64) -> i64 {
    (volts * 1000.0).round() as i64
}

fn millivolts_to_volts(millivolts: i64) -> f64 {
    millivolts as f64 / 1000.0
}

/// Only the rescue groups from `infos`; all of them must be there.
fn rescue_infos(infos: &BTreeMap<String, Vec<u8>>) -> Result<BTreeMap<String, Vec<u8>>, String> {
    RESCUE_GROUP_KEYS
        .iter()
        .map(|key| infos.get(*key).map(|info| (key.to_string(), info.clone())).ok_or_else(|| format!("{key} was not read")))
        .collect()
}

fn value_mv(values: &SettingValues, key: &str) -> Result<i64, String> {
    values.get(key).map(|volts| volts_to_millivolts(*volts)).ok_or_else(|| format!("{key} was not read"))
}

/// `changes` sorted into `order` (group keys).
fn sort_changes(mut changes: Vec<GroupChange>, order: &[&str]) -> Vec<GroupChange> {
    changes.sort_by_key(|change| order.iter().position(|key| *key == change.group_key));
    changes
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RescuePlan {
    pub lowest_cell_voltage_mv: u16,
    pub pack_voltage_mv: u32,
    /// In write order.
    pub changes: Vec<GroupChange>,
    /// The original 1st-level recover values: restoring is allowed once the pack is above both.
    pub restore_above_cell_voltage_mv: u32,
    pub restore_above_pack_voltage_mv: u32,
}

/// Works out the rescue limits from the live readings and the groups as read (`old_infos`).
pub fn plan_rescue(lowest_cell_voltage_mv: u16, pack_voltage_mv: u32, old_infos: &BTreeMap<String, Vec<u8>>) -> Result<RescuePlan, String> {
    let infos = rescue_infos(old_infos)?;
    let old_values = pace_settings::decode_all(&infos);
    let lowest_cell_mv = lowest_cell_voltage_mv as i64;
    let pack_mv = pack_voltage_mv as i64;
    if lowest_cell_mv < MINIMUM_RESCUE_CELL_VOLTAGE_MV {
        return Err(format!(
            "The lowest cell is {:.3} V, below {:.2} V: there is no room left to lower the limits. \
             Use a charger that can force-charge the pack, or PbmsTools test mode.",
            millivolts_to_volts(lowest_cell_mv),
            millivolts_to_volts(MINIMUM_RESCUE_CELL_VOLTAGE_MV)
        ));
    }
    if pack_mv < MINIMUM_RESCUE_CELL_VOLTAGE_MV * CELL_COUNT {
        return Err(format!("The pack reads {:.2} V, too low for 16 cells at {:.3} V: check the readings.", millivolts_to_volts(pack_mv), millivolts_to_volts(lowest_cell_mv)));
    }
    let normal_alarm_recover_mv = value_mv(&old_values, "cell_under_voltage.alarm_recover")?;
    if lowest_cell_mv > normal_alarm_recover_mv {
        return Err(format!(
            "No rescue needed: the lowest cell ({:.3} V) is above the normal under-voltage limits ({:.3} V).",
            millivolts_to_volts(lowest_cell_mv),
            millivolts_to_volts(normal_alarm_recover_mv)
        ));
    }

    let cell = first_level_limits(lowest_cell_mv, 1);
    let pack = first_level_limits(pack_mv, CELL_COUNT);
    let targets = [
        ("cell_under_voltage", cell),
        ("pack_under_voltage", pack),
        ("second_cell_under_voltage", second_level_limits(&cell, 1)),
        ("second_pack_under_voltage", second_level_limits(&pack, CELL_COUNT)),
    ];
    // Only ever lower a value. Old and target values are each in order, so their minimum is too.
    let mut values = old_values.clone();
    for (group_key, limits) in targets {
        for (field_key, target_mv) in limits.fields() {
            let key = format!("{group_key}.{field_key}");
            let new_mv = value_mv(&old_values, &key)?.min(target_mv);
            values.insert(key, millivolts_to_volts(new_mv));
        }
    }
    let new_protect_mv = value_mv(&values, "cell_under_voltage.protect")?;
    let sleep_mv = value_mv(&old_values, "sleep.cell_voltage")?.min((new_protect_mv - SLEEP_BELOW_PROTECT_MV).max(LOWEST_CELL_LIMIT_MV));
    values.insert("sleep.cell_voltage".into(), millivolts_to_volts(sleep_mv));

    let plan = pace_settings::plan_write(&infos, &values);
    if !plan.problems.is_empty() {
        let messages: Vec<String> = plan.problems.iter().map(|problem| problem.message.clone()).collect();
        return Err(format!("The rescue limits break our rules: {}", messages.join("; ")));
    }
    if plan.changes.is_empty() {
        return Err("The limits are already low enough: nothing to change.".into());
    }
    Ok(RescuePlan {
        lowest_cell_voltage_mv,
        pack_voltage_mv,
        changes: sort_changes(plan.changes, &RESCUE_GROUP_KEYS),
        restore_above_cell_voltage_mv: value_mv(&old_values, "cell_under_voltage.recover")? as u32,
        restore_above_pack_voltage_mv: value_mv(&old_values, "pack_under_voltage.recover")? as u32,
    })
}

/// Safe under-voltage limits for this 16S LFP pack, used to restore when there is no backup.
/// They are the COM7 pack's own values (the same as in the PBmsTools export example).
pub const SAFE_DEFAULT_LIMITS: [(&str, f64); 17] = [
    ("cell_under_voltage.alarm", 2.9),
    ("cell_under_voltage.protect", 2.8),
    ("cell_under_voltage.recover", 2.9),
    ("cell_under_voltage.alarm_recover", 3.0),
    ("pack_under_voltage.alarm", 46.4),
    ("pack_under_voltage.protect", 44.8),
    ("pack_under_voltage.recover", 46.4),
    ("pack_under_voltage.alarm_recover", 48.0),
    ("second_cell_under_voltage.alarm", 2.5),
    ("second_cell_under_voltage.protect", 2.4),
    ("second_cell_under_voltage.recover", 2.7),
    ("second_cell_under_voltage.alarm_recover", 2.8),
    ("second_pack_under_voltage.alarm", 40.0),
    ("second_pack_under_voltage.protect", 38.4),
    ("second_pack_under_voltage.recover", 43.2),
    ("second_pack_under_voltage.alarm_recover", 44.8),
    ("sleep.cell_voltage", 3.15),
];

pub fn safe_default_values() -> SettingValues {
    SAFE_DEFAULT_LIMITS.iter().map(|(key, value)| (key.to_string(), *value)).collect()
}

fn safe_default_mv(key: &str) -> u32 {
    SAFE_DEFAULT_LIMITS.iter().find(|(name, _)| *name == key).map_or(0, |(_, volts)| volts_to_millivolts(*volts) as u32)
}

/// Restoring the safe defaults is allowed once the pack is above their recover values.
pub fn safe_default_restore_thresholds_mv() -> (u32, u32) {
    (safe_default_mv("cell_under_voltage.recover"), safe_default_mv("pack_under_voltage.recover"))
}

/// The cell protect on the pack is below the safe default: the limits look lowered (by a rescue
/// whose backup is gone, or by hand).
pub fn is_below_safe_defaults(cell_under_voltage_protect_mv: u16) -> bool {
    (cell_under_voltage_protect_mv as u32) < safe_default_mv("cell_under_voltage.protect")
}

fn restore_order() -> [&'static str; 5] {
    let mut order = RESCUE_GROUP_KEYS;
    order.reverse();
    order
}

/// The writes that put `saved_infos` back over `current_infos`, in restore order (the reverse of
/// the rescue). Our limit checks are skipped on purpose: these are the exact values the pack held.
pub fn plan_restore(saved_infos: &BTreeMap<String, Vec<u8>>, current_infos: &BTreeMap<String, Vec<u8>>) -> Result<Vec<GroupChange>, String> {
    let saved_values = pace_settings::decode_all(&rescue_infos(saved_infos)?);
    let plan = pace_settings::plan_write(&rescue_infos(current_infos)?, &saved_values);
    Ok(sort_changes(plan.changes, &restore_order()))
}

/// The writes that put the safe defaults over `current_infos`, in restore order; checked by our rules.
pub fn plan_restore_safe_defaults(current_infos: &BTreeMap<String, Vec<u8>>) -> Result<Vec<GroupChange>, String> {
    let plan = pace_settings::plan_write(&rescue_infos(current_infos)?, &safe_default_values());
    if !plan.problems.is_empty() {
        let messages: Vec<String> = plan.problems.iter().map(|problem| problem.message.clone()).collect();
        return Err(format!("The safe defaults break our rules on this pack: {}", messages.join("; ")));
    }
    Ok(sort_changes(plan.changes, &restore_order()))
}

/// What the rescue saves before it writes: `backups/<SN>_rescue_<date>.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RescueBackup {
    pub serial_number: String,
    pub model: String,
    pub port_name: String,
    pub saved_at: String,
    pub lowest_cell_voltage_mv: u16,
    pub pack_voltage_mv: u32,
    pub restore_above_cell_voltage_mv: u32,
    pub restore_above_pack_voltage_mv: u32,
    /// Group key → INFO (hex) as read before the rescue.
    pub original_infos: BTreeMap<String, String>,
    /// The same values in volts, for people reading the file.
    pub original_values: SettingValues,
}

impl RescueBackup {
    pub fn new(plan: &RescuePlan, old_infos: &BTreeMap<String, Vec<u8>>, serial_number: &str, model: &str, port_name: &str, saved_at: &str) -> Result<Self, String> {
        let infos = rescue_infos(old_infos)?;
        Ok(Self {
            serial_number: serial_number.to_string(),
            model: model.to_string(),
            port_name: port_name.to_string(),
            saved_at: saved_at.to_string(),
            lowest_cell_voltage_mv: plan.lowest_cell_voltage_mv,
            pack_voltage_mv: plan.pack_voltage_mv,
            restore_above_cell_voltage_mv: plan.restore_above_cell_voltage_mv,
            restore_above_pack_voltage_mv: plan.restore_above_pack_voltage_mv,
            original_values: pace_settings::decode_all(&infos),
            original_infos: infos.iter().map(|(key, info)| (key.clone(), pace_frame::bytes_to_hex(info))).collect(),
        })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|error| format!("not a rescue backup: {error}"))
    }

    pub fn original_infos(&self) -> Result<BTreeMap<String, Vec<u8>>, String> {
        let infos = self
            .original_infos
            .iter()
            .map(|(key, hex)| pace_frame::hex_to_bytes(hex).map(|info| (key.clone(), info)))
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        rescue_infos(&infos)
    }

    /// Restoring now would not trip the pack straight back into under-voltage protection.
    pub fn is_restore_allowed(&self, lowest_cell_voltage_mv: u16, pack_voltage_mv: u32) -> bool {
        lowest_cell_voltage_mv as u32 > self.restore_above_cell_voltage_mv && pack_voltage_mv > self.restore_above_pack_voltage_mv
    }
}

// --- Serial ---

/// Reads the rescue groups (read-only).
pub fn read_rescue_groups(link: &mut SerialLink, address: u8) -> Result<BTreeMap<String, Vec<u8>>, String> {
    RESCUE_GROUP_KEYS
        .iter()
        .map(|key| {
            let group = pace_settings::find_group(key).ok_or_else(|| format!("unknown group {key}"))?;
            let info = pace_settings::read_group_info(link, address, group)?;
            Ok((key.to_string(), info[..group.info_length].to_vec()))
        })
        .collect()
}

/// WRITES `changes` one by one (each read back) and stops at the first that fails, because the
/// next write relies on this one for the order of the limits.
pub fn write_in_order(link: &mut SerialLink, address: u8, changes: &[GroupChange], on_result: impl Fn(&GroupWriteResult)) -> Vec<GroupWriteResult> {
    let mut results = Vec::new();
    for change in changes {
        let result = pace_settings::write_group(link, address, change);
        on_result(&result);
        let is_good = result.problem.is_none() && result.does_read_back_match;
        results.push(result);
        if !is_good {
            break;
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pace_settings::tests::fixture_infos;

    fn changed_value(plan: &RescuePlan, key: &str) -> Option<f64> {
        plan.changes.iter().flat_map(|change| &change.field_changes).find(|field| field.key == key).map(|field| field.new_value)
    }

    /// Applies `changes` one at a time; our rules must hold after every single write.
    fn apply_checking_every_step(infos: &BTreeMap<String, Vec<u8>>, changes: &[GroupChange]) -> BTreeMap<String, Vec<u8>> {
        let mut infos = infos.clone();
        for change in changes {
            infos.insert(change.group_key.clone(), change.new_info.clone());
            assert_eq!(pace_settings::check_values(&pace_settings::decode_all(&infos)), Vec::new(), "after {}", change.group_key);
        }
        infos
    }

    /// In the rescued state the pack must not go to sleep before it protects.
    fn assert_sleep_below_protect(infos: &BTreeMap<String, Vec<u8>>) {
        let values = pace_settings::decode_all(infos);
        assert!(values["sleep.cell_voltage"] < values["cell_under_voltage.protect"]);
    }

    #[test]
    fn rescue_at_2_6_volts_lowers_every_limit_below_the_pack() {
        let infos = fixture_infos();
        let plan = plan_rescue(2600, 41_600, &infos).unwrap();
        let order: Vec<&str> = plan.changes.iter().map(|change| change.group_key.as_str()).collect();
        assert_eq!(order, RESCUE_GROUP_KEYS);
        let expected = [
            ("cell_under_voltage.protect", 2.45),
            ("cell_under_voltage.recover", 2.5),
            ("cell_under_voltage.alarm", 2.5),
            ("cell_under_voltage.alarm_recover", 2.5),
            ("pack_under_voltage.protect", 39.2),
            ("pack_under_voltage.recover", 40.0),
            ("pack_under_voltage.alarm", 40.0),
            ("second_cell_under_voltage.protect", 2.35),
            ("second_cell_under_voltage.recover", 2.4),
            ("second_cell_under_voltage.alarm", 2.4),
            ("second_cell_under_voltage.alarm_recover", 2.4),
            ("second_pack_under_voltage.protect", 37.6),
            ("second_pack_under_voltage.recover", 38.4),
            ("second_pack_under_voltage.alarm", 38.4),
            ("sleep.cell_voltage", 2.4),
        ];
        for (key, value) in expected {
            assert_eq!(changed_value(&plan, key), Some(value), "{key}");
        }
        // Delays and enable flags are left alone.
        assert!(plan.changes.iter().flat_map(|change| &change.field_changes).all(|field| field.unit == "V"));
        assert_eq!((plan.restore_above_cell_voltage_mv, plan.restore_above_pack_voltage_mv), (2900, 46_400));
        assert_sleep_below_protect(&apply_checking_every_step(&infos, &plan.changes));
    }

    #[test]
    fn rescue_near_the_floor_still_fits_the_second_level() {
        let infos = fixture_infos();
        let plan = plan_rescue(2150, 34_400, &infos).unwrap();
        assert_eq!(changed_value(&plan, "cell_under_voltage.protect"), Some(2.05));
        assert_eq!(changed_value(&plan, "cell_under_voltage.recover"), Some(2.1));
        assert_eq!(changed_value(&plan, "second_cell_under_voltage.protect"), Some(2.0));
        assert_eq!(changed_value(&plan, "second_cell_under_voltage.recover"), Some(2.05));
        assert_eq!(changed_value(&plan, "pack_under_voltage.protect"), Some(32.8));
        assert_eq!(changed_value(&plan, "second_pack_under_voltage.protect"), Some(32.0));
        assert_eq!(changed_value(&plan, "sleep.cell_voltage"), Some(2.0));
        assert_sleep_below_protect(&apply_checking_every_step(&infos, &plan.changes));
    }

    /// Protect and recover limit each other, so they are never written one without the other:
    /// both sit in the same group and one write moves them together. Going down (rescue) and
    /// back up (restore), our rules are checked after every single write.
    #[test]
    fn protect_and_recover_move_in_the_same_write() {
        let infos = fixture_infos();
        let plan = plan_rescue(2600, 41_600, &infos).unwrap();
        let level_groups = ["cell_under_voltage", "pack_under_voltage", "second_cell_under_voltage", "second_pack_under_voltage"];
        for group_key in level_groups {
            let change = plan.changes.iter().find(|change| change.group_key == group_key).expect(group_key);
            let changed_keys: Vec<String> = change.field_changes.iter().map(|field| field.key.clone()).collect();
            assert!(changed_keys.contains(&format!("{group_key}.protect")), "{group_key} protect");
            assert!(changed_keys.contains(&format!("{group_key}.recover")), "{group_key} recover");
        }
        let rescued = apply_checking_every_step(&infos, &plan.changes);
        let restore = plan_restore(&infos, &rescued).unwrap();
        let written_order: Vec<&str> = restore.iter().map(|change| change.group_key.as_str()).collect();
        assert_eq!(written_order, restore_order());
        assert_eq!(apply_checking_every_step(&rescued, &restore), infos);
    }

    #[test]
    fn no_room_left_is_refused() {
        let problem = plan_rescue(2100, 34_000, &fixture_infos()).unwrap_err();
        assert!(problem.contains("force-charge"), "{problem}");
    }

    #[test]
    fn a_healthy_pack_needs_no_rescue() {
        let problem = plan_rescue(3200, 51_200, &fixture_infos()).unwrap_err();
        assert!(problem.starts_with("No rescue needed"), "{problem}");
    }

    #[test]
    fn values_only_go_down() {
        // Just under the normal alarm-recover: protect stays 2.80, only recover and the alarms move.
        let infos = fixture_infos();
        let plan = plan_rescue(2990, 47_840, &infos).unwrap();
        assert_eq!(changed_value(&plan, "cell_under_voltage.protect"), None);
        for field in plan.changes.iter().flat_map(|change| &change.field_changes) {
            assert!(field.new_value < field.old_value, "{} {} → {}", field.key, field.old_value, field.new_value);
        }
        assert_sleep_below_protect(&apply_checking_every_step(&infos, &plan.changes));
    }

    #[test]
    fn restore_writes_the_original_bytes_back_in_reverse_order() {
        let original = fixture_infos();
        let plan = plan_rescue(2600, 41_600, &original).unwrap();
        let rescued = apply_checking_every_step(&original, &plan.changes);
        let restore = plan_restore(&original, &rescued).unwrap();
        let order: Vec<&str> = restore.iter().map(|change| change.group_key.as_str()).collect();
        let mut expected_order = RESCUE_GROUP_KEYS;
        expected_order.reverse();
        assert_eq!(order, expected_order);
        for change in &restore {
            assert_eq!(change.new_info, original[&change.group_key], "{}", change.group_key);
        }
        apply_checking_every_step(&rescued, &restore);
        assert!(plan_restore(&original, &original).unwrap().is_empty());
    }

    #[test]
    fn without_a_backup_the_safe_defaults_are_restored() {
        let original = fixture_infos();
        // The safe defaults are this pack's own values, so they change nothing on it…
        assert!(plan_restore_safe_defaults(&original).unwrap().is_empty());
        assert!(!is_below_safe_defaults(2800));
        // …and undo a rescue in the same order as a backup would.
        let plan = plan_rescue(2600, 41_600, &original).unwrap();
        let rescued = apply_checking_every_step(&original, &plan.changes);
        assert!(is_below_safe_defaults(2450));
        let restore = plan_restore_safe_defaults(&rescued).unwrap();
        assert_eq!(restore, plan_restore(&original, &rescued).unwrap());
        apply_checking_every_step(&rescued, &restore);
        assert_eq!(safe_default_restore_thresholds_mv(), (2900, 46_400));
    }

    #[test]
    fn backup_round_trips_and_gates_the_restore() {
        let infos = fixture_infos();
        let plan = plan_rescue(2600, 41_600, &infos).unwrap();
        let backup = RescueBackup::new(&plan, &infos, "4060050264100191", "P16S100A-52488-1.70", "COM7", "2026-10-29 12:00:00").unwrap();
        let read_back = RescueBackup::from_json(&backup.to_json()).unwrap();
        assert_eq!(read_back, backup);
        assert_eq!(read_back.original_infos().unwrap(), rescue_infos(&infos).unwrap());
        assert_eq!(read_back.original_values["cell_under_voltage.protect"], 2.8);
        assert!(!read_back.is_restore_allowed(2900, 47_000));
        assert!(!read_back.is_restore_allowed(3000, 46_400));
        assert!(read_back.is_restore_allowed(2950, 47_200));
    }
}
