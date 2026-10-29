//! PBmsTools settings XML (`ExportConfigFile`): import values from it, export values into it.
//! No Tauri types here.
//!
//! Export never rebuilds the file. It takes a template (the file that was imported, or the built-in
//! example) and replaces only the text of values that changed, so everything else stays byte-for-byte
//! the same. A tiny tag scanner is enough for this flat, attribute-free format, so no XML crate is needed.

use std::collections::HashMap;
use std::ops::Range;

use serde::Serialize;

use crate::pace_settings::{self, FieldEncoding, SettingField, SettingValues, XmlLocation};

/// Our test pack's own export (PBmsTools, OT057). Used as the template when nothing was imported.
pub const EXAMPLE_TEMPLATE: &str = include_str!("../docs/reference/settings-export-example.xml");

const ROOT: &str = "ExportConfigFile[0]";

/// Path of a leaf element, every step with its index among same-named siblings:
/// `ExportConfigFile[0]/FormCfg1[0]/BMSFormConfig1[1]/ProtectValue[0]`.
fn element_paths(location: XmlLocation) -> (String, Option<String>) {
    match location {
        XmlLocation::Form { list, item, index, element } => (format!("{ROOT}/{list}[0]/{item}[{index}]/{element}[0]"), None),
        XmlLocation::PackConfig { pack, config } => {
            let config_path = format!("{ROOT}/BmsCfgs[0]/BMSSettingPack[{pack}]/Configs[0]/BMSConfig[{config}]");
            (format!("{config_path}/NewValue[0]"), Some(format!("{config_path}/DoubleValue[0]")))
        }
        XmlLocation::PackEnable { pack } => (format!("{ROOT}/BmsCfgs[0]/BMSSettingPack[{pack}]/IsEnable[0]"), None),
    }
}

struct OpenElement {
    name: String,
    path: String,
    text_start: usize,
    has_children: bool,
    child_counts: HashMap<String, usize>,
}

/// Every element without child elements: its path and the byte range of its text.
fn find_leaf_texts(document: &str) -> Result<HashMap<String, Range<usize>>, String> {
    let mut leaves = HashMap::new();
    let mut stack: Vec<OpenElement> = Vec::new();
    let mut root_counts: HashMap<String, usize> = HashMap::new();
    let mut position = 0;
    while let Some(offset) = document[position..].find('<') {
        let tag_start = position + offset;
        let rest = &document[tag_start..];
        let skip_to = |end_marker: &str| rest.find(end_marker).map(|end| tag_start + end + end_marker.len()).ok_or("the XML ends inside a tag");
        if rest.starts_with("<?") {
            position = skip_to("?>")?;
            continue;
        }
        if rest.starts_with("<!--") {
            position = skip_to("-->")?;
            continue;
        }
        if rest.starts_with("<!") {
            position = skip_to(">")?;
            continue;
        }
        let tag_end = skip_to(">")? - 1;
        let inner = &document[tag_start + 1..tag_end];
        if let Some(closing_name) = inner.strip_prefix('/') {
            let element = stack.pop().ok_or("closing tag without an opening tag")?;
            if element.name != closing_name.trim() {
                return Err(format!("<{}> closed by </{}>", element.name, closing_name.trim()));
            }
            if !element.has_children {
                leaves.insert(element.path, element.text_start..tag_start);
            }
        } else {
            let is_self_closing = inner.ends_with('/');
            let name = inner.trim_end_matches('/').split_whitespace().next().ok_or("empty tag")?.to_string();
            let parent_path = stack.last().map(|parent| parent.path.clone());
            let counts = match stack.last_mut() {
                Some(parent) => {
                    parent.has_children = true;
                    &mut parent.child_counts
                }
                None => &mut root_counts,
            };
            let count = counts.entry(name.clone()).or_insert(0);
            let index = *count;
            *count += 1;
            let path = match parent_path {
                Some(parent_path) => format!("{parent_path}/{name}[{index}]"),
                None => format!("{name}[{index}]"),
            };
            if !is_self_closing {
                stack.push(OpenElement { name, path, text_start: tag_end + 1, has_children: false, child_counts: HashMap::new() });
            }
        }
        position = tag_end + 1;
    }
    if let Some(element) = stack.last() {
        return Err(format!("<{}> is never closed", element.name));
    }
    Ok(leaves)
}

/// A number as PBmsTools wrote it: `3.550`, `-15.00`, or `3,550` on a comma-decimal Windows.
/// `None` for text like `----`.
fn parse_number(text: &str) -> Option<f64> {
    let text = text.trim();
    let text = if text.contains('.') { text.to_string() } else { text.replace(',', ".") };
    text.parse().ok()
}

fn parse_field_text(field: &SettingField, text: &str) -> Option<f64> {
    if field.encoding == FieldEncoding::EnableFlag {
        return match text.trim().to_lowercase().as_str() {
            "true" | "1" => Some(1.0),
            "false" | "0" => Some(0.0),
            _ => None,
        };
    }
    parse_number(text).map(|value| pace_settings::round_to_decimals(value, field.decimals))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportedSettings {
    pub values: SettingValues,
    /// Fields the file does not have (or has as text like `----`).
    pub missing_field_keys: Vec<String>,
}

/// Reads every value we know from a PBmsTools settings XML. Limits in the file are ignored.
pub fn import_values(document: &str) -> Result<ImportedSettings, String> {
    let leaves = find_leaf_texts(document)?;
    if !leaves.keys().any(|path| path.starts_with(ROOT)) {
        return Err("this is not a PBmsTools settings export (no <ExportConfigFile>)".into());
    }
    let mut imported = ImportedSettings { values: SettingValues::new(), missing_field_keys: Vec::new() };
    for (_, field, key) in pace_settings::all_fields() {
        let (path, _) = element_paths(field.xml);
        match leaves.get(&path).and_then(|range| parse_field_text(field, &document[range.clone()])) {
            Some(value) => {
                imported.values.insert(key, value);
            }
            None => imported.missing_field_keys.push(key),
        }
    }
    Ok(imported)
}

/// Digits after the decimal separator in `text`.
fn decimal_count(text: &str) -> usize {
    text.trim().split(['.', ',']).nth(1).map_or(0, str::len)
}

/// `value` with no more decimals than it needs (`3.4`, `56`), like a .NET double.
fn format_shortest(value: f64, decimals: u8) -> String {
    let text = format!("{value:.*}", decimals as usize);
    if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text }
}

/// New text for an element: kept as it is if it already holds `value`, otherwise written with
/// at least as many decimals and the same decimal separator as before.
fn format_like(old_text: &str, field: &SettingField, value: f64, is_shortest: bool) -> String {
    if field.encoding == FieldEncoding::EnableFlag {
        let text = if value != 0.0 { "true" } else { "false" };
        let is_same = parse_field_text(field, old_text) == Some(value);
        return if is_same { old_text.to_string() } else { text.to_string() };
    }
    if parse_field_text(field, old_text).is_some_and(|old_value| (old_value - value).abs() < 1e-9) {
        return old_text.to_string();
    }
    let shortest = format_shortest(value, field.decimals);
    let text = if is_shortest {
        shortest
    } else {
        let decimals = decimal_count(old_text).max(decimal_count(&shortest));
        format!("{value:.decimals$}")
    };
    if old_text.contains(',') && !old_text.contains('.') { text.replace('.', ",") } else { text }
}

/// Writes `values` into `template` (a PBmsTools settings XML). Every field must have a value.
pub fn export_values(template: &str, values: &SettingValues) -> Result<String, String> {
    let leaves = find_leaf_texts(template)?;
    let mut replacements: Vec<(Range<usize>, String)> = Vec::new();
    let mut missing = Vec::new();
    for (_, field, key) in pace_settings::all_fields() {
        let Some(&value) = values.get(&key) else {
            missing.push(key);
            continue;
        };
        let (path, shortest_path) = element_paths(field.xml);
        for (path, is_shortest) in [(Some(path), false), (shortest_path, true)] {
            let Some(range) = path.and_then(|path| leaves.get(&path).cloned()) else { continue };
            let old_text = &template[range.clone()];
            let new_text = format_like(old_text, field, value, is_shortest);
            if new_text != old_text {
                replacements.push((range, new_text));
            }
        }
    }
    if !missing.is_empty() {
        return Err(format!("no value for {} field(s), e.g. {}; read all settings first", missing.len(), missing[0]));
    }
    replacements.sort_by_key(|(range, _)| range.start);
    let mut document = String::with_capacity(template.len());
    let mut position = 0;
    for (range, text) in replacements {
        document.push_str(&template[position..range.start]);
        document.push_str(&text);
        position = range.end;
    }
    document.push_str(&template[position..]);
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pace_settings::decode_all;
    use crate::pace_settings::tests::fixture_infos;

    #[test]
    fn imports_every_value_of_the_example() {
        let imported = import_values(EXAMPLE_TEMPLATE).unwrap();
        assert_eq!(imported.missing_field_keys, Vec::<String>::new());
        assert_eq!(imported.values.get("cell_over_voltage.alarm_recover"), Some(&3.45));
        assert_eq!(imported.values.get("cell_high_temperature.charge_protect_recover_delay"), Some(&5.0));
        assert_eq!(imported.values.get("discharge_over_current.enable"), Some(&1.0));
    }

    #[test]
    fn the_example_file_matches_the_pack_it_came_from() {
        assert_eq!(import_values(EXAMPLE_TEMPLATE).unwrap().values, decode_all(&fixture_infos()));
    }

    #[test]
    fn the_example_round_trips_byte_for_byte() {
        let values = import_values(EXAMPLE_TEMPLATE).unwrap().values;
        assert_eq!(export_values(EXAMPLE_TEMPLATE, &values).unwrap(), EXAMPLE_TEMPLATE);
        // The values read from the pack give the same file too.
        assert_eq!(export_values(EXAMPLE_TEMPLATE, &decode_all(&fixture_infos())).unwrap(), EXAMPLE_TEMPLATE);
    }

    #[test]
    fn a_changed_value_changes_only_its_elements() {
        let mut values = import_values(EXAMPLE_TEMPLATE).unwrap().values;
        values.insert("cell_under_voltage.protect".into(), 2.75);
        values.insert("balancing.start_voltage".into(), 3.45);
        values.insert("pack_over_voltage.enable".into(), 0.0);
        let exported = export_values(EXAMPLE_TEMPLATE, &values).unwrap();
        let changed: Vec<(&str, &str)> =
            EXAMPLE_TEMPLATE.lines().zip(exported.lines()).filter(|(old, new)| old != new).collect();
        assert_eq!(
            changed,
            vec![
                ("      <ProtectValue>2.800</ProtectValue>", "      <ProtectValue>2.750</ProtectValue>"),
                ("      <IsEnable>true</IsEnable>", "      <IsEnable>false</IsEnable>"),
                ("          <NewValue>3.400</NewValue>", "          <NewValue>3.450</NewValue>"),
                ("          <DoubleValue>3.4</DoubleValue>", "          <DoubleValue>3.45</DoubleValue>"),
            ]
        );
        assert_eq!(import_values(&exported).unwrap().values, values);
    }

    #[test]
    fn reads_comma_decimals() {
        let document = EXAMPLE_TEMPLATE.replace("<ProtectValue>2.800</ProtectValue>", "<ProtectValue>2,750</ProtectValue>");
        assert_eq!(import_values(&document).unwrap().values.get("cell_under_voltage.protect"), Some(&2.75));
    }

    #[test]
    fn export_needs_every_value() {
        let mut values = import_values(EXAMPLE_TEMPLATE).unwrap().values;
        values.remove("sleep.delay");
        assert!(export_values(EXAMPLE_TEMPLATE, &values).is_err());
    }

    #[test]
    fn rejects_other_files() {
        assert!(import_values("<html><body>hi</body></html>").is_err());
        assert!(import_values("<ExportConfigFile><FormCfg1>").is_err());
    }
}
