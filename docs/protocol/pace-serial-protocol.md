# PACE serial protocol (RS232 + RS485), as PBmsLVTools uses it

Researched 2026-10-29 from the decompiled PBmsLVTools (`reference/decompiled/PBmsLVTools/`, paths below are relative to it). **None of this is tested on our pack yet.** Step 0 of [../PLAN.md](../PLAN.md) does that with read-only commands.

## 1. Frame (same on RS232 and RS485)

Built by `GenCommand` (`PBmsLVTools.Abstract/CommunicationLink.cs:1359-1389`):

`~` `25` `ADR` `46` `CID2` `LENGTH` `INFO` `CHKSUM` `\r`. Every field is ASCII hex, upper case.

- **VER** is always 0x25 and **CID1** is always 0x46.
- **LENGTH** (line 708) is 4 hex chars:
  - LENID = the number of ASCII INFO characters (2 × bytes), 12 bits.
  - The top nibble is a checksum of LENID: `(~((n0+n1+n2) % 16) + 1) & 0xF`.
  - An empty INFO gives `0000`.
- **CHKSUM** (line 718): sum every ASCII byte after `~` up to the end of INFO, take it mod 65536, then invert and add 1. Sent as 4 hex chars.
- **Reply**: ADR at char 3, RTN at char 7, LENGTH at char 9, INFO from char 13.
- **RTN codes**:
  - 0 OK
  - 1 version error
  - 2 CHKSUM error
  - 3 LENGTH-checksum error
  - 4 invalid CID2
  - 5 format error
  - 6 invalid data
  - 9 write error / wrong model
  - 0x90 address error
  - 0x91 comms error
- **Port settings**: 8N1, default 9600 baud. The tool offers 1200–115200.

## 2. Protocol detection (binary handshake)

PbmsTools does not let the user pick the protocol class. It works it out on connect (`PBmsLVTools.Service/HandshakeManager.cs:136-391`):

- **Request** (binary, not `~`): `46 23 07 ADR 00 CRC8 65`. Up to 7 tries, 500 ms timeout each. The CRC8 table is in `Common/SerialHelper.cs:228`.
- **Reply**: `46 23 LEN ADR 01 n` followed by n entries, then `CRC8 65`.
  - Each entry is `link u8` (0 = RS232, 1 = RS485), `serial u16 LE`, `version u8`, `custom u16 LE`.
- Then a challenge: command 0x02 with 6 random bytes, reply 0x03. The expected answer is computed in `BuildExpectedEncryption` (lines 285-331).
- Likely classes for our pack:
  - RS232: `HS_PACE_232_BP_V24/V25/V27` (serial 1, version 0x24/0x25/0x27), or an OEM `OT057/OT062/OT102` class.
  - RS485: `BS_PACE_RS485_LS_V13` (serial 7, version 19).
- Our settings export has FormCfg3 and 13-byte-style fields, which points at the **OT057 family**. That family uses 13-byte INFO for the voltage groups instead of 8. **Confirmed 2026-10-29**: the test pack answers serial 0x52, version 0x17 (`OT057_HL_UART_HS001_V17`) and D1–D7 are 13 bytes. Raw replies: `tests/fixtures/`.

## 3. Live-data reads

| CID2 | INFO | Reply |
| --- | --- | --- |
| 0x42 analog | `[pack]` (01, or FF = all) | See the layout below |
| 0x44 alarms | `[pack]` | See the alarm bits below |
| 0x90 | none | Pack count (RS232 only) |
| 0xC1 | none | Software version, 20 ASCII chars |
| 0xC6 | none | PACE software version + hardware version (last 10 chars) |
| 0xC2 | none | BMS SN (20 chars), then the pack SN |
| 0xA6 | none | Capacity: remaining / full / design, 3 × u16 ×10 mAh |
| 0xB1 | none | RTC: YY MM DD hh mm ss |

**0x42 layout** (`PBmsLVTools.Interface/PACKAnalog.cs:17-131`, big-endian). After 2 bytes (INFOFLAG, pack), the fields are:

1. Cell count, then N × u16 cell voltage in mV.
2. Temperature count, then N × u16. °C = (raw − 2730) / 10. The last two temperatures are the MOSFET and ambient.
3. Current: s16, units of 10 mA.
4. Pack voltage: u16 in mV.
5. Remaining capacity: u16 ×10 mAh.
6. One user-defined byte (skip it).
7. Full capacity: u16 ×10.
8. Cycles: u16.
9. Design capacity: u16 ×10.
10. SOC: u8.
11. Optional: total charge/discharge (u32), SOH (u8), and more.

The tool rejects the reply if the sum of the cells is more than 20% away from the pack voltage. RS485 LS_V13 uses a longer 0x42 reply (`SumPackAnalog`, `BS_PACE_RS485_LS_V13.cs:2328-2436`).

**0x44 alarm bits** (`PBmsLVTools.Interface/PACKAlarms.cs:38-203`, text in `_232Protocol/HS_PACE_232_BP_V25.cs:37-250`). After the 2-byte header come the per-cell bytes, the per-temperature bytes, and then the flag bytes below. For the per-item bytes: 0 = normal, 1 = low, 2 = high.

| Byte | Bits |
| --- | --- |
| Prot1, bits 7..0 | charger over-voltage, short circuit, discharge over-current, charge over-current, pack under-voltage, pack over-voltage, cell under-voltage, cell over-voltage |
| Prot2, bits 7..0 | fully charged, ambient under-temperature, ambient over-temperature, MOSFET over-temperature, discharge under-temperature, charge under-temperature, discharge over-temperature, charge over-temperature |
| Instr | bit 0 current limit, bit 1 charge MOSFET, bit 2 discharge MOSFET, bit 5 AC in, bit 7 heater |
| Err | bit 0 charge MOSFET, bit 1 discharge MOSFET, bit 2 NTC, bit 4 cell, bit 5 sampling, bit 6 CCB, bit 7 heater |
| Err2 | bit 0 total voltage, bit 1 temperature difference, bit 2 sense resistor, bit 6 system lock |
| Warn1, Warn2 | Same pattern as the protection bytes; Warn2 bit 7 = SOC low |

**Polling in PbmsTools.** Each round sends 0x90, 0x42, 0x44, 0xC1, 0xC2 back-to-back with a 20 ms gap. That is 3 retries, 250 ms apart, with a 3 s timeout. The poll interval is not settable in its UI.

## 4. RS232 vs RS485

- **Same frame and command codes on both.**
- **RS232**: ADR stays fixed. In a parallel stack the pack is picked by the INFO byte, and 0x90 gives the pack count.
- **RS485**: each pack has its own ADR (start address + index, default 1; the tool allows 0–253 and FF).
  - There is no 0x90.
  - The tool does not scan for addresses; the user enters a start address and a pack count.
  - It polls the packs round-robin.
  - INFO FF = all packs in one reply: the count is in byte 1, then one block per pack (16 at most).
- **Half-duplex RS485**: a USB adapter may echo our own bytes back, so throw away the echo.
- **Modbus RTU**: the `Modbus_BMS_V13` map uses FC03/FC16.
  - Registers 0–36: current, voltage, SOC, SOH, capacities, cycles, warnings/protections/status, cells at 15–30, temperatures at 31–36.
  - Registers 60–112: parameters. Registers 150–179: version and SN.
  - **Unknown** whether P21887 answers Modbus at all.

## 5. Passwords in PbmsTools

- The check is **local UI only**. The BMS is never sent a password; settings and calibration frames go out plainly (`MainViewModel.cs:1505-1545`).
- The stored passwords are "encrypted" with a +3 / +1 character shift (`Common/StrEncrypt.cs`). Defaults (`Model/CommunicationConfig.cs:26-30`):

| Password | Role |
| --- | --- |
| 123456 | Operator |
| 888888 | Administrator |
| pace123 | Special TLV features |

- So our app's password is only a guard against mistakes, not security. The pack itself accepts every write.
