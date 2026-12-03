# Agent instructions: Solis Storage Tools (Tauri app)

A small Windows tool for PACE 16S BMS packs (board SST22-1887 / P16S200A, Nations N32G455). It talks RS232 (USB-serial) to the battery to: poll live data, read/write/import/export settings, update the firmware, and recover a bricked pack through the PACE bootloader. Start with [docs/HANDOFF.md](docs/HANDOFF.md).

## Replies: as few words as possible

Short, clear, simple replies. A few lines at most. Details go in files, not chat.

## Names must say exactly what they are

Whole words (`batteryVoltage`, not `batV`). Functions start with a verb and say what they do. Booleans read as yes/no questions (`isBootloaderActive`). Units in the name when there is one (`cellVoltage_mV`). Protocol terms are fine: BMS, SOC, SOH, CRC, RS232, RS485, CAN, CID, INFO, RTN.

## Battery safety: ask before writing to a battery

- Reading (polling, reading settings, the bootloader handshake 0x61) is fine.
- **Ask the owner, and say which battery is connected, before anything that writes:** settings writes, firmware updates, the recovery routine, the bootloader "jump" frame, or any unknown command.
- There is no debugger access on this board (SWD pads not found). The PACE bootloader at 0x08000000–0x08004FFF is the only way back. Never send anything that could erase it.
- Use only the non-OTA app `.bin` over RS232 (it starts with the vector table). The OTA file has a 0x100-byte header and a 2-byte trailer.

## Code

- Rust + Tauri 2, no Node build step: the UI is plain HTML/JS in `ui/` using `window.__TAURI__`. Build with `cargo build --release`; the exe is `target/release/solis-storage-tools.exe`.
- Keep the exe small (no big crates without a reason). Serial I/O runs on blocking threads (`spawn_blocking`); the UI hears about progress through events (`log`, `progress`).
- The protocol code goes in its own modules (no Tauri types in them), so it can be tested without the UI.
- `reference/decompiled/` is the decompiled PACE tools (gitignored, local only). Read it for the protocol; don't copy large chunks of it.
