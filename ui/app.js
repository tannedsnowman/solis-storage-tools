const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const element = id => document.getElementById(id);

const connectButton = element("connect");
const disconnectButton = element("disconnect");
const connectionChip = element("connection-chip");
const batteryIdentity = element("battery-identity");
const rs485AddressSelect = element("rs485-address");
const scanList = element("scan-list");
const manualPortSelect = element("manual-port");
const portSelect = element("port");
const fileInput = element("file");
const repairButton = element("repair");
const progressBar = element("progress");
const logBox = element("log");

function log(text) {
  logBox.textContent += new Date().toLocaleTimeString() + " " + text + "\n";
  logBox.scrollTop = logBox.scrollHeight;
}

function describePort(port) {
  return port.description ? `${port.port_name} - ${port.description}` : port.port_name;
}

async function refreshPorts() {
  const ports = await invoke("list_ports");
  for (const select of [portSelect, manualPortSelect]) {
    const previousValue = select.value;
    select.innerHTML = "";
    for (const port of ports) select.add(new Option(describePort(port), port.port_name));
    if (previousValue) select.value = previousValue;
  }
}

// --- Connection chip ---

function showConnection(battery) {
  const isConnected = battery !== null;
  connectButton.hidden = isConnected;
  disconnectButton.hidden = !isConnected;
  connectionChip.className = "chip";
  rs485AddressSelect.hidden = true;
  if (!isConnected) {
    connectionChip.textContent = "Not connected";
    batteryIdentity.textContent = "";
    return;
  }
  const isInBootloader = battery.state === "InBootloader";
  connectionChip.classList.add(isInBootloader ? "bootloader" : "connected");
  connectionChip.textContent = [battery.port_name, battery.baud_rate, battery.link_type, isInBootloader ? "In bootloader" : "App running"]
    .filter(Boolean).join(" · ");
  batteryIdentity.textContent = isInBootloader
    ? "Use Repair below to recover it."
    : [battery.model, battery.serial_number && "SN " + battery.serial_number].filter(Boolean).join(" · ");
  portSelect.value = battery.port_name;
  if (battery.rs485_addresses.length > 1) {
    rs485AddressSelect.innerHTML = "";
    for (const address of battery.rs485_addresses) rs485AddressSelect.add(new Option(`Pack ADR ${address}`, address));
    rs485AddressSelect.value = battery.address;
    rs485AddressSelect.hidden = false;
  }
}

// --- Scan list: one row per port, live ---

const scanRows = new Map();

function showScanUpdate(update) {
  let row = scanRows.get(update.port_name);
  if (!row) {
    row = document.createElement("li");
    scanList.appendChild(row);
    scanRows.set(update.port_name, row);
  }
  row.innerHTML = "";
  const portLabel = document.createElement("span");
  portLabel.className = "port";
  portLabel.textContent = update.port_name;
  const statusLabel = document.createElement("span");
  row.append(portLabel, statusLabel);
  const { kind, detail } = update.status;
  if (kind === "Trying") {
    statusLabel.textContent = "trying…";
  } else if (kind === "NoReply") {
    statusLabel.className = "missing";
    statusLabel.textContent = `${update.description || "port"}: ${detail}`;
    log(`${update.port_name} ${update.description}: ${detail}`);
  } else {
    statusLabel.className = "found";
    statusLabel.textContent = detail.state === "InBootloader"
      ? `battery in bootloader at ${detail.baud_rate}`
      : `battery found: ${detail.model || "PACE"}, ${detail.cell_count} cells, ${(detail.pack_voltage_mv / 1000).toFixed(2)} V`;
    log(`${update.port_name}: ${statusLabel.textContent}`);
  }
}

function offerChoices(choices) {
  for (const battery of choices) {
    const row = scanRows.get(battery.port_name);
    const pickButton = document.createElement("button");
    pickButton.textContent = "Use this one";
    pickButton.onclick = async () => {
      try {
        await invoke("choose_battery", { portName: battery.port_name });
        scanList.innerHTML = "";
        scanRows.clear();
      } catch (error) {
        log("Error: " + error);
      }
    };
    row?.appendChild(pickButton);
  }
}

connectButton.onclick = async () => {
  connectButton.disabled = true;
  scanList.innerHTML = "";
  scanRows.clear();
  log("Looking for a battery on every port (read-only)…");
  try {
    const result = await invoke("connect_auto");
    if (result.connected) {
      log(`Connected to ${result.connected.port_name}.`);
      setTimeout(() => { scanList.innerHTML = ""; scanRows.clear(); }, 3000);
    } else if (result.choices.length > 1) {
      log(`${result.choices.length} batteries answered. Pick one.`);
      offerChoices(result.choices);
    } else {
      log("No battery found. Check the cable and that the pack is on, or use Advanced.");
    }
  } catch (error) {
    log("Error: " + error);
  }
  connectButton.disabled = false;
};

disconnectButton.onclick = () => invoke("disconnect");

element("manual-connect").onclick = async () => {
  const portName = manualPortSelect.value;
  if (!portName) return log("Pick a port first.");
  try {
    const battery = await invoke("connect_manual", {
      portName,
      baudRate: Number(element("manual-baud").value),
      address: Number(element("manual-address").value),
    });
    log(`Connected to ${battery.port_name}.`);
  } catch (error) {
    log("Error: " + error);
  }
};

rs485AddressSelect.onchange = () => invoke("select_address", { address: Number(rs485AddressSelect.value) });

// --- Recovery ---

listen("log", event => log(event.payload));
listen("progress", event => { progressBar.value = event.payload; });
listen("scan-update", event => showScanUpdate(event.payload));
listen("connection", event => showConnection(event.payload));
element("refresh").onclick = refreshPorts;

repairButton.onclick = async () => {
  const file = fileInput.files[0];
  if (!portSelect.value || !file) return log("Pick a COM port and an app file first.");
  if (file.name.toUpperCase().includes("OTA")) return log("That is an OTA file. Use the non-OTA .bin (no header).");
  repairButton.disabled = true;
  try {
    log(`File: ${file.name}`);
    const image = Array.from(new Uint8Array(await file.arrayBuffer()));
    await invoke("repair", { portName: portSelect.value, image });
  } catch (error) {
    log("Error: " + error);
  }
  repairButton.disabled = false;
};

refreshPorts();
