"""PACE BMS bootloader upload: AA 55 CMD LEN DATA XOR.
usage: python bms_upgrade.py COM7 57600 [file.bin]   (no file = handshake only)"""
import sys, time, serial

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
        if start >= 0 and len(buffer) >= start + 4:
            length = buffer[start + 3]
            if len(buffer) >= start + 5 + length:
                return buffer[start:start + 5 + length]
    if buffer:
        print("  raw:", buffer.hex(" "))
    return None

def send_and_wait(port, command, data, timeout_seconds, tries):
    for attempt in range(tries):
        port.reset_input_buffer()
        port.write(build_frame(command, data))
        reply = read_reply(port, timeout_seconds)
        if reply:
            status = reply[4 + reply[3] - 1] if reply[3] else 0
            return reply, status
        print(f"  cmd {command:02X}: no reply (try {attempt + 1})")
    return None, None

port_name, baud = sys.argv[1], int(sys.argv[2])
file_path = sys.argv[3] if len(sys.argv) > 3 else None
port = serial.Serial(port_name, baud, timeout=0.05)

reply, status = send_and_wait(port, 0x61, b"", 5, 1)
print("handshake:", reply.hex(" ") if reply else None, "status", status)
if not reply or not file_path:
    sys.exit(0 if reply else 1)

image = open(file_path, "rb").read()
reply, status = send_and_wait(port, 0x62, len(image).to_bytes(4, "big"), 5, 3)
print("length:", reply.hex(" ") if reply else None, "status", status)
if status != 0:
    sys.exit(1)

block_size = 128
start_time = time.time()
for offset in range(0, len(image), block_size):
    block = image[offset:offset + block_size]
    timeout_seconds = 15 if offset == 0 else 20
    reply, status = send_and_wait(port, 0x63, offset.to_bytes(4, "big") + block, timeout_seconds, 2)
    if status != 0:
        print(f"data at {offset:#x} failed: status {status}", reply.hex(" ") if reply else "")
        send_and_wait(port, 0x64, b"", 5, 1)
        sys.exit(1)
    if offset % (block_size * 128) == 0:
        print(f"  {offset}/{len(image)}  {time.time() - start_time:.0f}s", flush=True)
    time.sleep(0.005)

reply, status = send_and_wait(port, 0x64, b"", 5, 3)
print("finish:", reply.hex(" ") if reply else None, "status", status)
