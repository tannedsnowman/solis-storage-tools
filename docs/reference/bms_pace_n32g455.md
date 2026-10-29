# PACE BMS board (SST22-1939-4.0): pin map for a new bootloader

Traced 2026-10-28 from `Downloads/P21887V400-52347-1.70.bin` (P16S200A). The P21939 file (P16S100A) has the same vector table and RAM size; its pins haven't been checked yet.

## Chip and memory

- **Nations N32G455**, LQFP100, Cortex-M4F. 512 KB flash, 144 KB RAM. Peripherals use the STM32F103 map (GPIOA 0x40010800, AFIO 0x40010000, FLASH 0x40022000).
- **The app starts at 0x08005000.** Below it is the existing bootloader, **20 KB at 0x08000000–0x08004FFF**. We don't have a copy; read it with the J-Link (device CORTEX-M4) once the battery has power.
- Initial SP 0x20021508. The app is about 317 KB (0x08005000–0x080543FC).
- `10kwh（OTA）…bin` = the same app plus a 0x100-byte header ("BMS…", version "1.7") and a 2-byte trailer (probably CRC-16), i.e. the same package shape as the Solis packages.
- `SeIbuV13.93…bin` is **not** for this board (different chip, needs about 267 KB RAM).

## UARTs (all start at 9600 baud)

The modes are N32 StdPeriph values: 0x18 = AF push-pull (TX), 0x04 = floating input (RX), 0x48 = pull-up input.

| Peripheral | TX | RX | Remap | Notes |
| --- | --- | --- | --- | --- |
| USART1 0x40013800 | PA9 | PA10 | none | |
| USART2 0x40004400 | PD5 | PD6 | 0x00140030 | init sets **PB4** high (BSRR): likely RS485 direction |
| USART3 0x40004800 | PD8 | PD9 | full remap | |
| UART4 0x40004C00 | PC10 | PC11 | 0x40380200 (to confirm) | |
| UART6 0x40015000 | PC0 | PC1 | | init sets **PB5** high: likely RS485 direction |
| UART7 0x40015400 | PC4 | PC5 | | |

Receive handlers (traced 2026-10-28; the vector table gives the IRQs):
- **USART1** (PA9/PA10): frames starting **0xEA** (ending 0xED, the PACE "Trans" format the upgrade tool builds for type T). It looks like an internal or module link (WiFi/BT/display?), **not** the RS232 port. Handler 0x0804A942 → 0x0804B676 / 0x080269F2.
- **USART2** (PD5/PD6, DE PB4): PACE `~` text protocol, with a direction pin → **RS485**. Handler → 0x0802B554.
- **UART4** (PC10/PC11): PACE `~` text protocol, no direction pin → **probably RS232**. Handler → 0x08048264.
- USART3, UART6 (DE PB5) and UART7: not checked yet. UART6 is probably the second RS485 port.

Still to confirm: which of these is the RS232 port and which are the RS485 ports, and the direction-pin polarity. The updater exe, or the existing bootloader, answers that.

## CAN

- CAN1 0x40006400, **RX PB8** (pull-up input), **TX PB9** (remap 0x001D4000 = CAN1 remap 2).

## Other pins (from the board init)

- Inputs: PE0, PE1, PE2, PD3, PD7, PA11, PA15, PE11, PA5.
- Analog: PA3, PA4.
- Outputs: PE9, PE10, PE12.
- PA7 AF push-pull (SPI1 MOSI? set up in a separate function at 0x08038F7E).
- The JTAG pins are freed by remap 8 (PA15 is used as an input), so SWD only.

## Serial update protocol (from PACE "BMS Upgrade V1.1.1", decompiled 2026-10-28)

Source: `C:\PBmsLVTools\SoftWare\Default\BMS Upgrade V1.1.1\BMS Upgrade V1.1.1.exe` (.NET, decompiled with ILSpy into the scratchpad `ilspy/src_upg_V1.1.1`; the upgrade is in `FrmMain.Upgrade_Common`). The same tool is used on RS232 and RS485. The file name picks the path; our files start with "P", so they use type P.

**The whole .bin file is sent as is.** The P21887 file starts with the vector table, so file offset 0 = flash 0x08005000.

### Step 1: "jump" (handled by the running app, PACE text protocol)

At the selected baud rate (default 9600), 8N1:

`~` `25` `AA` `46` `FF` `LLLL` `50` `OO` `NN…NN` `CCCC` `\r`

- `AA` = address as 2 ASCII hex digits (the address chosen in the tool).
- `LLLL` = PACE length field for an INFO length of 24 ASCII characters.
- INFO: `50` (type P; `51` for R), `OO` = 2 hex digits of option bits (1 = capacity, 2 = NTC, 4 = restore defaults, 8 = default protocol; normally 00), then characters 2–11 of the file name as 20 hex digits (e.g. "21887V400-" for P21887V400-52347-1.70). **This is the model check.**
- `CCCC` = PACE checksum: sum of the ASCII bytes between `~` and the checksum, two's complement, 4 hex digits.
- Reply: a `~…\r` frame; the RTN is ASCII hex at bytes 7–8. RTN 9 = wrong file for this battery, and the tool stops.
- Then the tool sends **140 × 0xFF** (sync/flush) and switches to the binary protocol.

### Step 2: bootloader binary frames

Frame: `AA 55 CMD LEN DATA[LEN] XOR`, where XOR is the XOR of every byte before it (including AA 55). The battery's reply has the same shape, with the same CMD.

| CMD | Data from the PC | Meaning | Reply wait / retries |
| --- | --- | --- | --- |
| 0x61 | none | Handshake | 5 s. If there's no answer, retry at 57600, then 19200, then 9600 |
| 0x62 | file length, 4 bytes big-endian | Length | 5 s, 3 tries |
| 0x63 | file offset, 4 bytes BE, + up to 128 data bytes | Data; the last block is short | **15 s for the first block** (erase time), then 20 s; 2 tries |
| 0x64 | none | Finish (also sent to abort) | 5 s, 3 tries |
| 0x66 / 0x67 / 0x68 | 1 byte / none / none | Parallel-pack forwarding and progress (RS485 master to slaves); optional | |

**Reply status** = the last data byte (no data = OK): 0 OK, 1 checksum error, 2 flash write error, 3 flash address error, 4 upgrade failed, 8 parallel address conflict, 9 bin file error.

The PC waits at least 5 ms between data frames. 128-byte blocks at 9600 baud take about 5–6 min for 317 KB.

### What the new bootloader must do

1. **Stay in the bootloader when the app asks.** Traced in the 1.70 app: the jump handler is at 0x0801B28C (INFO byte 0x50).
    - It compares the 10 file-name characters with the model string at **0x08011000** in the app ("21887V400"; zero bytes are skipped). A mismatch returns RTN 9.
    - It erases page **0x08003800** and saves a calibration/settings block there (magic 0x9876 at 0x08003804; the floats at 0x2000FFC4/0x2000FFBC, …).
    - It erases page **0x08002800** and writes the word **0x0000AAA0** at **0x08002804** (0x0000AAAA for type R with a longer INFO). This is the "upgrade requested" flag.
    - Then it switches the outputs off and does a system reset (0x08025ED0).
    - So the PACE bootloader area holds data pages too: 0x08002800 (flag), 0x08003800 (saved calibration) and 0x08004800 (another command erases it). PACE's code is probably below 0x08002800 (10 KB); **not confirmed until the bootloader is read off a board.**
    - A new bootloader must keep these pages and their meaning: start the update when 0x08002804 = 0xAAA0/0xAAAA, clear it when done, and never erase 0x08003800/0x08004800. It must fit in 0x08000000–0x080027FF, or move the data pages and lose compatibility with the 1.70 app.
    - Also listen for `AA 55 61` for about 1 s after every reset, so a bricked board still recovers.
2. Listen on **all** the ports at once: RS232, both RS485 ports and CAN1, at 9600 and also 19200/57600. Answer on whichever port the handshake arrived on.
3. On 0x62, check that the length fits 0x08005000–0x0807FFFF, then erase. On 0x63, write at 0x08005000 + offset. On 0x64, check the vector table (SP in RAM, reset vector in the app area), clear the flag and jump.
4. CAN: same flow using our CAN protocol (0x4610…0x46E0, see m3173_s6_solisstorage.md, Protocol A).
5. Code fits in 0x08000000–0x080027FF (10 KB) next to the PACE data pages, so the existing apps run unchanged.

## Flash below the app (from the 1.70 app's own reads)

| Page (2 KB) | Use |
| --- | --- |
| 0x08000000–0x080027FF | PACE bootloader code (10 KB, inferred) |
| 0x08002800 | Upgrade flag word at +4 (0xAAA0 / 0xAAAA) |
| 0x08003000 | Main parameter block (about 60 fields at +0x04…+0xA0) |
| 0x08003800 | Calibration block (magic 0x9876 at +4) |
| 0x08004000 | Data (fields at +0x12…) |
| 0x08004800 | Data (+4 used; erased by command 2) |

**Unlocking read protection mass-erases all of these** (they can't be read out first). The battery then loses its parameters and calibration. Before unlocking a working battery, export everything PbmsTools can read (parameters, calibration if shown, SN). The bricked battery will need defaults and recalibration.

## CAN update is already in the app

The 1.70 app uses the Protocol A IDs 0x4610…0x46D0 (code around 0x08041ADC and 0x08044F04). So the app takes the image over CAN itself, and probably forwards it to parallel packs. Still to trace: where it stores the image (only about 190 KB of internal flash is free and the image is 317 KB, so maybe external flash or straight into the app area through the bootloader), the CAN bit rate (init struct at 0x0801DA20) and the handover.

## Still needed for our bootloader

1. **Recovery tool.** A way to unlock (RDP off = mass erase) and program the N32G455: an SWD probe that supports it (newer J-Link or a Nations-supported probe, not our clone V6.20b), or the N32 ROM bootloader (BOOT0 high, USART1 PA9/PA10). Board access to SWDIO/SWCLK/NRST/BOOT0.
2. **A working battery** of the same model to export parameters/calibration from, and for testing.
3. **Trace still to do in the 1.70 app:**
   - Which UART is the RS232 port and which are the RS485 ports, and the direction-pin polarity.
   - Clock set-up (8 MHz crystal on the board; PLL value).
   - The CAN bit rate, the CAN update flow (where the image goes) and its handover to the bootloader.
   - What the app expects in 0x08003000/0x08004000 when the pages are blank (does it load defaults?).
4. **Owner decisions:**
   - Read protection on again after flashing? The bootloader works either way; SWD reads are blocked.
   - Write-protect the bootloader pages (option bytes).
   - Same 10 KB slot and data pages (the 1.70 apps keep working) — recommended.

## Tools

The scripts are in the session scratchpad (`bms/dis.py`, `gpio.py`, `ctx.py`), base 0x08005000. GPIO_Init = 0x080387BC, pin remap = 0x08038882.
