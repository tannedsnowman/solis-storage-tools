"""PACE BMS repair: re-flash the app through the PACE bootloader (RS232).

Frames: AA 55 CMD LEN DATA XOR. 0x61 handshake, 0x62 length, 0x63 data, 0x64 finish.
If the first data block fails with status 2 (flash write error), it runs the
same "unstick" routine that fixed the bricked battery on 2026-10-29 (handshakes
at the wrong baud rates, then every unknown command once), then tries again."""
import os, queue, sys, threading, time, tkinter as tk
from tkinter import filedialog, ttk
import serial, serial.tools.list_ports

BAUD_RATES = [57600, 19200, 9600]
KNOWN_COMMANDS = {0x61, 0x62, 0x63, 0x64, 0x66, 0x67, 0x68}
BLOCK_SIZE = 128
STATUS_TEXT = {0: "OK", 1: "checksum error", 2: "flash write error", 3: "flash address error",
               4: "upgrade failed", 5: "unknown command", 8: "parallel address conflict", 9: "bin file error"}
DEFAULT_FILE = r"C:\Users\PaulCarpenter\Downloads\P21887V400-52347-1.70.bin"


def build_frame(command, data=b""):
    frame = bytes([0xAA, 0x55, command, len(data)]) + data
    checksum = 0
    for byte in frame:
        checksum ^= byte
    return frame + bytes([checksum])


def read_reply(port, timeout_seconds):
    deadline = time.time() + timeout_seconds
    buffer = b""
    while time.time() < deadline:
        buffer += port.read(port.in_waiting or 1)
        start = buffer.find(b"\xAA\x55")
        if start >= 0 and len(buffer) >= start + 4 and len(buffer) >= start + 5 + buffer[start + 3]:
            return buffer[start:start + 5 + buffer[start + 3]]
    return None


def reply_status(reply):
    return reply[4 + reply[3] - 1] if reply[3] else 0


class UploadFailed(Exception):
    pass


class Repairer:
    def __init__(self, port_name, file_path, log, progress):
        self.port_name, self.file_path = port_name, file_path
        self.log, self.progress = log, progress
        self.port = None

    def send(self, command, data=b"", timeout_seconds=5, tries=1):
        for _ in range(tries):
            self.port.reset_input_buffer()
            self.port.write(build_frame(command, data))
            reply = read_reply(self.port, timeout_seconds)
            if reply:
                return reply_status(reply)
        return None

    def open_at(self, baud_rate):
        if self.port:
            self.port.close()
        self.port = serial.Serial(self.port_name, baud_rate, timeout=0.02)

    def find_bootloader(self):
        for baud_rate in BAUD_RATES:
            self.open_at(baud_rate)
            if self.send(0x61, timeout_seconds=2) is not None:
                self.log(f"Bootloader answered at {baud_rate} baud.")
                return baud_rate
            self.log(f"No answer at {baud_rate} baud.")
        return None

    def unstick(self, baud_rate):
        self.log("Running the unstick routine (about 3 minutes)...")
        for wrong_baud_rate in BAUD_RATES[1:]:
            self.open_at(wrong_baud_rate)
            self.send(0x61, timeout_seconds=2)
        self.open_at(baud_rate)
        commands = [command for command in range(256) if command not in KNOWN_COMMANDS]
        for index, command in enumerate(commands):
            status = self.send(command, timeout_seconds=0.6)
            if status not in (5, None):
                self.log(f"  command {command:02X} answered status {status}")
            if self.send(0x61, timeout_seconds=0.6) is None:
                self.log(f"  bootloader went quiet after command {command:02X}; waiting...")
                time.sleep(3)
            self.progress(100 * (index + 1) / len(commands))

    def upload(self, image):
        status = self.send(0x62, len(image).to_bytes(4, "big"), 5, 3)
        if status != 0:
            raise UploadFailed(f"length rejected: {STATUS_TEXT.get(status, status)}")
        for offset in range(0, len(image), BLOCK_SIZE):
            block = image[offset:offset + BLOCK_SIZE]
            status = self.send(0x63, offset.to_bytes(4, "big") + block, 15 if offset == 0 else 20, 2)
            if status != 0:
                self.send(0x64)
                raise UploadFailed(f"block at {offset:#x}: {STATUS_TEXT.get(status, 'no reply')}")
            self.progress(100 * (offset + len(block)) / len(image))
            time.sleep(0.005)
        status = self.send(0x64, b"", 5, 3)
        if status != 0:
            raise UploadFailed(f"finish: {STATUS_TEXT.get(status, 'no reply')}")

    def run(self):
        image = open(self.file_path, "rb").read()
        self.log(f"File: {os.path.basename(self.file_path)} ({len(image)} bytes)")
        try:
            baud_rate = self.find_bootloader()
            if baud_rate is None:
                self.log("FAILED: no bootloader. Check the cable and COM port, power-cycle the battery, try again.")
                return False
            for attempt in range(1, 4):
                self.log(f"Upload attempt {attempt}...")
                try:
                    self.upload(image)
                    self.log("DONE: app written. Power-cycle the battery, then import its settings with PbmsTools.")
                    return True
                except UploadFailed as error:
                    self.log(f"Upload failed: {error}")
                if attempt < 3:
                    self.unstick(baud_rate)
            self.log("FAILED after 3 attempts. Power the battery off for a minute, then try again.")
            return False
        finally:
            if self.port:
                self.port.close()


class Window:
    def __init__(self, root):
        self.root, self.messages = root, queue.Queue()
        root.title("PACE BMS Repair")
        frame = ttk.Frame(root, padding=10)
        frame.pack(fill="both", expand=True)

        ttk.Label(frame, text="COM port").grid(row=0, column=0, sticky="w")
        self.port_choice = ttk.Combobox(frame, width=40, state="readonly")
        self.port_choice.grid(row=0, column=1, sticky="we")
        ttk.Button(frame, text="Refresh", command=self.refresh_ports).grid(row=0, column=2)

        ttk.Label(frame, text="App file (.bin)").grid(row=1, column=0, sticky="w")
        self.file_path = tk.StringVar(value=DEFAULT_FILE if os.path.exists(DEFAULT_FILE) else "")
        ttk.Entry(frame, textvariable=self.file_path, width=43).grid(row=1, column=1, sticky="we")
        ttk.Button(frame, text="Browse", command=self.choose_file).grid(row=1, column=2)

        self.repair_button = ttk.Button(frame, text="Repair", command=self.start)
        self.repair_button.grid(row=2, column=0, columnspan=3, pady=8, sticky="we")
        self.progress_bar = ttk.Progressbar(frame, maximum=100)
        self.progress_bar.grid(row=3, column=0, columnspan=3, sticky="we")
        self.log_text = tk.Text(frame, width=80, height=20, state="disabled")
        self.log_text.grid(row=4, column=0, columnspan=3, pady=(8, 0), sticky="nsew")
        frame.columnconfigure(1, weight=1)
        frame.rowconfigure(4, weight=1)

        self.refresh_ports()
        root.after(100, self.drain_messages)

    def refresh_ports(self):
        ports = [f"{port.device} - {port.description}" for port in serial.tools.list_ports.comports()]
        self.port_choice["values"] = ports
        if ports:
            self.port_choice.current(0)

    def choose_file(self):
        path = filedialog.askopenfilename(filetypes=[("BMS app", "*.bin")])
        if path:
            self.file_path.set(path)

    def start(self):
        if not self.port_choice.get() or not os.path.exists(self.file_path.get()):
            self.log("Pick a COM port and an app file first.")
            return
        if "OTA" in os.path.basename(self.file_path.get()).upper():
            self.log("That is an OTA file. Use the non-OTA .bin (no header).")
            return
        self.repair_button["state"] = "disabled"
        port_name = self.port_choice.get().split(" - ")[0]
        repairer = Repairer(port_name, self.file_path.get(), self.log, self.set_progress)
        threading.Thread(target=self.run_in_background, args=(repairer,), daemon=True).start()

    def run_in_background(self, repairer):
        try:
            repairer.run()
        except Exception as error:
            self.log(f"Error: {error}")
        self.messages.put(("finished", None))

    def log(self, text):
        self.messages.put(("log", time.strftime("%H:%M:%S ") + text))

    def set_progress(self, percent):
        self.messages.put(("progress", percent))

    def drain_messages(self):
        while not self.messages.empty():
            kind, value = self.messages.get()
            if kind == "log":
                self.log_text["state"] = "normal"
                self.log_text.insert("end", value + "\n")
                self.log_text.see("end")
                self.log_text["state"] = "disabled"
                with open(os.path.join(os.path.dirname(sys.argv[0]) or ".", "pace_bms_repair.log"), "a") as log_file:
                    log_file.write(value + "\n")
            elif kind == "progress":
                self.progress_bar["value"] = value
            elif kind == "finished":
                self.repair_button["state"] = "normal"
        self.root.after(100, self.drain_messages)


if __name__ == "__main__":
    root = tk.Tk()
    Window(root)
    root.mainloop()
