# Settings, calibration, control and firmware update (PACE `~` protocol)

Researched 2026-10-29 from the decompiled PBmsLVTools (`reference/decompiled/PBmsLVTools/`) and BMS Upgrade V1.1.1 (`reference/decompiled/upg_V1.1.1/`). Short names used below:

- "V27" = `PBmsLVTools.Protocols/HS_PACE_232_BP_V27.cs`
- "OT057" = `PBmsLVTools.Protocols._232Protocol/OT057_HL_UART_HS001_V17.cs`

**Untested on our pack.** All values are u16 big-endian unless noted.

## 1. Settings groups (CID2 set / read)

Each group is **one frame** holding its thresholds, enable flag and delays.

| Group | Set / Read | INFO |
| --- | --- | --- |
| Cell over-voltage | D0 / D1 | Same layout as the under-voltage rows below |
| **Cell under-voltage** | **D2 / D3** | V27 (8 bytes): `[enable][alarm mV][protect mV][recover mV][delay /100 ms]` (V27:564). OT057 (13 bytes) adds `[alarm-recover mV][alarm delay][alarm-recover delay][protect-recover delay]` (OT057:1138) |
| Pack over-voltage | D4 / D5 | Same layout as cell under-voltage, values in mV |
| **Pack under-voltage** | **D6 / D7** | Same layout as cell under-voltage, values in mV (44.8 V = 44800) |
| 2nd-level cell / pack under-voltage | 30/31, 32/33 | OT057:5211/5232: `[enable][alarm][protect][recover][alarm-recover]`, no delay |
| Charge over-current | D8 / D9 | |
| Discharge over-current 1 | DA / DB | |
| Discharge over-current 2 | E2 / E3 | Delay in 25 ms units |
| Short-circuit delay | E4 / E5 | |
| Cell high / low temperature | DC/DD, DE/DF | (°C + 273) × 10 |
| MOSFET over-temperature | E0 / E1 | |
| Ambient temperature | E6 / E7 | |
| Full-charge cut-off + low-SOC alarm | AE / AF | |
| Balancing start voltage / difference | B5 / B6 | |
| Sleep voltage / delay | A8 / A0 | |
| Current limit | EE / ED | |
| Inverter protocol | 63 / 62 | |

**Limits** (V27:873-908, OT057:1551):

- Cell under-voltage values: 2.0–3.5 V each.
- Pack under-voltage values: 15–50 V each.
- Delay: 1000–20000 ms.

**PbmsTools write order** (V27:3178): D0 D2 D4 D6 D8 DA E2 AE DC DE E4 B5 A8 E0 E6, and on OT057 also 30 and 32.

**What PbmsTools checks before writing** (`ParameterSettingViewModel.cs:244-273`):

- It checks only protect against recover.
- It does **not** check alarm against protect, or 2nd level against 1st level.
- XML import skips the range checks, and the limits come from the file itself.
- After writing there is no read-back. A write NAK just flashes an error and it carries on.

**Under-voltage values in our pack's export** (`docs/reference/settings-export-example.xml`):

| Group | Alarm | Protect | Recover | Alarm-recover | Delay |
| --- | --- | --- | --- | --- | --- |
| Cell, 1st level | 2.900 | 2.800 | 2.900 | 3.000 | 2000 ms |
| Pack, 1st level | 46.4 | 44.8 | 46.4 | 48.0 | 2000 ms |
| Cell, 2nd level | 2.500 | 2.400 | 2.700 | 2.800 | |
| Pack, 2nd level | 40.0 | 38.4 | 43.2 | 44.8 | |

Related: cut-off voltage (line 504) and `CellSleepVoltage` (line 655).

**Checked on our pack (2026-10-29)**, full byte map in `src/pace_settings.rs`:

- Every write INFO has the same layout and length as the read reply, so a write is "the last read with values patched".
- Delays: one byte × 100 ms; protect-recover delays one byte × 0.5 s; short-circuit E5 one byte × 25 µs; temperatures u16 (°C + 273) × 10.
- DB (discharge over-current) holds the currents **negative** (FF92 = −110 A). PBmsTools reads them with `Math.Abs` and writes them positive; we do the same (owner's choice, 2026-10-29), and compare the read-back by value. Check what the pack stores after the first write test.
- 0x34 (cell failure, 12 bytes) and 0x35 (temperature difference, 4 bytes) are read-only: PBmsTools has no set command for them.
- DD/DF/E7 (25 bytes) hold two sides: cells charge/discharge high, charge/discharge low; E7 is ambient low first, then high.

## 2. XML format

`ExportConfigFile.cs` is a plain XmlSerializer dump of four sections:

- **FormCfg1**: D0/D2/D4/D6.
  - `WarnningValue` = alarm
  - `ProtectValue` = protect
  - `ProtectionRecoveryValue` = recover
  - `ProtectionDelayValue` = delay in ms
- **FormCfg2**
- **FormCfg3**: 30/32.
- **BmsCfgs[k].Configs[n].NewValue**: mapped by index (e.g. `[3][2]` = sleep voltage → A8).

Import only fills the form. Pressing Write then sends every group.

## 3. Calibration (V27:325-463)

- **Cell reference voltage**: A9.
- **Pack voltage**: AD.
- **Current**: charge AC, zero AA, discharge AB. Each is u16 = value / 10.
- **Capacity**: set A7, read A6. Remaining, full and design, each u16 / 10.
- **A5** (`SetCapacityReleasePercentage`): in the OT057 UI this is the "intermittent charge limit", 75–96 %, 1 byte. It does not set SOC; SOC is remaining / full, so set the remaining capacity with A7.
- Units in PbmsTools (OT057): voltages in mV (A9, AD sent as is); currents in mA, sent / 10 (AC, AA, AB); capacity in mAh, sent / 10. A6 on our pack: 29.91 / 100.80 / 105.00 Ah.
- **SOC from voltage** (our tool, not PACE): when the pack was charged or discharged around the shunt, the Ah count is wrong. The Calibration tab estimates SOC from the resting average cell voltage (LFP table in `pace_calibration.rs`), and Set SOC writes it with A7. Only reliable near full (≥ 3.40 V/cell) or empty; 20–90 % is flat.
- **RTC**: set B2, read B1. `YY-2000 M D h m s`.
- **Temperature**: not in V27. OT057 has extra coefficients around line 3436.

## 4. Control

- **Charge MOSFET**: 9A `[0 = on, 1 = off]`.
- **Discharge MOSFET**: 9B, same values.
- **Sleep**: 9C.
- **Restore defaults**: A4.
- **History**: read A1 (u16 index, 0 = newest), clear B3. Record (`case 161` in OT057): time (6 bytes), cell count + u16 mV each, temperature count + u16 (K × 10), current i16 × 10 mA, pack mV, remaining and full u16 × 10 mAh, then protection 1, protection 2, fault 1, warning 1, warning 2, and optionally the instruction byte (MOSFETs), 2 skipped bytes, fault 2, fault 3 and two reason bytes (bit 0 of the second = boot). Our pack: 72-byte records, 872 of them, record 0 in `tests/fixtures/A1.txt`.
- **Control category**: 0x99 + 1 byte (`PBmsLVTools.Interface/ControlCategory.cs`). Categories: balancing, system lock, LED, buzzer, current-limit gear, CAN protocol.
- **Test mode**: FF `[01]`.
- **Serial numbers**: set BMS SN C3, pack SN C4.
- **No shutdown or soft-reset command.**

## 5. Firmware update: how PACE does it, and its weak points

How BMS Upgrade V1.1.1 updates (`upg_V1.1.1/BMS_Upgrade/FrmMain.cs`). Frame details are in [../reference/bms_pace_n32g455.md](../reference/bms_pace_n32g455.md).

1. Send the jump frame `~25 ADR 46 FF … INFO 50 OO <file name chars 2-11 as hex>`. RTN 9 means wrong model.
2. Send 140 × 0xFF.
3. Bootloader steps: 0x61 handshake → 0x62 length → 0x63 128-byte blocks → 0x64 finish.

Weak points (we fix them all):

| Weak point | Where |
| --- | --- |
| No reply to the jump within 3 s → it carries on anyway. Any RTN other than 9 counts as OK | 1497-1517 |
| P files: no "is the pack alive" check, no version read first | 1293 |
| No image CRC, no vector-table check, OTA header and trailer not stripped (the OTA file would be flashed raw) | |
| The reply's command and offset are not matched to the request | |
| 2 tries per block, then it starts over from 0 | 1723 |
| No settings backup first | |
| No version read-back after the update | |
| Jump reply checksum not checked | 699 |
