# Handoff: grow Solis Storage Tools into a full PACE service tool (2026-10-29)

## Goal (from the owner)

One small Tauri exe that anyone can send around and use to:

1. **Poll the BMS**: show all live data (cells, temperatures, current, SOC/SOH, alarms, status, versions, SN).
2. **Update the firmware normally**: the running app is told to jump to the bootloader, then the file is sent.
3. **Check the file first**: right file for this battery (model check), OTA vs non-OTA, header/trailer and CRC, and the size fits.
4. **Settings**: read and write them, and import/export the same XML as PbmsTools (example: [reference/settings-export-example.xml](reference/settings-export-example.xml)).
5. **Recover a bricked pack**: already working (see below).

## What works today

- **Connect** (top bar): scans every COM port at once, read-only, and keeps the port where a battery answers (chip shows port · baud · RS232 · App running, plus model and SN). Advanced = manual port/baud/ADR. Tested on COM7 with `cargo run --example scan`.
- **Live tab**: after connect it polls 0x42 + 0x44 (speed set in the top bar), shows tiles, status, cell grid coloured by the D1/D3 limits, temperatures, alarms with start/clear times, a chart, and records CSV to `Documents\Solis Storage Tools\`. Read-only. Tested with `cargo run --example live -- COM7`.
- **Settings tab**: Read all (19 groups, read-only), edit with our own limits and ordering rules, Write changes (Technician: confirm box, backup XML in `Documents\Solis Storage Tools\backups\`, only the changed groups, read-back per group), Export/Import XML in the PBmsTools format, Restore defaults (Admin, backup first). Reading tested with `cargo run --example settings -- COM7`; one write tested on COM7 (sleep delay 30 → 31 → 30, read-back matched).
- **Padlock** (top bar): one unlock for the whole app (Technician 123456 / Admin 888888 by default, changeable; only salted hashes are stored in `passwords.txt` in the app config folder). Locks after 30 min without use. Locked (end customers): only Live, Log and the Wake up button are shown. Technician: also the Firmware update tab (update + automatic recovery). Admin: everything (settings writes, calibration, rescue, control, SN, bootloader console). Items above the level are hidden, and the backend checks the level too. Restore normal limits needs no password.
- **Calibration tab**: Read (live values, capacity A6, clock B1; read-only). Calibrate pack voltage, cell reference, charge/discharge current and zero current (Technician; refused when the meter value is far from the pack's reading or no current flows), capacity and SOC (A7), clock "Set to PC time" (B2), each with before → after. Control (Admin): MOSFETs, static balancing, LED, buzzer, sleep, clear history. BMS/pack SN write (Admin). History log read (A1, read-only) into a table and CSV in `Documents\Solis Storage Tools\history\`. Reads tested with `cargo run --example calibration -- COM7`; clock set and a no-change pack-voltage calibration tested on COM7 with `cargo run --example calibration_write`.
- **Low battery rescue** (Live tab, Technician): reads the lowest cell, pack voltage and the under-voltage groups (D3, D7, 31, 33, A0), shows old → new limits, saves a full copy of every setting (XML) and the old limits to `Documents\Solis Storage Toolsackups\<SN>_before_rescue_<date>.xml` and `<SN>_rescue_<date>.json`, then writes them lower in a safe order with read-back. A yellow banner stays (also after a reconnect) until **Restore normal limits**, which is greyed out until the pack is charged above its original recover voltages. With no backup (limits below normal, file gone) Restore writes safe defaults. Refuses below 2.15 V/cell. Preview read-only with `cargo run --example rescue_plan -- COM7`; the writes are not battery-tested yet.
- **Unlock battery (1 click)** (Live tab, no password, no confirm box): does the rescue above and then switches both MOSFETs on (CID2 0x9A/0x9B, info 0). One click, because the installer often has seconds. Not battery-tested yet.
- **Catch a dying pack** (top bar, Advanced; critical packs only): for a pack that switches itself off about 6 seconds after it is powered up. It opens the chosen port over and over (0.3 s wait for 0x42, 0.15 s between tries) and the moment a battery answers it lowers the under-voltage limits and switches both MOSFETs on, with no password and no confirm box: arming it is the consent. To fit the window it skips the slow full-settings XML copy (the rescue JSON backup is still written, and a retry keeps the first one). If the pack is still answering afterwards it stays connected and catching stops; if it switched off mid-write, catching simply waits for the next power-up. Stop with the Stop catching button, Connect or Disconnect. Not battery-tested yet.
- Tabs: Live, Settings, Calibration, Firmware update, Log. A "▼ More below" band shows while a tab has content below the bottom edge.
- Firmware update tab, **Update firmware** (2026-10-29, not battery-tested): the normal update of the connected pack. Sends the jump frame (`~25 ADR 46 FF … 50 00 <model chars 2-11>`) at the app's baud rate, stops on RTN 9 or another non-zero RTN. **The 1.70 app does not reply to the jump: it resets straight into the bootloader** (COM7, 2026-10-29), so no reply → it checks for the bootloader (0x61) and carries on only if it answers. Sends 140 × 0xFF, finds the bootloader, uploads (3 tries, no unstick). A pack already in the bootloader skips the jump.
- Firmware update tab, **Recovery** section (collapsed): **Automatic recovery** (below), plus a **bootloader console**: open the port at a baud rate, send any command + data (XOR added), presets (61, 62 length from the file, 63 block at an offset from the file, 64, 140 × FF), raw bytes, and a **sweep** (command range, optional data, skip known, 0x61 after each, Stop). Every reply is logged with its status.
- **Automatic recovery** (was the Recovery button / tab): pick a COM port and the .bin (plain or OTA: an OTA file is unwrapped after its two CRC-16/Modbus checks, otherwise refused; a green/red checklist shows every check), press Recovery. It finds the bootloader baud rate (57600, then 19200, then 9600), sends 0x62/0x63/0x64, and if the first block fails with status 2 it runs the "unstick" routine, then retries (3 tries).
- Builds to a 3.7 MB exe. The window opens. **It hasn't been tested on a battery yet**; the same flow in Python ([reference/bms_upgrade.py](../reference/bms_upgrade.py)) recovered the battery on 2026-10-29.

## The recovery story (why "unstick" exists)

- 2026-10-28: the bootloader answered 0x61/0x62 OK, but the first 0x63 block replied status 2 (flash write error), twice, and then the bootloader went silent.
- 2026-10-29: the board had been off overnight. Before it worked, it got handshakes at 57600, 19200 and 9600; then every command 0x00–0xFF (except the known ones) once with no data, each followed by a 0x61. All the unknown ones replied `AA 55 cc 01 05 xx` (status 5, unknown command). Then 0x61, 0x62 and the first 0x63 → **OK in 0.38 s**, and the full 324,604-byte upload finished with status 0.
- **We don't know which step fixed it** (power-off, wrong-baud junk, or a command). The app repeats the whole routine. The next time a pack fails this way, log after each step whether a 0x63 block writes, to find out.

## Protocol knowledge so far

- Bootloader binary frames, status codes, the jump frame, the model check and the flash pages: [reference/bms_pace_n32g455.md](reference/bms_pace_n32g455.md) ("Serial update protocol", "What the new bootloader must do", "Flash below the app").
- Bootloader on RS232 (COM7 here) at **57600 8N1**. The running app speaks the PACE `~` ASCII protocol (version 0x25, CID1 0x46) at 9600.
- **Unknown still**: the exact poll and settings commands for this pack, and how each XML field maps to the protocol.

## Decompiled PACE tools (local only, gitignored)

`reference/decompiled/` (re-run with `dotnet reference/ilspycmd/tools/net8.0/any/ilspycmd.dll -p -o <out> <exe>`):

| Folder | From | Use |
| --- | --- | --- |
| `PBmsLVTools/` (1.2 M lines) | `C:\PBmsLVTools\PBmsLVTools.exe` | **The main PACE tool.** Protocols in `PBmsLVTools.Protocols/` (e.g. `BS_PACE_232_LS_V10.cs`, `HS_PACE_232_BP_V24.cs`, `HS_PACE_232_BP_V27.cs`, `BS_PACE_RS485_LS_V13.cs`); settings XML in `PBmsLVTools.Model.Setting/ExportConfigFile.cs`, `BMSFormConfig1.cs`; `PBmsLVTools.Model/ConfigManager.cs`, `BMS.cs`, `PBmsLVTools.Abstract/CommunicationLink.cs` |
| `TLVLibrary/`, `TLVDisPlayControl/` | DLLs next to it | Helpers used by PBmsLVTools |
| `upg_V1.1.1/` | BMS Upgrade V1.1.1 | Firmware update; `FrmMain.cs` `Upgrade_Common` (line ~1261) |
| `40444/`, `pbms/` | `SoftWare/Default/*/FangDao.exe` | Small "FangDao" tools (anti-theft/password); probably not needed |

Hint: the protocol class names look like `<HS/BS>_PACE_<232/RS485>_<model>_V<version>`. Find the one PBmsLVTools picks for this pack (16S, 200 A, firmware P21887V400 1.70) first.

## Plan: work packages

**Superseded by [PLAN.md](PLAN.md) (2026-10-29).** Protocol research is done: [protocol/pace-serial-protocol.md](protocol/pace-serial-protocol.md), [protocol/settings-calibration-firmware.md](protocol/settings-calibration-firmware.md).

Do 1–3 (research) first; they don't depend on each other, so separate agents can run them in parallel. Each writes one doc in `docs/protocol/` and changes no code. 4 comes next; 5–7 can then run in parallel.

1. **Polling protocol** → `docs/protocol/polling.md`. Which protocol class fits this pack. Frame format (`~ VER ADR CID1 CID2 LENGTH INFO CHKSUM \r`, LENGTH checksum nibble, CHKSUM). Every read command it sends (analog values, alarms/status, version, SN, manufacturer info …), the request INFO and the reply layout byte by byte, with scaling and units. Multi-pack addressing.
2. **Settings protocol + XML** → `docs/protocol/settings.md`. The read and write commands for each settings group. The XML schema (`ExportConfigFile`, `FormCfg1/BMSFormConfig1` …): every element, which protocol field it maps to, scaling, limits (Min/Max*). How PbmsTools imports (does it write everything, in which order, does it need a password/unlock?).
3. **Normal firmware update + file checks** → `docs/protocol/firmware.md`. Confirm the jump frame and the model check against `upg_V1.1.1` and the notes, the OTA header layout (0x100 bytes: "BMS…", version …) and its 2-byte trailer (which CRC?), how a non-OTA file gets checked, the RTN codes, and what the tool does when the pack is already in the bootloader.
4. **App skeleton**: split `src/main.rs` into `serial_link.rs` (open/close, one shared port, a lock), `bootloader.rs` (current recovery code), `pace_protocol.rs` (frame build/parse, checksums, with unit tests from captured examples). UI with tabs: Live data, Settings, Firmware, Recovery, and a Connect bar (port, baud, address).
5. **Live data tab**: poll every second, cell grid (min/max highlighted), temperatures, pack values, alarms as readable text, versions/SN. A "Save log (CSV)" button.
6. **Settings tab**: read all, show grouped like PbmsTools, edit, write (with a confirm step and a read-back check), export/import XML in the PbmsTools format (round-trip the example file unchanged).
7. **Firmware tab**: pick a file → show the checks (model match against the pack, OTA/non-OTA, size, CRC) → update: jump frame (with the 140 × 0xFF flush), then the bootloader upload; if the pack is already in the bootloader, go straight to the upload. Recovery stays as its own tab.

After each package: `cargo build --release`, commit. Test against the real battery only with the owner's OK (see AGENTS.md). Reading is fine; writing needs a yes.

## Test battery

PACE 10 kWh, board SST22-1887-4.1, on COM7 (USB-RS232). Firmware 1.70 was re-flashed on 2026-10-29. Its settings export from before the brick is `docs/reference/settings-export-example.xml`; the owner will re-import it with PbmsTools (or this app, once package 6 is done).

## Releases and self-update

The app updates itself from GitHub releases (src/self_update.rs). To release:

1. Bump the version in Cargo.toml **and** tauri.conf.json, then `cargo build --release`.
2. Commit and push, then run `gh release create vX.Y.Z` with the exe uploaded as **SolisStorageTools.exe** (exact name) and the SOP PDF.

At start the app checks the latest release. If the release is newer it shows "Update now". The update downloads the new exe, renames the running one to `.exe.old`, puts the new one in its place, and restarts. The `.old` file is deleted at the next start. Because it's one portable exe replaced in place, a second copy is never installed. There is no MSI/installer on purpose.
