//! Settings groups for the OT057 class (this pack): where each value sits in the INFO bytes,
//! its scaling, our own limits and ordering rules, and reading/writing groups. No Tauri types here.
//!
//! Layouts are from `OT057_HL_UART_HS001_V17.cs` (PBmsLVTools) and checked against the COM7 fixtures.
//! The write INFO has the same layout as the read reply, so a write is "the read INFO with values patched".

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Serialize;

use crate::pace_frame;
use crate::serial_link::SerialLink;

const WRITE_REPLY_TIMEOUT: Duration = Duration::from_millis(1500);
const READ_REPLY_TIMEOUT: Duration = Duration::from_millis(800);
const READ_ATTEMPTS: usize = 2;
/// A4 restores the factory settings (Admin only).
pub const CID2_RESTORE_DEFAULTS: u8 = 0xA4;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub enum FieldEncoding {
    /// One byte, 0 = off.
    EnableFlag,
    /// u16 big-endian; value = raw × `scale`.
    Unsigned16 { scale: f64 },
    /// i16 shown as its size. This pack reports discharge currents negative (DB); like PBmsTools,
    /// we read them with `Math.Abs` and write them positive.
    SignedMagnitude16 { scale: f64 },
    /// u16 (°C + 273) × 10.
    Temperature16,
    /// One byte; value = raw × `scale` (delays in 100 ms or 0.5 s steps, 25 µs, 0.1 °C).
    Unsigned8 { scale: f64 },
}

impl FieldEncoding {
    fn byte_count(self) -> usize {
        match self {
            Self::EnableFlag | Self::Unsigned8 { .. } => 1,
            _ => 2,
        }
    }
}

/// Where a value sits in the PBmsTools XML export (`ExportConfigFile`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum XmlLocation {
    /// `<list><item>[index]<element>`, e.g. `FormCfg1/BMSFormConfig1[1]/ProtectValue`.
    Form { list: &'static str, item: &'static str, index: usize, element: &'static str },
    /// `BmsCfgs/BMSSettingPack[pack]/Configs/BMSConfig[config]/NewValue` (and `DoubleValue`).
    PackConfig { pack: usize, config: usize },
    /// `BmsCfgs/BMSSettingPack[pack]/IsEnable`.
    PackEnable { pack: usize },
}

#[derive(Debug, Clone, Copy)]
pub struct SettingField {
    pub key: &'static str,
    pub label: &'static str,
    pub unit: &'static str,
    pub offset: usize,
    pub encoding: FieldEncoding,
    pub decimals: u8,
    /// Our own limits (never the ones in an imported file).
    pub minimum: f64,
    pub maximum: f64,
    pub xml: XmlLocation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SettingSection {
    Voltage,
    Current,
    Temperature,
    BalancingSleep,
    SecondLevel,
    Other,
}

#[derive(Debug)]
pub struct SettingGroup {
    pub key: &'static str,
    pub title: &'static str,
    pub section: SettingSection,
    pub read_cid2: u8,
    /// `None`: PBmsTools has no set command for it (read-only).
    pub write_cid2: Option<u8>,
    pub info_length: usize,
    pub fields: &'static [SettingField],
}

const MILLIVOLT: f64 = 0.001;
const STEP_100_MS: f64 = 100.0;
const STEP_HALF_SECOND: f64 = 0.5;

const fn form1(index: usize, element: &'static str) -> XmlLocation {
    XmlLocation::Form { list: "FormCfg1", item: "BMSFormConfig1", index, element }
}

const fn form2(index: usize, element: &'static str) -> XmlLocation {
    XmlLocation::Form { list: "FormCfg2", item: "BMSFormConfig2", index, element }
}

const fn form3(index: usize, element: &'static str) -> XmlLocation {
    XmlLocation::Form { list: "FormCfg3", item: "BMSFormConfig1", index, element }
}

const fn pack_config(pack: usize, config: usize) -> XmlLocation {
    XmlLocation::PackConfig { pack, config }
}

const fn enable(offset: usize, xml: XmlLocation) -> SettingField {
    SettingField { key: "enable", label: "Enabled", unit: "", offset, encoding: FieldEncoding::EnableFlag, decimals: 0, minimum: 0.0, maximum: 1.0, xml }
}

const fn volts(key: &'static str, label: &'static str, offset: usize, minimum: f64, maximum: f64, xml: XmlLocation) -> SettingField {
    SettingField { key, label, unit: "V", offset, encoding: FieldEncoding::Unsigned16 { scale: MILLIVOLT }, decimals: 3, minimum, maximum, xml }
}

const fn delay_ms(key: &'static str, label: &'static str, offset: usize, minimum: f64, xml: XmlLocation) -> SettingField {
    SettingField {
        key,
        label,
        unit: "ms",
        offset,
        encoding: FieldEncoding::Unsigned8 { scale: STEP_100_MS },
        decimals: 0,
        minimum,
        maximum: 25_500.0,
        xml,
    }
}

const fn recover_delay_s(key: &'static str, label: &'static str, offset: usize, xml: XmlLocation) -> SettingField {
    SettingField {
        key,
        label,
        unit: "s",
        offset,
        encoding: FieldEncoding::Unsigned8 { scale: STEP_HALF_SECOND },
        decimals: 1,
        minimum: 0.5,
        maximum: 127.5,
        xml,
    }
}

const fn celsius(key: &'static str, label: &'static str, offset: usize, minimum: f64, maximum: f64, xml: XmlLocation) -> SettingField {
    SettingField { key, label, unit: "°C", offset, encoding: FieldEncoding::Temperature16, decimals: 1, minimum, maximum, xml }
}

const fn amperes(key: &'static str, label: &'static str, offset: usize, encoding: FieldEncoding, xml: XmlLocation) -> SettingField {
    SettingField { key, label, unit: "A", offset, encoding, decimals: 0, minimum: 1.0, maximum: 300.0, xml }
}

const fn whole_number(
    key: &'static str,
    label: &'static str,
    unit: &'static str,
    offset: usize,
    encoding: FieldEncoding,
    minimum: f64,
    maximum: f64,
    xml: XmlLocation,
) -> SettingField {
    SettingField { key, label, unit, offset, encoding, decimals: 0, minimum, maximum, xml }
}

/// D1/D3/D5/D7, 13 bytes: `[enable][alarm][protect][recover][protect delay][alarm-recover]
/// [alarm delay][alarm-recover delay][protect-recover delay]`.
const fn voltage_threshold_fields(minimum: f64, maximum: f64, xml_index: usize) -> [SettingField; 9] {
    [
        enable(0, form1(xml_index, "IsEnable")),
        volts("alarm", "Alarm", 1, minimum, maximum, form1(xml_index, "WarnningValue")),
        volts("protect", "Protect", 3, minimum, maximum, form1(xml_index, "ProtectValue")),
        volts("recover", "Protect recover", 5, minimum, maximum, form1(xml_index, "ProtectionRecoveryValue")),
        delay_ms("protect_delay", "Protect delay", 7, 1000.0, form1(xml_index, "ProtectionDelayValue")),
        volts("alarm_recover", "Alarm recover", 8, minimum, maximum, form1(xml_index, "WarnningRecoveryValue")),
        delay_ms("alarm_delay", "Alarm delay", 10, 100.0, form1(xml_index, "WarnningDelayValue")),
        delay_ms("alarm_recover_delay", "Alarm recover delay", 11, 100.0, form1(xml_index, "WarnningRecoveryDelayValue")),
        recover_delay_s("protect_recover_delay", "Protect recover delay", 12, form1(xml_index, "ProtectionRecoveryDelayValue")),
    ]
}

/// 0x31/0x33, 9 bytes: `[enable][alarm][protect][recover][alarm-recover]`, no delays.
const fn second_level_fields(minimum: f64, maximum: f64, xml_index: usize) -> [SettingField; 5] {
    [
        enable(0, form3(xml_index, "IsEnable")),
        volts("alarm", "Alarm", 1, minimum, maximum, form3(xml_index, "WarnningValue")),
        volts("protect", "Protect", 3, minimum, maximum, form3(xml_index, "ProtectValue")),
        volts("recover", "Protect recover", 5, minimum, maximum, form3(xml_index, "ProtectionRecoveryValue")),
        volts("alarm_recover", "Alarm recover", 7, minimum, maximum, form3(xml_index, "WarnningRecoveryValue")),
    ]
}

/// Our limits for a 16S LFP pack.
const CELL_OVER_VOLTAGE_RANGE: (f64, f64) = (3.20, 3.75);
const CELL_UNDER_VOLTAGE_RANGE: (f64, f64) = (2.00, 3.30);
const PACK_OVER_VOLTAGE_RANGE: (f64, f64) = (51.2, 60.0);
const PACK_UNDER_VOLTAGE_RANGE: (f64, f64) = (32.0, 52.8);
const HIGH_TEMPERATURE_RANGE: (f64, f64) = (30.0, 75.0);
const MOSFET_TEMPERATURE_RANGE: (f64, f64) = (50.0, 120.0);
const LOW_TEMPERATURE_RANGE: (f64, f64) = (-35.0, 20.0);

const CELL_OVER_VOLTAGE_FIELDS: [SettingField; 9] = voltage_threshold_fields(CELL_OVER_VOLTAGE_RANGE.0, CELL_OVER_VOLTAGE_RANGE.1, 0);
const CELL_UNDER_VOLTAGE_FIELDS: [SettingField; 9] = voltage_threshold_fields(CELL_UNDER_VOLTAGE_RANGE.0, CELL_UNDER_VOLTAGE_RANGE.1, 1);
const PACK_OVER_VOLTAGE_FIELDS: [SettingField; 9] = voltage_threshold_fields(PACK_OVER_VOLTAGE_RANGE.0, PACK_OVER_VOLTAGE_RANGE.1, 2);
const PACK_UNDER_VOLTAGE_FIELDS: [SettingField; 9] = voltage_threshold_fields(PACK_UNDER_VOLTAGE_RANGE.0, PACK_UNDER_VOLTAGE_RANGE.1, 3);
const SECOND_CELL_UNDER_VOLTAGE_FIELDS: [SettingField; 5] = second_level_fields(CELL_UNDER_VOLTAGE_RANGE.0, CELL_UNDER_VOLTAGE_RANGE.1, 0);
const SECOND_PACK_UNDER_VOLTAGE_FIELDS: [SettingField; 5] = second_level_fields(PACK_UNDER_VOLTAGE_RANGE.0, PACK_UNDER_VOLTAGE_RANGE.1, 1);

const UNSIGNED_16: FieldEncoding = FieldEncoding::Unsigned16 { scale: 1.0 };
const DISCHARGE_AMPERE: FieldEncoding = FieldEncoding::SignedMagnitude16 { scale: 1.0 };
const WHOLE_SECONDS: FieldEncoding = FieldEncoding::Unsigned8 { scale: 1.0 };

/// D9, 10 bytes: `[enable][alarm A][protect A][protect delay s][alarm delay][alarm-recover A][alarm-recover delay]`.
const CHARGE_OVER_CURRENT_FIELDS: [SettingField; 7] = [
    enable(0, XmlLocation::PackEnable { pack: 0 }),
    amperes("alarm", "Alarm", 1, UNSIGNED_16, pack_config(0, 0)),
    amperes("protect", "Protect", 3, UNSIGNED_16, pack_config(0, 1)),
    whole_number("protect_delay", "Protect delay", "s", 5, WHOLE_SECONDS, 1.0, 255.0, pack_config(0, 2)),
    delay_ms("alarm_delay", "Alarm delay", 6, 100.0, pack_config(0, 3)),
    amperes("alarm_recover", "Alarm recover", 7, UNSIGNED_16, pack_config(0, 4)),
    delay_ms("alarm_recover_delay", "Alarm recover delay", 9, 100.0, pack_config(0, 5)),
];

/// DB, same layout as D9; the pack stores the currents negative.
const DISCHARGE_OVER_CURRENT_FIELDS: [SettingField; 7] = [
    enable(0, XmlLocation::PackEnable { pack: 2 }),
    amperes("alarm", "Alarm", 1, DISCHARGE_AMPERE, pack_config(2, 0)),
    amperes("protect", "Protect", 3, DISCHARGE_AMPERE, pack_config(2, 1)),
    whole_number("protect_delay", "Protect delay", "s", 5, WHOLE_SECONDS, 1.0, 255.0, pack_config(2, 2)),
    delay_ms("alarm_delay", "Alarm delay", 6, 100.0, pack_config(2, 6)),
    amperes("alarm_recover", "Alarm recover", 7, DISCHARGE_AMPERE, pack_config(2, 7)),
    delay_ms("alarm_recover_delay", "Alarm recover delay", 9, 100.0, pack_config(2, 8)),
];

/// E3, 6 bytes: `[discharge protect 2 A][delay s][charge protect 2 A][delay s]`.
const OVER_CURRENT_2_FIELDS: [SettingField; 4] = [
    amperes("discharge_protect", "Discharge protect 2", 0, DISCHARGE_AMPERE, pack_config(2, 3)),
    whole_number("discharge_protect_delay", "Discharge protect 2 delay", "s", 2, WHOLE_SECONDS, 1.0, 255.0, pack_config(2, 4)),
    amperes("charge_protect", "Charge protect 2", 3, UNSIGNED_16, pack_config(0, 6)),
    whole_number("charge_protect_delay", "Charge protect 2 delay", "s", 5, WHOLE_SECONDS, 1.0, 255.0, pack_config(0, 7)),
];

/// E5, 1 byte in 25 µs steps.
const SHORT_CIRCUIT_FIELDS: [SettingField; 1] = [whole_number(
    "delay",
    "Short-circuit delay",
    "µs",
    0,
    FieldEncoding::Unsigned8 { scale: 25.0 },
    50.0,
    1000.0,
    pack_config(2, 5),
)];

/// DD (cells high), DF (cells low), E7 (ambient), 25 bytes: `[enable]`, then alarm/protect/recover of
/// side A, the same of side B, then delays and alarm-recover of side A, then of side B.
const fn temperature_pair_fields(
    keys: [&'static str; 16],
    labels: [&'static str; 16],
    side_a: ((f64, f64), usize),
    side_b: ((f64, f64), usize),
) -> [SettingField; 17] {
    let ((a_minimum, a_maximum), a) = side_a;
    let ((b_minimum, b_maximum), b) = side_b;
    [
        enable(0, form2(a, "IsEnable")),
        celsius(keys[0], labels[0], 1, a_minimum, a_maximum, form2(a, "WarnningValue")),
        celsius(keys[1], labels[1], 3, a_minimum, a_maximum, form2(a, "ProtectValue")),
        celsius(keys[2], labels[2], 5, a_minimum, a_maximum, form2(a, "ProtectionRecoveryValue")),
        celsius(keys[8], labels[8], 7, b_minimum, b_maximum, form2(b, "WarnningValue")),
        celsius(keys[9], labels[9], 9, b_minimum, b_maximum, form2(b, "ProtectValue")),
        celsius(keys[10], labels[10], 11, b_minimum, b_maximum, form2(b, "ProtectionRecoveryValue")),
        delay_ms(keys[3], labels[3], 13, 100.0, form2(a, "WarnningDelayValue")),
        delay_ms(keys[4], labels[4], 14, 100.0, form2(a, "ProtectionDelayValue")),
        celsius(keys[5], labels[5], 15, a_minimum, a_maximum, form2(a, "WarnningRecoveryTemperature")),
        delay_ms(keys[6], labels[6], 17, 100.0, form2(a, "WarnningRecoveryDelayValue")),
        recover_delay_s(keys[7], labels[7], 18, form2(a, "ProtectionRecoveryDelayValue")),
        delay_ms(keys[11], labels[11], 19, 100.0, form2(b, "WarnningDelayValue")),
        delay_ms(keys[12], labels[12], 20, 100.0, form2(b, "ProtectionDelayValue")),
        celsius(keys[13], labels[13], 21, b_minimum, b_maximum, form2(b, "WarnningRecoveryTemperature")),
        delay_ms(keys[14], labels[14], 23, 100.0, form2(b, "WarnningRecoveryDelayValue")),
        recover_delay_s(keys[15], labels[15], 24, form2(b, "ProtectionRecoveryDelayValue")),
    ]
}

const CELL_HIGH_TEMPERATURE_FIELDS: [SettingField; 17] = temperature_pair_fields(
    CELL_TEMPERATURE_KEYS,
    CELL_TEMPERATURE_LABELS,
    (HIGH_TEMPERATURE_RANGE, 0),
    (HIGH_TEMPERATURE_RANGE, 2),
);

const CELL_LOW_TEMPERATURE_FIELDS: [SettingField; 17] = temperature_pair_fields(
    CELL_TEMPERATURE_KEYS,
    CELL_TEMPERATURE_LABELS,
    (LOW_TEMPERATURE_RANGE, 1),
    (LOW_TEMPERATURE_RANGE, 3),
);

const CELL_TEMPERATURE_KEYS: [&str; 16] = [
    "charge_alarm", "charge_protect", "charge_recover", "charge_alarm_delay", "charge_protect_delay", "charge_alarm_recover",
    "charge_alarm_recover_delay", "charge_protect_recover_delay", "discharge_alarm", "discharge_protect", "discharge_recover",
    "discharge_alarm_delay", "discharge_protect_delay", "discharge_alarm_recover", "discharge_alarm_recover_delay",
    "discharge_protect_recover_delay",
];

const CELL_TEMPERATURE_LABELS: [&str; 16] = [
    "Charge: alarm", "Charge: protect", "Charge: protect recover", "Charge: alarm delay", "Charge: protect delay",
    "Charge: alarm recover", "Charge: alarm recover delay", "Charge: protect recover delay", "Discharge: alarm",
    "Discharge: protect", "Discharge: protect recover", "Discharge: alarm delay", "Discharge: protect delay",
    "Discharge: alarm recover", "Discharge: alarm recover delay", "Discharge: protect recover delay",
];

/// E7: side A is ambient low (XML item 6), side B ambient high (item 5).
const AMBIENT_TEMPERATURE_FIELDS: [SettingField; 17] = temperature_pair_fields(
    [
        "low_alarm", "low_protect", "low_recover", "low_alarm_delay", "low_protect_delay", "low_alarm_recover",
        "low_alarm_recover_delay", "low_protect_recover_delay", "high_alarm", "high_protect", "high_recover", "high_alarm_delay",
        "high_protect_delay", "high_alarm_recover", "high_alarm_recover_delay", "high_protect_recover_delay",
    ],
    [
        "Low: alarm", "Low: protect", "Low: protect recover", "Low: alarm delay", "Low: protect delay", "Low: alarm recover",
        "Low: alarm recover delay", "Low: protect recover delay", "High: alarm", "High: protect", "High: protect recover",
        "High: alarm delay", "High: protect delay", "High: alarm recover", "High: alarm recover delay",
        "High: protect recover delay",
    ],
    (LOW_TEMPERATURE_RANGE, 6),
    (HIGH_TEMPERATURE_RANGE, 5),
);

/// E1, 13 bytes: `[enable][alarm][protect][recover][alarm delay][alarm-recover][alarm-recover delay]
/// [protect delay][protect-recover delay]`.
const MOSFET_TEMPERATURE_FIELDS: [SettingField; 9] = [
    enable(0, form2(4, "IsEnable")),
    celsius("alarm", "Alarm", 1, MOSFET_TEMPERATURE_RANGE.0, MOSFET_TEMPERATURE_RANGE.1, form2(4, "WarnningValue")),
    celsius("protect", "Protect", 3, MOSFET_TEMPERATURE_RANGE.0, MOSFET_TEMPERATURE_RANGE.1, form2(4, "ProtectValue")),
    celsius("recover", "Protect recover", 5, MOSFET_TEMPERATURE_RANGE.0, MOSFET_TEMPERATURE_RANGE.1, form2(4, "ProtectionRecoveryValue")),
    delay_ms("alarm_delay", "Alarm delay", 7, 100.0, form2(4, "WarnningDelayValue")),
    celsius("alarm_recover", "Alarm recover", 8, MOSFET_TEMPERATURE_RANGE.0, MOSFET_TEMPERATURE_RANGE.1, form2(4, "WarnningRecoveryTemperature")),
    delay_ms("alarm_recover_delay", "Alarm recover delay", 10, 100.0, form2(4, "WarnningRecoveryDelayValue")),
    delay_ms("protect_delay", "Protect delay", 11, 100.0, form2(4, "ProtectionDelayValue")),
    recover_delay_s("protect_recover_delay", "Protect recover delay", 12, form2(4, "ProtectionRecoveryDelayValue")),
];

/// AF, 5 bytes: `[cut-off mV][cut-off current mA][low SOC alarm %]`.
const FULL_CHARGE_FIELDS: [SettingField; 3] = [
    volts("cut_off_voltage", "Full-charge cut-off voltage", 0, 48.0, 58.4, pack_config(1, 0)),
    whole_number("cut_off_current", "Full-charge cut-off current", "mA", 2, UNSIGNED_16, 500.0, 5000.0, pack_config(1, 1)),
    whole_number("low_soc_alarm", "Low SOC alarm", "%", 4, FieldEncoding::Unsigned8 { scale: 1.0 }, 0.0, 100.0, pack_config(1, 2)),
];

/// B6, 4 bytes: `[start mV][start difference mV]`.
const BALANCING_FIELDS: [SettingField; 2] = [
    volts("start_voltage", "Balancing start voltage", 0, 3.30, 3.60, pack_config(3, 0)),
    whole_number("start_difference", "Balancing start difference", "mV", 2, UNSIGNED_16, 20.0, 500.0, pack_config(3, 1)),
];

/// A0, 4 bytes: `[cell sleep mV][sleep delay min]`.
const SLEEP_FIELDS: [SettingField; 2] = [
    volts("cell_voltage", "Cell sleep voltage", 0, 2.00, 3.40, pack_config(3, 2)),
    whole_number("delay", "Sleep delay", "min", 2, UNSIGNED_16, 1.0, 120.0, pack_config(3, 3)),
];

/// 0x34 (read-only), 12 bytes: alarm / fault cell-difference thresholds and delays.
const CELL_FAILURE_FIELDS: [SettingField; 8] = [
    whole_number("alarm_difference", "Alarm cell difference", "mV", 0, UNSIGNED_16, 0.0, 65_535.0, pack_config(4, 0)),
    delay_ms("alarm_delay", "Alarm delay", 2, 0.0, pack_config(4, 1)),
    whole_number("alarm_recover_difference", "Alarm recover difference", "mV", 3, UNSIGNED_16, 0.0, 65_535.0, pack_config(4, 2)),
    delay_ms("alarm_recover_delay", "Alarm recover delay", 5, 0.0, pack_config(4, 3)),
    whole_number("fault_difference", "Fault cell difference", "mV", 6, UNSIGNED_16, 0.0, 65_535.0, pack_config(4, 4)),
    delay_ms("fault_delay", "Fault delay", 8, 0.0, pack_config(4, 5)),
    whole_number("fault_recover_difference", "Fault recover difference", "mV", 9, UNSIGNED_16, 0.0, 65_535.0, pack_config(4, 6)),
    recover_delay_s("fault_recover_delay", "Fault recover delay", 11, pack_config(4, 7)),
];

const TENTH_DEGREE: FieldEncoding = FieldEncoding::Unsigned8 { scale: 0.1 };

/// 0x35 (read-only), 4 bytes: `[fault 0.1 °C][delay][recover 0.1 °C][recover delay]`.
const TEMPERATURE_DIFFERENCE_FIELDS: [SettingField; 4] = [
    SettingField { key: "fault", label: "Fault difference", unit: "°C", offset: 0, encoding: TENTH_DEGREE, decimals: 1, minimum: 0.0, maximum: 25.5, xml: pack_config(5, 0) },
    delay_ms("fault_delay", "Fault delay", 1, 0.0, pack_config(5, 1)),
    SettingField { key: "recover", label: "Recover difference", unit: "°C", offset: 2, encoding: TENTH_DEGREE, decimals: 1, minimum: 0.0, maximum: 25.5, xml: pack_config(5, 2) },
    delay_ms("recover_delay", "Recover delay", 3, 0.0, pack_config(5, 3)),
];

/// Every group, in the PBmsTools write order (`SetParamSetting`); the read-only ones last.
pub const SETTING_GROUPS: [SettingGroup; 19] = [
    SettingGroup { key: "cell_over_voltage", title: "Cell over-voltage", section: SettingSection::Voltage, read_cid2: 0xD1, write_cid2: Some(0xD0), info_length: 13, fields: &CELL_OVER_VOLTAGE_FIELDS },
    SettingGroup { key: "cell_under_voltage", title: "Cell under-voltage", section: SettingSection::Voltage, read_cid2: 0xD3, write_cid2: Some(0xD2), info_length: 13, fields: &CELL_UNDER_VOLTAGE_FIELDS },
    SettingGroup { key: "pack_over_voltage", title: "Pack over-voltage", section: SettingSection::Voltage, read_cid2: 0xD5, write_cid2: Some(0xD4), info_length: 13, fields: &PACK_OVER_VOLTAGE_FIELDS },
    SettingGroup { key: "pack_under_voltage", title: "Pack under-voltage", section: SettingSection::Voltage, read_cid2: 0xD7, write_cid2: Some(0xD6), info_length: 13, fields: &PACK_UNDER_VOLTAGE_FIELDS },
    SettingGroup { key: "charge_over_current", title: "Charge over-current", section: SettingSection::Current, read_cid2: 0xD9, write_cid2: Some(0xD8), info_length: 10, fields: &CHARGE_OVER_CURRENT_FIELDS },
    SettingGroup { key: "discharge_over_current", title: "Discharge over-current", section: SettingSection::Current, read_cid2: 0xDB, write_cid2: Some(0xDA), info_length: 10, fields: &DISCHARGE_OVER_CURRENT_FIELDS },
    SettingGroup { key: "over_current_2", title: "Over-current, 2nd level", section: SettingSection::Current, read_cid2: 0xE3, write_cid2: Some(0xE2), info_length: 6, fields: &OVER_CURRENT_2_FIELDS },
    SettingGroup { key: "full_charge", title: "Full charge and low SOC", section: SettingSection::Other, read_cid2: 0xAF, write_cid2: Some(0xAE), info_length: 5, fields: &FULL_CHARGE_FIELDS },
    SettingGroup { key: "cell_high_temperature", title: "Cell high temperature", section: SettingSection::Temperature, read_cid2: 0xDD, write_cid2: Some(0xDC), info_length: 25, fields: &CELL_HIGH_TEMPERATURE_FIELDS },
    SettingGroup { key: "cell_low_temperature", title: "Cell low temperature", section: SettingSection::Temperature, read_cid2: 0xDF, write_cid2: Some(0xDE), info_length: 25, fields: &CELL_LOW_TEMPERATURE_FIELDS },
    SettingGroup { key: "short_circuit", title: "Short circuit", section: SettingSection::Current, read_cid2: 0xE5, write_cid2: Some(0xE4), info_length: 1, fields: &SHORT_CIRCUIT_FIELDS },
    SettingGroup { key: "balancing", title: "Balancing", section: SettingSection::BalancingSleep, read_cid2: 0xB6, write_cid2: Some(0xB5), info_length: 4, fields: &BALANCING_FIELDS },
    SettingGroup { key: "sleep", title: "Sleep", section: SettingSection::BalancingSleep, read_cid2: 0xA0, write_cid2: Some(0xA8), info_length: 4, fields: &SLEEP_FIELDS },
    SettingGroup { key: "mosfet_temperature", title: "MOSFET high temperature", section: SettingSection::Temperature, read_cid2: 0xE1, write_cid2: Some(0xE0), info_length: 13, fields: &MOSFET_TEMPERATURE_FIELDS },
    SettingGroup { key: "ambient_temperature", title: "Ambient temperature", section: SettingSection::Temperature, read_cid2: 0xE7, write_cid2: Some(0xE6), info_length: 25, fields: &AMBIENT_TEMPERATURE_FIELDS },
    SettingGroup { key: "second_cell_under_voltage", title: "Cell under-voltage, 2nd level", section: SettingSection::SecondLevel, read_cid2: 0x31, write_cid2: Some(0x30), info_length: 9, fields: &SECOND_CELL_UNDER_VOLTAGE_FIELDS },
    SettingGroup { key: "second_pack_under_voltage", title: "Pack under-voltage, 2nd level", section: SettingSection::SecondLevel, read_cid2: 0x33, write_cid2: Some(0x32), info_length: 9, fields: &SECOND_PACK_UNDER_VOLTAGE_FIELDS },
    SettingGroup { key: "cell_failure", title: "Cell failure (read-only)", section: SettingSection::Other, read_cid2: 0x34, write_cid2: None, info_length: 12, fields: &CELL_FAILURE_FIELDS },
    SettingGroup { key: "temperature_difference", title: "Temperature difference (read-only)", section: SettingSection::Other, read_cid2: 0x35, write_cid2: None, info_length: 4, fields: &TEMPERATURE_DIFFERENCE_FIELDS },
];

/// `group.field`, the key used everywhere outside this table.
pub fn field_key(group: &SettingGroup, field: &SettingField) -> String {
    format!("{}.{}", group.key, field.key)
}

pub fn find_group(group_key: &str) -> Option<&'static SettingGroup> {
    SETTING_GROUPS.iter().find(|group| group.key == group_key)
}

/// Every field with its full key.
pub fn all_fields() -> impl Iterator<Item = (&'static SettingGroup, &'static SettingField, String)> {
    SETTING_GROUPS.iter().flat_map(|group| group.fields.iter().map(move |field| (group, field, field_key(group, field))))
}

/// Field key → value, in display units (V, A, °C, ms …; flags are 0/1).
pub type SettingValues = BTreeMap<String, f64>;

fn read_raw(info: &[u8], field: &SettingField) -> u16 {
    match field.encoding.byte_count() {
        1 => info[field.offset] as u16,
        _ => u16::from_be_bytes([info[field.offset], info[field.offset + 1]]),
    }
}

fn decode_field(info: &[u8], field: &SettingField) -> f64 {
    let raw = read_raw(info, field);
    let value = match field.encoding {
        FieldEncoding::EnableFlag => f64::from(u8::from(raw != 0)),
        FieldEncoding::Unsigned16 { scale } | FieldEncoding::Unsigned8 { scale } => raw as f64 * scale,
        FieldEncoding::SignedMagnitude16 { scale } => (raw as i16).unsigned_abs() as f64 * scale,
        FieldEncoding::Temperature16 => raw as f64 / 10.0 - 273.0,
    };
    round_to_decimals(value, field.decimals)
}

pub fn round_to_decimals(value: f64, decimals: u8) -> f64 {
    let factor = 10f64.powi(decimals as i32);
    (value * factor).round() / factor
}

/// The raw number for `value`, or why it does not fit the field.
fn encode_raw(field: &SettingField, value: f64) -> Result<u16, String> {
    let (raw, maximum_raw): (f64, f64) = match field.encoding {
        FieldEncoding::EnableFlag => (if value != 0.0 { 1.0 } else { 0.0 }, 1.0),
        FieldEncoding::Unsigned16 { scale } => ((value / scale).round(), 65_535.0),
        FieldEncoding::Unsigned8 { scale } => ((value / scale).round(), 255.0),
        FieldEncoding::Temperature16 => (((value + 273.0) * 10.0).round(), 65_535.0),
        FieldEncoding::SignedMagnitude16 { scale } => ((value.abs() / scale).round(), i16::MAX as f64),
    };
    if !(0.0..=maximum_raw).contains(&raw) {
        return Err(format!("{} {value} does not fit the protocol field", field.label));
    }
    Ok(raw as u16)
}

/// Reads every field of `group` from a read reply's INFO.
pub fn decode_group(group: &SettingGroup, info: &[u8]) -> Result<Vec<(String, f64)>, String> {
    if info.len() < group.info_length {
        return Err(format!("{}: {} INFO bytes, expected {}", group.title, info.len(), group.info_length));
    }
    Ok(group.fields.iter().map(|field| (field_key(group, field), decode_field(info, field))).collect())
}

/// The write INFO: `old_info` (the last read) with every field that has a value in `values` patched in.
pub fn encode_group(group: &SettingGroup, old_info: &[u8], values: &SettingValues) -> Result<Vec<u8>, String> {
    if old_info.len() < group.info_length {
        return Err(format!("{}: read it first", group.title));
    }
    let mut info = old_info[..group.info_length].to_vec();
    for field in group.fields {
        let Some(&value) = values.get(&field_key(group, field)) else { continue };
        let raw = encode_raw(field, value)?;
        match field.encoding.byte_count() {
            1 => info[field.offset] = raw as u8,
            _ => info[field.offset..field.offset + 2].copy_from_slice(&raw.to_be_bytes()),
        }
    }
    Ok(info)
}

/// Every value from a set of read replies (group key → INFO).
pub fn decode_all(infos: &BTreeMap<String, Vec<u8>>) -> SettingValues {
    SETTING_GROUPS
        .iter()
        .filter_map(|group| infos.get(group.key).and_then(|info| decode_group(group, info).ok()))
        .flatten()
        .collect()
}

// --- Checks: our own limits and ordering rules ---

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SettingProblem {
    /// The fields the problem is about (all of them are shown red).
    pub field_keys: Vec<String>,
    pub message: String,
}

/// Alarm / protect / recover values that must stay in order. "Rising" = an upper limit (over-voltage,
/// high temperature, over-current); the falling ones are the mirror image.
struct ThresholdSet {
    is_rising: bool,
    alarm: &'static str,
    protect: &'static str,
    recover: Option<&'static str>,
    alarm_recover: Option<&'static str>,
}

const fn rising(alarm: &'static str, protect: &'static str, recover: Option<&'static str>, alarm_recover: Option<&'static str>) -> ThresholdSet {
    ThresholdSet { is_rising: true, alarm, protect, recover, alarm_recover }
}

const fn falling(alarm: &'static str, protect: &'static str, recover: &'static str, alarm_recover: &'static str) -> ThresholdSet {
    ThresholdSet { is_rising: false, alarm, protect, recover: Some(recover), alarm_recover: Some(alarm_recover) }
}

const THRESHOLD_SETS: [ThresholdSet; 15] = [
    rising("cell_over_voltage.alarm", "cell_over_voltage.protect", Some("cell_over_voltage.recover"), Some("cell_over_voltage.alarm_recover")),
    falling("cell_under_voltage.alarm", "cell_under_voltage.protect", "cell_under_voltage.recover", "cell_under_voltage.alarm_recover"),
    rising("pack_over_voltage.alarm", "pack_over_voltage.protect", Some("pack_over_voltage.recover"), Some("pack_over_voltage.alarm_recover")),
    falling("pack_under_voltage.alarm", "pack_under_voltage.protect", "pack_under_voltage.recover", "pack_under_voltage.alarm_recover"),
    falling("second_cell_under_voltage.alarm", "second_cell_under_voltage.protect", "second_cell_under_voltage.recover", "second_cell_under_voltage.alarm_recover"),
    falling("second_pack_under_voltage.alarm", "second_pack_under_voltage.protect", "second_pack_under_voltage.recover", "second_pack_under_voltage.alarm_recover"),
    rising("charge_over_current.alarm", "charge_over_current.protect", None, Some("charge_over_current.alarm_recover")),
    rising("discharge_over_current.alarm", "discharge_over_current.protect", None, Some("discharge_over_current.alarm_recover")),
    rising("cell_high_temperature.charge_alarm", "cell_high_temperature.charge_protect", Some("cell_high_temperature.charge_recover"), Some("cell_high_temperature.charge_alarm_recover")),
    rising("cell_high_temperature.discharge_alarm", "cell_high_temperature.discharge_protect", Some("cell_high_temperature.discharge_recover"), Some("cell_high_temperature.discharge_alarm_recover")),
    falling("cell_low_temperature.charge_alarm", "cell_low_temperature.charge_protect", "cell_low_temperature.charge_recover", "cell_low_temperature.charge_alarm_recover"),
    falling("cell_low_temperature.discharge_alarm", "cell_low_temperature.discharge_protect", "cell_low_temperature.discharge_recover", "cell_low_temperature.discharge_alarm_recover"),
    rising("mosfet_temperature.alarm", "mosfet_temperature.protect", Some("mosfet_temperature.recover"), Some("mosfet_temperature.alarm_recover")),
    rising("ambient_temperature.high_alarm", "ambient_temperature.high_protect", Some("ambient_temperature.high_recover"), Some("ambient_temperature.high_alarm_recover")),
    falling("ambient_temperature.low_alarm", "ambient_temperature.low_protect", "ambient_temperature.low_recover", "ambient_temperature.low_alarm_recover"),
];

/// (1st level, 2nd level, is_rising): the 2nd level must be beyond the 1st.
const LEVEL_PAIRS: [(&str, &str, bool); 6] = [
    ("cell_under_voltage.protect", "second_cell_under_voltage.protect", false),
    ("cell_under_voltage.alarm", "second_cell_under_voltage.alarm", false),
    ("pack_under_voltage.protect", "second_pack_under_voltage.protect", false),
    ("pack_under_voltage.alarm", "second_pack_under_voltage.alarm", false),
    ("charge_over_current.protect", "over_current_2.charge_protect", true),
    ("discharge_over_current.protect", "over_current_2.discharge_protect", true),
];

fn label_of(key: &str) -> String {
    all_fields()
        .find(|(_, _, full_key)| full_key == key)
        .map_or(key.to_string(), |(group, field, _)| format!("{} {}", group.title, field.label.to_lowercase()))
}

/// `low` must be below `high` (or equal when `may_be_equal`); skipped if either value is missing.
fn check_order(values: &SettingValues, low: &str, high: &str, may_be_equal: bool, problems: &mut Vec<SettingProblem>) {
    let (Some(&low_value), Some(&high_value)) = (values.get(low), values.get(high)) else { return };
    let is_in_order = if may_be_equal { low_value <= high_value + 1e-9 } else { low_value < high_value - 1e-9 };
    if !is_in_order {
        let relation = if may_be_equal { "at most" } else { "below" };
        problems.push(SettingProblem {
            field_keys: vec![low.to_string(), high.to_string()],
            message: format!("{} ({low_value}) must be {relation} {} ({high_value})", label_of(low), label_of(high)),
        });
    }
}

/// Every range and ordering problem in `values`.
pub fn check_values(values: &SettingValues) -> Vec<SettingProblem> {
    let mut problems = Vec::new();
    for (_, field, key) in all_fields() {
        let Some(&value) = values.get(&key) else { continue };
        if !value.is_finite() || value < field.minimum - 1e-9 || value > field.maximum + 1e-9 {
            problems.push(SettingProblem {
                message: format!("{} must be {}–{} {} (it is {value})", label_of(&key), field.minimum, field.maximum, field.unit),
                field_keys: vec![key],
            });
        }
    }
    for set in &THRESHOLD_SETS {
        // Written for a falling (under-voltage) set: protect < recover ≤ alarm-recover, protect ≤ alarm ≤ alarm-recover.
        let ordered = |low: &'static str, high: &'static str| if set.is_rising { (high, low) } else { (low, high) };
        if let Some(recover) = set.recover {
            let (low, high) = ordered(set.protect, recover);
            check_order(values, low, high, false, &mut problems);
            if let Some(alarm_recover) = set.alarm_recover {
                let (low, high) = ordered(recover, alarm_recover);
                check_order(values, low, high, true, &mut problems);
            }
        }
        let (low, high) = ordered(set.protect, set.alarm);
        check_order(values, low, high, true, &mut problems);
        if let Some(alarm_recover) = set.alarm_recover {
            let (low, high) = ordered(set.alarm, alarm_recover);
            check_order(values, low, high, true, &mut problems);
        }
    }
    for (first_level, second_level, is_rising) in LEVEL_PAIRS {
        let (low, high) = if is_rising { (first_level, second_level) } else { (second_level, first_level) };
        check_order(values, low, high, false, &mut problems);
    }
    problems
}

// --- Write plan ---

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldChange {
    pub key: String,
    pub label: String,
    pub unit: String,
    pub old_value: f64,
    pub new_value: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GroupChange {
    pub group_key: String,
    pub title: String,
    pub write_cid2: u8,
    pub read_cid2: u8,
    pub old_info: Vec<u8>,
    pub new_info: Vec<u8>,
    pub field_changes: Vec<FieldChange>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WritePlan {
    /// In write order. Empty when nothing changed.
    pub changes: Vec<GroupChange>,
    /// Problems in the groups that would be written; the write is refused while there are any.
    pub problems: Vec<SettingProblem>,
}

/// Compares `values` with the last read (`infos`) and lists the groups to write.
/// Read-only groups and groups that were not read are never written.
pub fn plan_write(infos: &BTreeMap<String, Vec<u8>>, values: &SettingValues) -> WritePlan {
    let mut changes = Vec::new();
    let mut problems = Vec::new();
    for group in &SETTING_GROUPS {
        let (Some(write_cid2), Some(old_info)) = (group.write_cid2, infos.get(group.key)) else { continue };
        let new_info = match encode_group(group, old_info, values) {
            Ok(info) => info,
            Err(message) => {
                problems.push(SettingProblem { field_keys: Vec::new(), message });
                continue;
            }
        };
        // Compared by value: a DB current read as FF92 (−110) and written as 006E (110) is no change.
        let old_values = decode_group(group, old_info).unwrap_or_default();
        let new_values = decode_group(group, &new_info).unwrap_or_default();
        if old_values == new_values {
            continue;
        }
        let field_changes = group
            .fields
            .iter()
            .zip(old_values.iter().zip(&new_values))
            .filter(|(_, ((_, old_value), (_, new_value)))| old_value != new_value)
            .map(|(field, ((key, old_value), (_, new_value)))| FieldChange {
                key: key.clone(),
                label: field.label.to_string(),
                unit: field.unit.to_string(),
                old_value: *old_value,
                new_value: *new_value,
            })
            .collect();
        changes.push(GroupChange {
            group_key: group.key.to_string(),
            title: group.title.to_string(),
            write_cid2,
            read_cid2: group.read_cid2,
            old_info: old_info[..group.info_length].to_vec(),
            new_info,
            field_changes,
        });
    }
    let changed_prefixes: Vec<String> = changes.iter().map(|change| format!("{}.", change.group_key)).collect();
    let mut merged = decode_all(infos);
    merged.extend(values.iter().map(|(key, value)| (key.clone(), *value)));
    problems.extend(check_values(&merged).into_iter().filter(|problem| {
        problem.field_keys.iter().any(|key| changed_prefixes.iter().any(|prefix| key.starts_with(prefix.as_str())))
    }));
    WritePlan { changes, problems }
}

// --- Serial: read and write groups ---

/// Sends a read (up to `READ_ATTEMPTS` times) and returns the INFO of an RTN 0 reply.
pub fn read_group_info(link: &mut SerialLink, address: u8, group: &SettingGroup) -> Result<Vec<u8>, String> {
    let mut problem = String::from("no reply");
    for _ in 0..READ_ATTEMPTS {
        let (_raw, frame) = link.request_pace(address, group.read_cid2, &[], READ_REPLY_TIMEOUT);
        let Some(frame) = frame else { continue };
        match pace_frame::parse_reply(&frame) {
            Ok(reply) if reply.return_code == 0 && reply.info.len() >= group.info_length => return Ok(reply.info),
            Ok(reply) if reply.return_code == 0 => problem = format!("{} INFO bytes, expected {}", reply.info.len(), group.info_length),
            Ok(reply) => problem = format!("answered {}", pace_frame::return_code_text(reply.return_code)),
            Err(error) => problem = format!("bad frame: {error}"),
        }
    }
    Err(format!("{} ({:02X}): {problem}", group.title, group.read_cid2))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SettingsRead {
    /// Group key → INFO of the read reply.
    pub infos: BTreeMap<String, Vec<u8>>,
    /// Groups that did not answer.
    pub problems: Vec<String>,
}

/// Reads every group (read-only).
pub fn read_all_groups(link: &mut SerialLink, address: u8) -> SettingsRead {
    let mut read = SettingsRead::default();
    for group in &SETTING_GROUPS {
        match read_group_info(link, address, group) {
            Ok(info) => {
                read.infos.insert(group.key.to_string(), info[..group.info_length].to_vec());
            }
            Err(problem) => read.problems.push(problem),
        }
    }
    read
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GroupWriteResult {
    pub group_key: String,
    pub title: String,
    /// The pack answered the write with RTN 0.
    pub is_accepted: bool,
    /// The read-back equals what was written.
    pub does_read_back_match: bool,
    pub read_back_info: Option<Vec<u8>>,
    pub problem: Option<String>,
}

/// WRITES one group to the battery, then reads it back and compares. Sent once, never repeated.
pub fn write_group(link: &mut SerialLink, address: u8, change: &GroupChange) -> GroupWriteResult {
    let mut result = GroupWriteResult {
        group_key: change.group_key.clone(),
        title: change.title.clone(),
        is_accepted: false,
        does_read_back_match: false,
        read_back_info: None,
        problem: None,
    };
    let (_raw, frame) = link.request_pace(address, change.write_cid2, &change.new_info, WRITE_REPLY_TIMEOUT);
    match frame.as_deref().map(pace_frame::parse_reply) {
        None => result.problem = Some("no reply to the write".into()),
        Some(Err(error)) => result.problem = Some(format!("bad reply to the write: {error}")),
        Some(Ok(reply)) if reply.return_code != 0 => {
            result.problem = Some(format!("write refused: {}", pace_frame::return_code_text(reply.return_code)))
        }
        Some(Ok(_)) => result.is_accepted = true,
    }
    let Some(group) = find_group(&change.group_key) else { return result };
    match read_group_info(link, address, group) {
        Ok(info) => {
            let info = info[..group.info_length].to_vec();
            // By value, so the pack turning a written +110 A into −110 A still counts as a match.
            result.does_read_back_match = decode_group(group, &info) == decode_group(group, &change.new_info);
            if !result.does_read_back_match && result.problem.is_none() {
                result.problem = Some("read-back differs from what was written".into());
            }
            result.read_back_info = Some(info);
        }
        Err(problem) => result.problem = Some(format!("read-back failed: {problem}")),
    }
    result
}

/// WRITES A4 (restore factory defaults). Returns the RTN.
pub fn restore_defaults(link: &mut SerialLink, address: u8) -> Result<(), String> {
    let (_raw, frame) = link.request_pace(address, CID2_RESTORE_DEFAULTS, &[], WRITE_REPLY_TIMEOUT);
    let reply = pace_frame::parse_reply(&frame.ok_or("no reply to A4")?)?;
    if reply.return_code != 0 {
        return Err(format!("A4 refused: {}", pace_frame::return_code_text(reply.return_code)));
    }
    Ok(())
}

// --- For the UI ---

#[derive(Debug, Clone, Serialize)]
pub struct FieldDescription {
    pub key: String,
    pub label: &'static str,
    pub unit: &'static str,
    pub decimals: u8,
    pub minimum: f64,
    pub maximum: f64,
    pub is_flag: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GroupDescription {
    pub key: &'static str,
    pub title: &'static str,
    pub section: SettingSection,
    pub is_writable: bool,
    pub fields: Vec<FieldDescription>,
}

pub fn describe_groups() -> Vec<GroupDescription> {
    SETTING_GROUPS
        .iter()
        .map(|group| GroupDescription {
            key: group.key,
            title: group.title,
            section: group.section,
            is_writable: group.write_cid2.is_some(),
            fields: group
                .fields
                .iter()
                .map(|field| FieldDescription {
                    key: field_key(group, field),
                    label: field.label,
                    unit: field.unit,
                    decimals: field.decimals,
                    minimum: field.minimum,
                    maximum: field.maximum,
                    is_flag: field.encoding == FieldEncoding::EnableFlag,
                })
                .collect(),
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::pace_frame::parse_reply;

    /// INFO from the RTN 00 reply in `tests/fixtures/<cid2>.txt`.
    pub(crate) fn fixture_info(cid2: u8) -> Vec<u8> {
        let text = std::fs::read_to_string(format!("{}/tests/fixtures/{cid2:02X}.txt", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let raw = text.lines().find_map(|line| line.strip_prefix("raw ")).unwrap().replace("\\r", "\r");
        parse_reply(raw.as_bytes()).unwrap().info
    }

    /// Every group as the COM7 pack answered it (2026-10-29).
    pub(crate) fn fixture_infos() -> BTreeMap<String, Vec<u8>> {
        SETTING_GROUPS.iter().map(|group| (group.key.to_string(), fixture_info(group.read_cid2))).collect()
    }

    #[test]
    fn group_table_is_consistent() {
        for group in &SETTING_GROUPS {
            for field in group.fields {
                assert!(field.offset + field.encoding.byte_count() <= group.info_length, "{} {}", group.key, field.key);
            }
            let mut keys: Vec<&str> = group.fields.iter().map(|field| field.key).collect();
            keys.sort();
            keys.dedup();
            assert_eq!(keys.len(), group.fields.len(), "duplicate key in {}", group.key);
        }
    }

    #[test]
    fn decodes_the_test_pack_settings() {
        let values = decode_all(&fixture_infos());
        let expected = [
            ("cell_over_voltage.alarm", 3.55),
            ("cell_over_voltage.alarm_recover", 3.45),
            ("cell_under_voltage.protect", 2.8),
            ("cell_under_voltage.protect_delay", 2000.0),
            ("cell_under_voltage.protect_recover_delay", 2.0),
            ("pack_over_voltage.protect", 57.6),
            ("pack_under_voltage.alarm_recover", 48.0),
            ("second_pack_under_voltage.protect", 38.4),
            ("charge_over_current.protect", 65.0),
            ("charge_over_current.alarm_delay", 10_000.0),
            ("discharge_over_current.alarm", 110.0),
            ("discharge_over_current.alarm_recover", 100.0),
            ("over_current_2.discharge_protect", 150.0),
            ("over_current_2.charge_protect", 75.0),
            ("short_circuit.delay", 300.0),
            ("cell_high_temperature.charge_alarm_recover", 50.0),
            ("cell_low_temperature.discharge_protect", -20.0),
            ("ambient_temperature.low_alarm", -15.0),
            ("ambient_temperature.high_protect", 65.0),
            ("mosfet_temperature.protect", 115.0),
            ("full_charge.cut_off_voltage", 56.0),
            ("full_charge.low_soc_alarm", 5.0),
            ("balancing.start_difference", 30.0),
            ("sleep.cell_voltage", 3.15),
            ("cell_failure.fault_recover_delay", 5.0),
            ("temperature_difference.fault", 15.0),
        ];
        for (key, value) in expected {
            assert_eq!(values.get(key), Some(&value), "{key}");
        }
        assert_eq!(values.len(), all_fields().count());
    }

    #[test]
    fn unchanged_values_encode_to_the_same_values() {
        let infos = fixture_infos();
        let values = decode_all(&infos);
        for group in &SETTING_GROUPS {
            let info = encode_group(group, &infos[group.key], &values).unwrap();
            assert_eq!(decode_group(group, &info), decode_group(group, &infos[group.key]), "{}", group.key);
            if group.key != "discharge_over_current" {
                assert_eq!(info, infos[group.key], "{}", group.key);
            }
        }
        let plan = plan_write(&infos, &values);
        assert!(plan.changes.is_empty());
        assert!(plan.problems.is_empty(), "{:?}", plan.problems);
    }

    #[test]
    fn the_test_pack_settings_pass_our_checks() {
        assert_eq!(check_values(&decode_all(&fixture_infos())), Vec::new());
    }

    #[test]
    fn a_change_patches_only_its_bytes() {
        let infos = fixture_infos();
        let mut values = decode_all(&infos);
        values.insert("cell_under_voltage.protect".into(), 2.75);
        let plan = plan_write(&infos, &values);
        assert!(plan.problems.is_empty(), "{:?}", plan.problems);
        assert_eq!(plan.changes.len(), 1);
        let change = &plan.changes[0];
        assert_eq!((change.write_cid2, change.read_cid2), (0xD2, 0xD3));
        let mut expected = infos["cell_under_voltage"].clone();
        expected[3..5].copy_from_slice(&2750u16.to_be_bytes());
        assert_eq!(change.new_info, expected);
        assert_eq!(change.field_changes.len(), 1);
        assert_eq!((change.field_changes[0].old_value, change.field_changes[0].new_value), (2.8, 2.75));
    }

    #[test]
    fn discharge_currents_are_written_positive_like_pbmstools() {
        let infos = fixture_infos();
        let mut values = decode_all(&infos);
        values.insert("discharge_over_current.protect".into(), 140.0);
        values.insert("over_current_2.discharge_protect".into(), 160.0);
        let plan = plan_write(&infos, &values);
        let discharge = plan.changes.iter().find(|change| change.group_key == "discharge_over_current").unwrap();
        assert_eq!(discharge.new_info[3..5], 140u16.to_be_bytes());
        // The other currents in the frame go positive too (the pack holds them as FF92, FF9C).
        assert_eq!(discharge.new_info[1..3], 110u16.to_be_bytes());
        assert_eq!(discharge.field_changes.len(), 1);
        let second_level = plan.changes.iter().find(|change| change.group_key == "over_current_2").unwrap();
        assert_eq!(second_level.new_info[0..2], 160u16.to_be_bytes());
    }

    #[test]
    fn temperatures_encode_with_273() {
        let infos = fixture_infos();
        let mut values = decode_all(&infos);
        values.insert("cell_low_temperature.charge_protect".into(), -2.0);
        let plan = plan_write(&infos, &values);
        assert_eq!(plan.changes[0].new_info[3..5], 2710u16.to_be_bytes());
    }

    #[test]
    fn under_voltage_ordering_is_checked() {
        let infos = fixture_infos();
        let mut values = decode_all(&infos);
        // Protect above recover (2.9).
        values.insert("cell_under_voltage.protect".into(), 2.95);
        let plan = plan_write(&infos, &values);
        assert!(plan.problems.iter().any(|problem| problem.field_keys
            == vec!["cell_under_voltage.protect".to_string(), "cell_under_voltage.recover".to_string()]));
    }

    #[test]
    fn over_voltage_ordering_is_the_mirror() {
        let mut values = decode_all(&fixture_infos());
        values.insert("cell_over_voltage.recover".into(), 3.65);
        let problems = check_values(&values);
        assert!(problems.iter().any(|problem| problem.field_keys
            == vec!["cell_over_voltage.recover".to_string(), "cell_over_voltage.protect".to_string()]));
    }

    #[test]
    fn second_level_must_be_beyond_the_first() {
        let mut values = decode_all(&fixture_infos());
        values.insert("second_cell_under_voltage.protect".into(), 2.85);
        values.insert("second_cell_under_voltage.recover".into(), 2.9);
        values.insert("second_cell_under_voltage.alarm_recover".into(), 2.95);
        let problems = check_values(&values);
        assert!(problems.iter().any(|problem| problem.field_keys
            == vec!["second_cell_under_voltage.protect".to_string(), "cell_under_voltage.protect".to_string()]));
    }

    #[test]
    fn our_limits_win_over_anything_else() {
        let infos = fixture_infos();
        let mut values = decode_all(&infos);
        values.insert("cell_over_voltage.protect".into(), 4.2);
        let plan = plan_write(&infos, &values);
        assert!(plan.problems.iter().any(|problem| problem.field_keys == vec!["cell_over_voltage.protect".to_string()]));
    }

    #[test]
    fn problems_in_unchanged_groups_do_not_block_a_write() {
        let mut infos = fixture_infos();
        // The pack itself holds a value outside our limits (cell OV protect 3.80 V)…
        infos.get_mut("cell_over_voltage").unwrap()[3..5].copy_from_slice(&3800u16.to_be_bytes());
        let mut values = decode_all(&infos);
        // …and the user changes something else.
        values.insert("sleep.delay".into(), 60.0);
        let plan = plan_write(&infos, &values);
        assert_eq!(plan.changes.len(), 1);
        assert!(plan.problems.is_empty(), "{:?}", plan.problems);
    }

    #[test]
    fn read_only_groups_are_never_written() {
        let infos = fixture_infos();
        let mut values = decode_all(&infos);
        values.insert("cell_failure.alarm_difference".into(), 400.0);
        assert!(plan_write(&infos, &values).changes.is_empty());
    }

    #[test]
    fn a_value_that_does_not_fit_is_refused() {
        let infos = fixture_infos();
        let mut values = decode_all(&infos);
        values.insert("cell_under_voltage.alarm_delay".into(), 30_000.0);
        let plan = plan_write(&infos, &values);
        assert!(!plan.problems.is_empty());
    }
}
