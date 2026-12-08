# SOP: Solis Storage Tools — connect, wake a flat pack, update firmware

For the engineer at the battery. PACE 16S packs (board SST22-1887 / P16S200A) over USB-RS232.

Screenshots show example data; your pack's numbers will differ. Some were taken before the access levels changed, so they may show tabs that are now hidden until you unlock.

**What you see depends on the padlock**

- **Locked** (no password): Live and Log tabs, and the **Wake up battery** button. This is what end customers get.
- **Technician**: adds the **Firmware update** tab (update and automatic recovery).
- **Admin**: adds the **Settings** and **Calibration** tabs, **Low battery rescue**, and the bootloader console.

Anything above your level is hidden, not greyed out.

---

## 0. Before you start

| | |
| --- | --- |
| Kit | Laptop (Windows), USB-to-RS232 cable, the RJ45/RS232 lead for the pack's **RS232** port |
| App | `solis-storage-tools.exe` — one file, no install |
| Passwords | Technician `123456` · Admin `888888` (change them on site) |
| Files written | `Documents\Solis Storage Tools\` (CSV logs, `backups\`, `history\`) |

**Safety rules**

- Reading is always safe: connect, poll, read settings, read history.
- Anything that **writes** (settings, wake-up, firmware) — be sure you are on the right battery. The app shows the model and SN in the top bar; check it matches the pack in front of you.
- During a firmware update, **do not** unplug the cable or power down the pack.

---

## 1. Start the app and connect

1. Plug the RS232 cable into the pack, then into the laptop.
2. Open `solis-storage-tools.exe`.
3. Press **Connect**. It tries every COM port at once, read-only.

![Connect: the app scans every COM port](images/01-connect.png)

Each port reports back. The port that answers shows the model, cell count and pack voltage.

When it connects, the chip turns green: **port · baud · RS232 · App running**, with the model and SN beside it.

- Nothing found? Check the cable, then open **Advanced** and pick the port and baud by hand (app = 9600).
- Chip is **orange "In bootloader"**? The pack has no working firmware. Go to [section 5](#5-if-the-update-fails).

---

## 2. Read the pack (Live tab)

![Live tab: tiles, cells, temperatures, alarms, chart](images/02-live.png)

What to look at:

- **Tiles** — SOC, pack voltage, current (+ charging / − discharging), power, capacity, SOH, cycles.
- **Status bar** — Charge MOSFET and Discharge MOSFET must be **on** for the pack to work. Orange = off.
- **Cells** — blue border = lowest, red border = highest, "spread" tells you how unbalanced the pack is.
- **Alarms** — anything active, with the time it started.
- **Record CSV** — logs every poll to `Documents\Solis Storage Tools\` for sending back to the office.

No unlock is needed for any of this.

---

## 3. One-tap wake-up (flat pack)

**Use when:** the pack is flat, has shut its output off, and the inverter cannot see it. The cells must still be above **2.15 V** — below that the app refuses, and the pack must go back to the factory.

**One tap:** Live tab → **Wake up battery** (the orange button, top right). It works while locked.

No password, no confirm box — one press, because on site you often have only seconds. It:

1. Saves the pack's present settings and limits to `Documents\Solis Storage Tools\backups\`.
2. Lowers the under-voltage protect and recover limits to just below the voltage the pack reads now.
3. Switches both MOSFETs back on, with read-back on every write.

![After one tap: rescue banner, MOSFETs on](images/03-one-tap-wake.png)

**After the tap**

- The yellow banner stays until the limits are put back. It survives closing the app and reconnecting.
- **Start charging now.** The pack is running on lowered protection.
- When it is charged (the banner says the target: lowest cell and pack voltage), press **Restore normal limits**. It is greyed out until the pack is charged enough. No password is needed.
- Do not leave site with the banner showing and the pack uncharged.

**Pack switches itself off a few seconds after power-up?** Open **Advanced** → **Catch a dying pack**, pick the port, press it. It keeps re-opening the port and does the wake-up the instant the pack answers. Press **Stop catching** when it stays awake.

---

## 4. Update the firmware

### 4.1 Unlock as Technician

Click the **padlock** (top right) → type the Technician password (or Admin) → **Unlock**. The padlock turns orange and shows the level, and the **Firmware update** tab appears. It locks itself again after 30 minutes idle.

![Unlock dialog](images/04-unlock-admin.png)

### 4.2 Pick the file and read the checks

Go to **Firmware update** → **App file (.bin)** → choose the file.

The file name must carry the PACE model code (like `P21887V400-52488`) — that is how the app checks the file belongs to this pack. OTA files are unwrapped automatically; plain `.bin` files are sent as they are.

![Firmware checks: all green, ready to update](images/05-firmware-checks.png)

**Every line must be green.** One red line and the file will not be sent:

| Check | What it means |
| --- | --- |
| File type | OTA header and trailer CRCs passed, or a plain image |
| Vector table | Real firmware: stack in RAM, reset address in the app area |
| Size | Fits the flash, multiple of 4 |
| Content | Not blank |
| Version | Header version matches the file name |
| Model | File's model code matches the connected pack |

### 4.3 Run it

1. Check the **Update** panel names the battery in front of you.
2. Press **Update firmware** and confirm the question.
3. Leave it alone. Keep the cable in and the pack powered.

What you will see in the log: the app asks the pack to restart into the bootloader → no reply is normal (the 1.70 app resets without answering) → the bootloader answers at 57600 → blocks are sent, progress bar fills → **DONE**.

![Firmware update finished: DONE in the log](images/06-firmware-done.png)

4. Press **Disconnect**, then **Connect**, and read the version in the top bar to confirm.

Takes roughly 1–2 minutes for a ~320 kB file.

---

## 5. If the update fails

| Log says | What to do |
| --- | --- |
| "this file is for another model (RTN 9)" | Wrong file. Nothing was changed. Get the right one. |
| "no bootloader after the jump" | The old firmware is still running, nothing was changed. Check the cable and try again. |
| "the upload did not finish" | The pack is waiting in the bootloader. Do **not** power it off and walk away — do the recovery below. |

**Recovery (pack stuck in the bootloader)**

1. Firmware update tab → open **Recovery (pack stuck in the bootloader)**.
2. Pick the COM port, keep the same file selected.
3. Press **Automatic recovery**. It finds the bootloader (57600 / 19200 / 9600), uploads, and retries three times with an "unstick" routine in between.
4. Still failing? Power the pack off, leave it off for a few minutes, power up and run Recovery again — that is what fixed it last time.

The bootloader cannot be erased by this tool, so a pack is always recoverable over RS232.

---

## 6. Set SOC from voltage (Admin)

**Use when:** the pack was charged or discharged around its shunt (e.g. straight onto the cells), so the SOC it shows is wrong.

1. Let the pack rest **30+ minutes** with no current flowing.
2. Unlock as Admin → **Calibration** tab → **Read**.
3. "SOC from voltage" shows an estimate from the average cell voltage.
4. Press **Use this SOC** (fills the SOC box), then **Set SOC** to write it.

Accurate only near full (≥ 3.40 V/cell) or near empty. Between 20 and 90 % it is a rough guess — best done after a full charge.

---

## 7. Quick reference

| Task | Where | Unlock needed |
| --- | --- | --- |
| Connect, live data, CSV | Top bar, Live | None |
| One-tap wake-up | Live → Wake up battery | None |
| Restore normal limits | Yellow banner | None |
| Firmware update, automatic recovery | Firmware update (tab hidden until unlocked) | Technician |
| Settings, calibration, SOC from voltage, rescue, serial numbers, bootloader console | Settings, Calibration (tabs hidden until unlocked) | Admin |

---

## Status (2026-12-03)

Connecting, live data, settings and calibration reads, and single settings/calibration writes have been tested on a real pack (COM7).
The **one-tap wake-up**, **Catch a dying pack** and **firmware update** paths have been built and bench-checked but **not yet run on a battery** — the first field use should be supervised, with the log saved. See [HANDOFF.md](HANDOFF.md).
