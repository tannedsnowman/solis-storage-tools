# PACE pack on CAN (from the owner's Hybrid inverter projects)

Researched 2026-10-29. Sources are under `C:\Users\PaulCarpenter\Desktop\` (`Hybrid`, `Hybrid-set01`, `PaceBmsBootloader`). **None of it has been tested from a PC against a PACE pack.**

## Which protocol the pack speaks

The PACE app has a table of selectable inverter protocols (in `P21887V400-52347-1.70.bin`, around file offset 315301–316329, 56-byte entries):

- PYLON, GROWATT, VICTRON, SCHNEIDER, LUXPOWER, SRD, SMA, GOODWE, STUDER, SOFAR, JINLANG, SENERGYINV, TBB_LITHIUM, Megarevo, Afore_V101, DeyeV330
- **SOLIS V1.5**, **SolisStorage**
- PACE_MODBUS

The CAN data the pack sends depends on which one is selected (settings 63/62 over RS232). The PC tool decodes the two we know: **Pylon 11-bit** and **SolisStorage 29-bit**.

Bitrate: **500 kbit/s** (the Hybrid inverters use it; S6 types 0x53/0x56 use 250k). Not traced inside the PACE app (init struct at 0x0801DA20).

## A. Pylon family, 11-bit, battery → inverter about every 1 s

Decoder: `Hybrid\CanComm.c:859-914`, bits in `Hybrid\Include\CanComm.h:53-138`. All fields LE16.

| ID | Content |
| --- | --- |
| 0x351 | Charge voltage limit (0.1 V), charge current limit (0.1 A), discharge current limit (0.1 A), discharge voltage limit (0.1 V) |
| 0x355 | SOC %, SOH % |
| 0x356 | Pack voltage (0.01 V), current (0.1 A, signed), temperature (0.1 °C) |
| 0x359 | Alarms0, alarms1, warnings0, warnings1 |
| 0x35C | Byte 0 request flags: bit 7 charge enable, bit 6 discharge enable, bit 5 force charge 1, bit 4 force charge 2, bit 3 full charge |
| 0x35E / 0x370 | Manufacturer name, ASCII |
| 0x35F | Version / capacity |

**Alarm bits** (alarms0 and warnings0 use the same bits):

- Byte 0, bits 0–7: general, high voltage, low voltage, high temperature, low temperature, high charge temperature, low charge temperature, high discharge current.
- Byte 1: bit 0 high charge current, bit 3 BMS internal, bit 4 cell imbalance.

**Keepalive**: the inverter sends 0x305 (8 × 0x00) every 1 s. Some batteries go quiet without it.

**Limits**: no per-cell data, no SN, no multi-pack addressing.

## B. SolisStorage, 29-bit (J1939 style)

Sources: `Hybrid-set01\docs\requiredUpdates\battery_can_protocols.md:35-88` and `Hybrid-set01\docs\requiredUpdates\evidence\solisstorage_can_signals.md`. All fields LE.

**ID layout**: `0x18 | PGN<<16 | cluster (bits 15-10) | pack (bits 9-4) | source (bits 3-0)`. The pack and cluster fields give multi-pack addressing. The captures address cell frames in two different ways, so the decoder accepts both.

| PGN | Content |
| --- | --- |
| 0x03 / 0x22 | Charge voltage limit, charge current limit, discharge voltage limit, discharge current limit (0.1 V / 0.1 A) |
| 0x04 | SOC u8, SOH u8, voltage u16 (0.1 V), current i32 (0.1 A) |
| 0x23 | Same as 0x04 but current is i16 |
| 0x05 / 0x24 | Flags: force charge, charge forbidden, discharge forbidden, full charge, full discharge |
| 0x06 / 0x27 | Energy u32 (0.1 kWh), cycles |
| 0x25 | Min/max cell voltage (mV) and their positions |
| 0x26 | Min/max cell temperature (0.1 °C) and their positions |
| 0x0B / 0x40 | Fault words, L1/L2/L3 bit maps |
| 0x30, 0x33–0x35 | SW / HW version, ASCII |
| 0x3C–0x3F | Serial number, 30 ASCII bytes |
| **0x69** | Cell voltages: start index u16 (from 1), then 3 × u16 mV |
| **0x6A** | Cell temperatures: start index u16, then 3 × u16 (0.1 °C) |

The inverter → battery frames (these keep the pack talking):

| ID | Content | Period |
| --- | --- | --- |
| 0x18A00001 | Heartbeat reply, DLC 0 | At most every 0.9 s |
| 0x18A50001 | RTC: YY−2000 M D h m s | Every 10 s |
| 0x18B00001 | Status: byte 2 bit 0 = inverter on | Every 1.1 s |
| 0x18A30001 | One-shot command, acknowledged by PGN 0x0F | On demand |

**There are no settings or calibration writes over CAN.** Settings go over RS232/RS485 only.

## C. Firmware update over CAN ("Protocol A")

Sources:

- Description: `Hybrid\docs\roadmap\later\reference\requiredUpdates\m3173_s6_solisstorage.md:161-221`
- Sender to port: `Hybrid\BatteryImageSend.c`
- Receiver: `PaceBmsBootloader\src\can.c`

Frame format: 29-bit IDs, DLC 8, little-endian. Status is in data byte 0 of each reply.

| Step | PC sends | Pack replies (OK value) | Timeout × tries |
| --- | --- | --- | --- |
| Start | 0x4610: length LE32, package value (OTA header offset 0x0F) | 0x4620: 0xA1 | 3 s × 10 |
| Each 128-byte block | 0x4630 block number LE16 (from 1); then ceil(n/8) × 0x4650 with 8 bytes each; then 0x4670: CRC16 + length | 0x4680: 0xA2 (anything else = resend, 3×) | 5 s × 5 |
| Query | 0x4690: package value (OTA header offset 0x0C) | 0x46A0: 0xA3 | 3 s × 20 |
| Finish | 0x46B0, zeros | 0x46C0: 0x0A / 0x0B | 3 s × 10 |
| Activate | Wait 5 s, then 0x46D0 | 0x46E0: 0x0C = busy (retry every 5 s, up to 360 times); 0x0D / 0x10 = done | |

- **CRC**: CRC-16/Modbus (init 0xFFFF, poly 0xA001) over the block number (LE16) + the block data.
- **Overall limit**: 30 minutes.
- **What gets sent**: the raw app image, i.e. the OTA file minus its 0x100-byte header and 2-byte trailer, which is the same bytes as the non-OTA .bin.
- **Unknown**:
  - The meaning of OTA header bytes 0x0C and 0x0F; read them from the OTA file.
  - Whether the PACE app itself (it handles 0x4610…0x46D0, code around 0x08041ADC and 0x08044F04) gives the same status codes.
  - Where the app stores the image before the switch.
  - **A CAN capture of a real update is needed** before we trust this path.

## PC side

No USB-CAN adapter or PC-side CAN code exists in these projects yet; the serial tools are the only PC tools so far.

## D. Does the PACE pack accept any wake / settings / protection command over CAN?

Traced 2026-12-01 from `Downloads/P21887V400-52347-1.70.bin` (app base 0x08005000), disassembled with capstone.

**Answer: no.** The app's CAN receive dispatcher (two near-identical copies at 0x080419d0 / 0x08044e.., one per channel) tests the received ID (`[frame+4]`, with `[frame+8]` = IDE type == 4) against **only the firmware-update IDs**:

`0x4610, 0x4630, 0x4650, 0x4670, 0x4690, 0x46B0, 0x46D0`

Nothing else is matched. There is **no CAN ID for**:
- changing settings / reconnect / shutdown / under-voltage limits,
- disabling or clearing protection,
- an explicit "wake" command.

So a wake or protection change over CAN is **not possible through the stock PACE firmware**. Those writes exist only over RS232/RS485 (the `~` text protocol — this is what `PaceBmsRepair` already drives, and the low-voltage rescue uses it).

### What this means for a "wake a dead battery" feature

A pack that is truly asleep or sitting in under-voltage protection has its MOSFET open and is **not transmitting or listening on CAN** — there is nothing on the bus to command. Waking it is electrical, not a message:

- **Hybrid HMI already does this.** `stStyEApp.u16Wakeup` forces `request->chargeCurrentMax_0A1` up to `BAT_IWAKEUP` (625 = 62.5 A) in `energy/BatteryState.c:755`, applying a small charge so the BMS sees voltage/current and closes its MOSFET. Trigger path: `u8PressDownWakeup` + long CAN fail + no DC volts (`AppInit.c:249`, `DspData.c:1425`).
- The new firmware's "Manual/Auto BAT Wakeup" (regs 43348/43349/43376, wakeup voltage + duration) is the configurable version of the same electrical nudge, already stubbed in `settings/SettingValues.c:49` and `menu/ProfessionalScreens.c:567`.

**Conclusion:** implement wake-up as the charge-current nudge (extend the existing Hybrid feature), not as a CAN command. To change PACE reconnect/shutdown/protection values, use RS232/RS485 via PaceBmsRepair, not CAN.

### D.1 Full RX trace (2026-12-01, raises confidence to high)

Earlier I only found the update dispatcher. Full path now traced:

- CAN1_RX0 ISR = vector irq20 = `0x0804ac14` → calls `0x0800a458`.
- `0x0800a458` reads the frame (CAN_Receive) then calls the **selected inverter protocol's** RX handler via a function pointer at `protocolTable[sel] + 0x30`.
- Protocol table at **0x08051fa4**, 19 entries × 0x38 bytes (PYLON=0 … SOLIS_V1.5=16, SolisStorage=17, PACE_MODBUS=18).
- **Only entries 17 and 18 have a non-null `+0x30` handler** (0x08044daa, 0x080419d0). Entries 0–16, including SOLIS V1.5, are null → those protocols act on **no** received CAN frame (TX-only broadcast).
- **SolisStorage handler 0x08044daa** matches exactly: `0x305` (keepalive timeout reset), `0x307` (handshake: data bytes must spell "GINLONG"), and update IDs `0x4610/0x4630/0x4650/0x4670/0x4690/0x46B0/0x46D0`. Nothing else.
- **PACE_MODBUS handler 0x080419d0**: update IDs only.

**Conclusion (high confidence): there is no CAN frame that writes any setting, protection limit, reconnect/shutdown value, or an unlock/wake.** Those are RS232/RS485 `~`-protocol only. A hard-locked pack must be recovered on serial.
