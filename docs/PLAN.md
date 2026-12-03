# Implementation plan: Solis Storage Tools → a better PbmsTools (2026-10-29)

## Context

Today the app only recovers a bricked pack through the bootloader. The owner wants one small exe that does everything PbmsTools does, but is safer and easier to use:

- Auto-connect to the right COM port.
- Clearer live data.
- Settable poll speed.
- Every setting and calibration.
- One login for the whole app.
- Safer firmware updates.
- A one-click "low battery rescue".

Protocol research is in [protocol/pace-serial-protocol.md](protocol/pace-serial-protocol.md) and [protocol/settings-calibration-firmware.md](protocol/settings-calibration-firmware.md). Safety rules are in [../AGENTS.md](../AGENTS.md): reads are fine, but **every write to a battery needs the owner's OK** (say which battery).

## Step 0: confirm the protocol on the test pack (read-only)

The research leaves one big unknown: which PACE class this pack speaks (V24/V27 with 8-byte voltage groups, or OT057 with 13-byte groups).

1. Add a hidden "Probe" command, read-only.
   - Send the binary handshake `46 23 07 01 00 CRC8 65`.
   - Then send `~` reads: 0x42, 0x44, 0x90, 0xC1, 0xC2, 0xC6, 0xA6, 0xB1, D1…E7 (odd), 31, 33, AF, B6, A0, ED.
2. Save every raw reply to `tests/fixtures/<cid2>.txt`.
3. Run it on COM7 at 9600, and on RS485 if an adapter is at hand.
4. The fixtures become the unit tests for every parser. The INFO lengths of D3/D7 tell us 8 vs 13 bytes.

**Done 2026-10-29** (`cargo run --example probe -- COM7`, COM7 at 9600, ADR 01):

- Handshake reply `46 23 0E 01 01 01 | 00 52 00 17 00 00 | 01 65`: RS232, protocol serial 0x52, version 0x17 → **`OT057_HL_UART_HS001_V17`**. No challenge was needed for the `~` reads.
- Every read answered RTN 0. D1/D3/D5/D7 are **13 bytes** (OT057 layout), 31/33 are 9 bytes. D7 matches the export (46.4 / 44.8 / 46.4 V, 48.0 V alarm-recover).
- C1 reports `P16S100A-52488-1.69`, C6 `P16S100A-52488-1.69-00021939V400`.
- Raw replies are in `tests/fixtures/`.

## Architecture

The protocol modules contain no Tauri types, so they can be tested with `cargo test`.

| File | Job |
| --- | --- |
| `src/serial_link.rs` | One shared port behind a `Mutex`: open, close, send/receive with timeout, drop the RS485 echo, a "busy" lock so polling pauses during writes and updates |
| `src/pace_frame.rs` | Build/parse `~` frames: LENGTH nibble, CHKSUM, RTN text |
| `src/pace_commands.rs` | Typed reads (analog, alarms, version, SN, capacity, RTC) and their parsers, alarm-bit text |
| `src/pace_settings.rs` | Settings groups (CID2, layout 8/13-byte, scaling, limits, ordering rules), XML import/export in the PbmsTools format |
| `src/pace_calibration.rs` | Calibration and control commands (A5–AD, B2, 9A–9C, A4, B3, 0x99) |
| `src/port_scanner.rs` | Auto-connect (below) |
| `src/firmware_file.rs` | File checks (below) |
| `src/bootloader.rs` | The current recovery code from `main.rs` (unchanged behaviour) plus resume |
| `src/low_voltage_rescue.rs` | The rescue calculation (pure function, unit-tested) |
| `src/main.rs` | Tauri commands and events only |

- **New crate**: `quick-xml` (small) for the XML.
- **Background jobs**: polling runs as a background thread that emits `live-data` events. Other jobs keep using the `log` and `progress` events.
- **UI**: split into `ui/index.html`, `ui/app.js` and `ui/style.css`, still plain JS with no build step.
- **Layout**: a top bar (connection, lock, poll speed) above tabs: **Live**, **Settings**, **Calibration**, **Firmware**, **Recovery**, **Log**.

## Packages (in order; build and commit after each)

### 1. Skeleton + frame layer

**Status: Done 2026-10-29** (commit 48de33d). Code split into `src/lib.rs` modules with 11 unit tests, and `examples/probe.rs` added. The UI is unchanged, and the recovery code has not been re-tested on a battery since it moved.

- Split `main.rs` into the modules above.
- Write `pace_frame.rs` with unit tests: build a known frame and check its CHKSUM and LENGTH; parse the fixtures.
- Recovery works exactly as it does today.

### 2. Auto-connect (`port_scanner.rs`)

**Status: Done 2026-10-29.** `cargo run --example scan` on this PC finds the COM7 pack in 0.6 s (9600, RS232, `P16S100A-52488-1.70`, SN 4060050264100191); COM3 is skipped and the hung COM4 is dropped at the 5 s limit. 0x42 parser and plausibility checks are unit-tested on the fixtures. Not yet tested: the UI buttons by hand, RS485 address scan, two batteries at once, and finding a pack in the bootloader. CAN adapters wait for package 10.

- **One Connect button, no port picking.** It tries **every** interface on the PC at once: USB-serial, RS485 sticks, Bluetooth COM ports, virtual ports, and CAN adapters (package 10).
- **It only connects when good battery data comes back**:
  - The reply must have a valid frame and checksum.
  - The 0x42 analog data must parse, with a sane cell count (1–32), cells 1.5–4.5 V, and the cell sum within 20% of the pack voltage.
  - A port that echoes, sends junk, or is some other device (a modem, a GPS, Bluetooth headphones) is ignored.
- **Bluetooth and dead ports never freeze the app**:
  - Each port runs on its own thread with a hard 2 s limit for opening and 1 s per probe.
  - The whole scan is done in about 3–5 s.
  - Ports that hang are dropped and named in the log ("COM12 Bluetooth: no answer").
- **Live results**: the scan shows each port as it goes (trying… / no reply / **battery found**). If two batteries answer, the user picks one from that list.
- **Probe steps**, all **in parallel** (one thread per port) and **read-only**:
  1. `~` 0x42 to ADR 01 at 9600, then 19200 and 115200.
  2. The binary handshake (gives link type RS232/RS485 and the protocol class).
  3. Bootloader 0x61 at 57600/19200/9600, so a bricked pack is found too.
- The first port that answers is kept open.
- **Top bar**: a green chip shows `COM7 · 9600 · RS232 · App running` (or `· In bootloader`), plus the pack's model and SN.
- **Disconnect button**: closes the port and stops polling.
- **Manual mode** (a collapsed "Advanced" section): pick port, baud and address yourself.
- **RS485**:
  - After the port is found, scan ADR 1–16 with 0x42 (300 ms each) and list every pack found.
  - The user picks one pack, or "All" for a stack view.
- **The last good port is remembered** and tried first next time.

### 3. Live data tab

**Status: Done 2026-10-29.** `cargo run --example live -- COM7` polls the pack (0x42 + 0x44 in 384 ms, D1/D3 limits, C1/C2) and matches the fixtures; 0x44 parser, alarm text, summary and CSV are unit-tested. Not yet tested: the Live tab by hand (tiles, chart, CSV file, poll speeds), real alarms/balancing bits, and the RS485 "All packs" view.

- **Poll speed**: settable in the top bar (0.5 s, 1 s, 2 s, 5 s, 10 s, or custom; default 1 s).
  - One round: 0x42 + 0x44 every tick.
  - Version, SN and capacity are read once at connect and then every 60 s.
- **Big tiles**: SOC, pack voltage, current (+ = charging, − = discharging), power (W), remaining/full Ah, SOH, cycles, time to empty or full.
- **Cell grid** for 16 cells:
  - The highest cell is shown red and the lowest blue.
  - Spread (max−min, in mV) is shown, plus the balancing bits.
  - Each cell's colour shows how close it is to the under-voltage or over-voltage limit, taken from the settings that were read.
- **Temperatures**: cells, MOSFET and ambient.
- **Status bar**: charge and discharge MOSFET on/off, current limit, heater.
- **Alarms** as plain text with severity (protection = red, warning = amber, fault = red). It also shows when each alarm started and when it cleared, in this session.
- **Chart**: a small built-in chart (canvas, no library) of pack voltage, current, SOC and cell spread over the last 10 minutes to 2 hours.
- **CSV recording**: a "Record CSV" button writes every poll to a file. The user picks the file name. The file has a timestamp and all the values.
- **RS485 "All packs" view**: one row per pack (SOC, voltage, current, min/max cell, alarms). Click a row to open that pack.

### 4. Global access (login)

**Status: Done 2026-10-29.** `src/access_control.rs` (levels, salted SHA-256 hashes in `passwords.txt` in the app config folder, 30-min idle lock) has 7 unit tests; the backend refuses `repair` and `change_password` below Admin. No battery involved. Not yet tested: the padlock, dialogs and greyed Repair button by hand in the window.

- **Padlock in the top bar.** Click it, enter the password, and the whole app is unlocked until you lock it again or 30 minutes pass without use.
- **Levels**:
  - Locked: view, poll, export.
  - **Technician**: write settings, calibration, low-voltage rescue.
  - **Admin**: firmware update, recovery, restore defaults, serial numbers, MOSFET control.
- Locked buttons stay visible but greyed, with "Unlock to use".
- **Passwords**: defaults are the PbmsTools ones (123456 / 888888), so technicians already know them. They can be changed in a small settings dialog. The app stores only a salted SHA-256 hash in its config file.
- This is a guard against mistakes, not security; the BMS has no password (see the protocol notes).

### 5. Settings tab

**Status: Done 2026-10-29.** `src/pace_settings.rs` (19 groups, byte map, our limits, ordering rules, write plan) and `src/settings_xml.rs` (import/export; a small tag scanner instead of `quick-xml`), 24 new unit tests: every fixture decodes to the export values, re-encodes to the same bytes, and the example XML round-trips byte-for-byte. `cargo run --example settings -- COM7` reads all 19 groups (1.8 s), passes our checks, and exports a file identical to the example. **First write test (owner's OK, 2026-10-29)**: `cargo run --example settings_write` on COM7 (RS232 converter, SN 4060050264100191) set sleep delay 30 → 31 min (A8 RTN 0, read-back matched), then back to 30 (matched). Still to test: a DB write (positive currents, like PBmsTools), Restore defaults (A4), and the Settings tab by hand.

- **Read all**: read every group and show it in the same groups as PbmsTools (Voltage, Current, Temperature, Balancing/Sleep, Second level, Other), with units.
- **Edit and validate**: each field is range-checked with **our own limits**, never the ones in an imported file. Ordering rules, checked both on entry and before writing:
  - For under-voltage: protect < recover ≤ alarm-recover, and alarm ≥ protect.
  - For over-voltage: the reverse.
  - The 2nd level must be beyond the 1st level.
- **Write changes** sends only the groups that changed:
  1. A confirm box lists old → new values and names the pack (model, SN, port).
  2. Before writing, it saves an automatic backup XML in `backups/<SN>_<date>.xml`.
  3. After writing, it reads back and compares. Any group that differs is shown red.
- **Export / Import XML** in the PbmsTools format.
  - Import fills the form and highlights the differences; nothing is written until the user presses Write.
  - Test: the example file must round-trip byte-for-byte.
- **Restore defaults** (A4): Admin only, takes an automatic backup first.

### 6. Calibration + control tab

**Status: Done 2026-10-29.** `src/pace_calibration.rs` (calibration with our range and "close to the pack's reading" checks, capacity/SOC, clock, control, SNs, A1 history parser and CSV), 14 new unit tests on the A6/B1/42/A1 fixtures; the Calibration tab and its Tauri commands. Read-only on COM7 with `cargo run --example calibration -- COM7`: A6, B1 and all 872 history records (about 4 a second) read and parse. **First writes (owner's OK, 2026-10-29)** with `cargo run --example calibration_write` on COM7 (SN 4060050264100191): clock B2 set to PC time (was 21 s slow, read-back matched); pack voltage AD calibrated to its own reading 51368 mV (RTN 0, reads 51368 after). Pack SN C4 written with its own value (RTN 0, C2 read-back byte-identical). Note: the BMS SN in C2 is padded with spaces, ours with zeros (untested). Still to test: a real meter calibration, currents, SOC/capacity, control commands, BMS SN, and the tab by hand. Found: A5 is the "intermittent charge limit" (75–96 %), not SOC; SOC is set through the remaining capacity (A7).

- **Calibration**:
  - Each item shows the live reading next to an "actual (measured)" input and a Calibrate button: pack voltage, cell reference, charge current, discharge current, zero current.
  - Capacity: remaining, full and design.
  - SOC.
  - RTC: "Set to PC time" in one click.
  - After each one, re-read and show the before/after values.
- **Control** (Admin): charge/discharge MOSFET on/off, sleep, buzzer, LED, balancing (0x99), clear history, read the history log into a table and export it to CSV.
- **Serial numbers**: write the BMS SN and pack SN (Admin).

### 7. Low-voltage rescue (one click)

**Status: Done 2026-10-29.** `src/low_voltage_rescue.rs` (calculation, JSON backup, restore plan; 7 unit tests on the fixtures, incl. our rules holding after every single write in both orders), the Live-tab button, confirm box, yellow banner and Restore (Technician). Write order: A8 → 30 → 32 → D2 → D6, restore in reverse; a write stops at the first failure. Changes from the plan: 1st-level cell protect floor is 2.05 V (so the 2nd level fits at 2.00 V), so the refusal is below **2.15 V**, not 2.10 V; values only ever go down; Restore also needs the pack above its original recover. Before writing, the rescue saves a full copy of every setting (`<SN>_before_rescue_<date>.xml`) plus the JSON of the old limits; Restore writes the JSON back, or, with no backup (banner shown when the D3 protect read is below 2.80 V), safe defaults (this pack's own values: cell 2.9/2.8/2.9/3.0, pack 46.4/44.8/46.4/48.0, 2nd level 2.5/2.4/2.7/2.8 and 40/38.4/43.2/44.8, sleep 3.15 V). Read-only on COM7 (`cargo run --example rescue_plan -- COM7 [9600 1 2600]`): the healthy pack (3.205 V) is refused "no rescue needed"; an assumed 2.6 V cell gives the plan shown in the test. **Not yet tested on a battery** (needs a low pack and the owner's OK): the writes, the restore, the banner after a reconnect.

**Why**: a deep-discharged pack trips under-voltage protection, shuts down or sleeps, and can't be woken to charge. This lowers the limits **below the present voltage** so the pack stays awake long enough for the user to charge it. Then it puts the limits back.

**Button**: "Low battery rescue" on the Live tab (Technician level).

1. Read the live data (min cell mV, pack mV) and the groups D3, D7, 31, 33, and sleep voltage A8.
2. Work out the new values (`low_voltage_rescue.rs`, pure, unit-tested):
   - **Cell protect** = max(2.00 V, min cell − 150 mV).
   - **Cell recover** = max(protect + 50 mV, min cell − 100 mV), but no higher than min cell − 50 mV.
   - **Cell alarm** and **alarm-recover** are set to the recover value.
   - **Pack values**: the same rule using the pack voltage and 16 × the cell margins, kept within 15–50 V.
   - **2nd level**: set 100 mV/cell below the 1st level, but not under 2.0 V.
   - **Sleep voltage**: below the protect value.
   - If min cell is below 2.10 V, there is no room left. Refuse, and tell the user to use a charger that can force-charge, or PbmsTools test mode.
3. Show a confirm box: battery name/SN/port, a table of the old and new values, and "Charge the battery now. Press Restore when it is above X V."
4. Save the old values to `backups/<SN>_rescue_<date>.json`, then write. Order matters: for under-voltage, lower protect before recover, so every step stays valid. Read back each group and compare.
5. A yellow banner stays on the screen: "Rescue limits active, restore after charging".
   - **Restore normal limits** writes the saved values back. It is greyed out until the min cell is above the original recover voltage.
   - The banner shows again on the next connect to that SN (the backup file is checked).

### 8. Safer firmware update

**File checks done early (2026-10-29), the update itself is not built yet.** `src/firmware_file.rs` (13 unit tests) unwraps OTA files only when the header length, the header CRC-16/Modbus of the image and the trailer CRC-16/Modbus of header+image all match; anything else is refused. The Recovery tab now shows the checklist and Repair sends only the unwrapped image. `cargo run --example firmware_check` on the real files: the 5 kWh OTA 1.69-TEST and 1.70 files pass, and both OTA files (5 and 10 kWh) unwrap to exactly the plain .bin; the 10 kWh file is refused for the 5 kWh pack (model 52347 vs 52488). RAM for the stack-pointer check is 0x2000_0000–0x2002_4000 (144 KB; the files use 0x2002_1508), not 0x2001_FFFF.

**Before anything is sent** (`firmware_file.rs`; the result shows as a green/red checklist):

1. **File type**: detect an OTA file by its 0x100-byte header ("BMS…").
   - Strip the header and the 2-byte trailer, and check the trailer CRC (once the CRC type is known, see the research list).
   - Otherwise refuse the file. Never send OTA bytes raw.
2. **Vector table**:
   - The stack pointer at offset 0 must be in RAM (0x2000_0000–0x2001_FFFF).
   - The reset vector at offset 4 must be in 0x0800_5000–0x0807_FFFF and odd (Thumb).
3. **Size** ≤ 0x7B000 (0x08005000–0x0807FFFF), and a multiple of 4. The file must not be all 0xFF or all zeros.
4. **Model**: chars 2–11 of the file name are compared with the model read from the pack (C1/C6, or the model string the pack reports). Show both side by side.
5. **Version**: show the version on the pack and the version in the file. Downgrades need an extra tick.
6. **SHA-256** of the file is shown and logged.

**Before the jump:**

- Automatic settings backup (XML) and capacity/calibration snapshot (A6 and the values just read).
- Check the pack is healthy enough: SOC ≥ 20%, no short-circuit or fault bits, current near 0 A. If not, warn and need an extra tick.
- Ask Windows to stay awake (`SetThreadExecutionState`) for the whole update. Polling is stopped and the port is locked.

**Jump:**

- Send the jump frame. Require a valid reply (checksum correct) with **RTN 0**. Stop on RTN 9 (wrong model).
- **No reply = stop**, unlike PACE, which carries on. The only exception: the scanner already sees the bootloader (0x61), in which case go straight to the upload.

**Upload** (`bootloader.rs`):

- Check that each reply's command matches the request.
- 5 tries per block, with a live "block n / N, retries" counter.
- **Resume**: on failure, re-handshake and restart at the last good offset. Fall back to a full restart only if the bootloader rejects that.
  - **Unknown** whether the PACE bootloader accepts that; test on the pack, otherwise keep the full restart.
- Keep the "unstick" routine as the last resort, with the same 3 attempts as now.

**After the update:**

1. Wait for the app to boot, re-connect, and read C1/C6. Confirm the new version is on the pack.
2. Re-read the settings and compare them with the backup. Offer "Write the backup back" if anything changed. The PACE app saves calibration at 0x08003800, but this is a check anyway.
3. A full log is saved to `logs/update_<SN>_<date>.txt`.

**Battery test when this package is built** (needs the owner's OK on the day; the owner asked for it on 2026-10-29):

1. COM7 pack (5 kWh, `P16S100A-52488`, SN 4060050264100191, RS232 converter) is on 1.70. Update it to `5kwh（OTA）-P21939V400-52488-1.69-TEST.bin` from `Downloads`: the OTA file, so the app must unwrap it itself (checks already pass, see above).
2. Confirm C1 then reports 1.69 and the settings match the backup.
3. Update back to 1.70 with the plain `P21939V400-52488-1.70.bin`, and confirm again.
4. If the jump or upload fails, the pack is in the bootloader: use the Recovery tab with the 1.70 file.

### 9. Recovery tab

- Same as today, but the port comes from the scanner (it already knows the pack is in the bootloader), and it uses the same file checks as package 8.
- After success, it offers to re-import the last backup XML for that SN.

### 10. CAN (USB-CAN adapter)

Notes: [protocol/can-protocol.md](protocol/can-protocol.md). On CAN the pack speaks the inverter protocol selected in its settings (Pylon 11-bit or SolisStorage 29-bit), at 500 kbit/s.

**Adapter layer** (`src/can_adapter.rs`):

- A small trait: open(bitrate), send(frame), receive(timeout). Windows has no single standard CAN API, so we support every common adapter family behind that trait.
- Each vendor DLL is **loaded at runtime only if it is installed** (`libloading`, a tiny crate), so the exe stays small and nothing extra is bundled.

| Driver | Adapters | How it connects |
| --- | --- | --- |
| slcan (Lawicel ASCII) | CANable, CANtact, USBtin, most cheap "USB-CAN" sticks, Arduino/ESP32 builds | Shows up as a COM port; uses the `serialport` crate, no DLL |
| ZLG / Chinese USBCAN | CANalyst-II, ZLG USBCAN-I/II, GCAN, Chuangxin USBCAN (common with Solis/PACE service kits) | `ControlCAN.dll` (VCI_OpenDevice / VCI_Transmit / VCI_Receive) |
| PEAK | PCAN-USB, PCAN-USB FD | `PCANBasic.dll` |
| Kvaser | Leaf, U100, Memorator | `canlib32.dll` |
| candleLight / gs_usb | candleLight, CANable 2 (candleLight firmware), Geschwister Schneider | `candle_api.dll` (WinUSB) |
| Ixxat | USB-to-CAN V2 | `vcinpl2.dll` |

- **Connect** lists every adapter it finds from all the drivers: COM ports answering slcan `V\r`, plus the devices each installed DLL reports. A pack that is already talking at 500k or 250k is detected by listening for frames.
- **Build order**: slcan + ZLG first, because they cover most adapters. PEAK, Kvaser, candleLight and Ixxat follow; each is about 100 lines.
- **Testing**: test each driver on real hardware we have. Drivers we can't test are marked "untested" in the UI.

**Decoders** (`src/can_decoders.rs`, pure, unit-tested):

- Pylon: 0x351/355/356/359/35C/35E/35F.
- SolisStorage: PGN 0x03–0x06, 0x0B, 0x22–0x27, 0x30–0x35, 0x3C–0x3F, 0x40, and the per-cell 0x69/0x6A frames.
- Both decoders produce the same `LiveData` struct as RS232, so the Live tab works unchanged.
- Cells and temperatures appear only with SolisStorage; the Pylon view says "cell data needs SolisStorage, or connect RS232".

**Modes**:

- **Listen only** (default, sends nothing): decodes what the pack sends.
- **Act as inverter**: sends the keepalive the protocol expects so the pack keeps talking.
  - Pylon: 0x305 every 1 s.
  - SolisStorage: 0x18A00001 heartbeat reply, 0x18B00001 status, 0x18A50001 RTC.
  - These are known, harmless frames, but per AGENTS.md they are still sends, so **ask the owner before the first test**.
- **Multi-pack**: SolisStorage pack/cluster ID fields give one row per pack in the "All packs" view.
- **Raw view**: a scrolling frame log (ID, data, period) with record-to-CSV, for capturing unknown frames.

**Firmware update over CAN** (Protocol A, port `Hybrid\BatteryImageSend.c`):

- Steps: 0x4610 start → per 128-byte block 0x4630 / 0x4650 × n / 0x4670 with CRC-16/Modbus, reply 0x4680 = 0xA2 → 0x4690 query → 0x46B0 finish → 0x46D0 activate, polling until done.
- It uses the same file checks as package 8, and sends the raw image.
- **Blocked until**:
  - We capture a real CAN update (the S6 inverter updating a pack), using the raw view above.
  - We know OTA header bytes 0x0C / 0x0F.
  - We confirm the PACE app's reply codes.
- Then first test with the owner's OK. RS232 stays the recommended update path and recovery stays RS232-only, because the bootloader's CAN support is not confirmed.

**Not over CAN**: settings, calibration and the rescue. The tool says "connect RS232/RS485 for settings".

## Research still needed (read the decompiled code, no battery writes)

- ~~The OTA trailer CRC type, and the OTA header layout~~: solved 2026-10-29, see `src/firmware_file.rs`.
- The binary handshake challenge (`BuildExpectedEncryption`), which is needed only if the probe shows the pack demands it.
- The full OT057 13-byte layouts, if Step 0 shows this pack uses them.
- Whether the bootloader accepts a 0x63 resume at an offset other than 0. Read it from the PACE upgrade tool; if that tool never does it, test only on the owner's OK.

## Verification

- **Unit tests** (`cargo test`):
  - Frame build/parse and checksums.
  - Every parser against the Step 0 fixtures.
  - The settings ordering rules.
  - The rescue calculation (normal, near 2.0 V, refused).
  - The firmware-file checks (good bin, OTA file, wrong size, bad vector table).
  - The CAN decoders (Pylon and SolisStorage frames from `Hybrid-set01\docs\requiredUpdates\evidence\`), and the CAN update CRC against `Hybrid\BatteryImageSend.c`.
  - The XML round-trip of `docs/reference/settings-export-example.xml`.
- **Build**: `cargo build --release`, and check that the exe stays small (target < 5 MB).
- **Read-only tests on COM7**: auto-connect, live data matches PbmsTools side by side, poll speeds, CSV, settings read, export.
- **Write tests only with the owner's OK, one at a time**:
  1. Write one setting and read it back.
  2. Low-voltage rescue, then restore.
  3. One calibration (RTC first, as it is harmless).
  4. A firmware update: 1.70 → 1.69-TEST (OTA file, unwrapped by the app) → back to 1.70 (see package 8).
  5. Recovery.
