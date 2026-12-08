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
const logBoxes = [element("log"), element("recovery-log")];
const scrollHint = element("scroll-hint");

function log(text) {
  for (const logBox of logBoxes) {
    logBox.textContent += new Date().toLocaleTimeString() + " " + text + "\n";
    logBox.scrollTop = logBox.scrollHeight;
  }
}

// --- Tabs ---

function showTab(name) {
  for (const tab of document.querySelectorAll(".tab")) tab.classList.toggle("active", tab.dataset.tab === name);
  for (const page of document.querySelectorAll(".tab-page")) page.hidden = page.id !== "tab-" + name;
  if (name === "live") drawChart();
  scheduleScrollHintUpdate();
}

// --- "More below" hint ---

function visibleTabPage() {
  return document.querySelector(".tab-page:not([hidden])");
}

/** Shows the hint while the open tab has content below the bottom edge. */
function updateScrollHint() {
  const page = visibleTabPage();
  const hasMoreBelow = page !== null && page.scrollTop + page.clientHeight < page.scrollHeight - 8;
  scrollHint.hidden = !hasMoreBelow;
  if (hasMoreBelow) {
    const pageBox = page.getBoundingClientRect();
    scrollHint.style.left = pageBox.left + "px";
    scrollHint.style.width = page.clientWidth + "px";
    scrollHint.style.top = (pageBox.bottom - scrollHint.offsetHeight) + "px";
  }
}

let isScrollHintUpdateScheduled = false;

function scheduleScrollHintUpdate() {
  if (isScrollHintUpdateScheduled) return;
  isScrollHintUpdateScheduled = true;
  requestAnimationFrame(() => {
    isScrollHintUpdateScheduled = false;
    updateScrollHint();
  });
}

element("scroll-hint-button").onclick = () => {
  const page = visibleTabPage();
  page?.scrollBy({ top: page.clientHeight * 0.8, behavior: "smooth" });
};
for (const page of document.querySelectorAll(".tab-page")) page.addEventListener("scroll", scheduleScrollHintUpdate, { passive: true });
window.addEventListener("resize", scheduleScrollHintUpdate);
new MutationObserver(scheduleScrollHintUpdate).observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ["hidden", "open", "class"] });

for (const tab of document.querySelectorAll(".tab")) tab.onclick = () => showTab(tab.dataset.tab);

/** Every port the app has seen this session: name -> description. Windows drops a port from the
 *  list while it is open or while its adapter is away, so a port is never taken off this list. */
const knownPorts = new Map();
/** The ports the last `list_ports` enumerated; the others are labelled "not there now". */
let presentPortNames = new Set();
/** True once the user picks a port in Advanced by hand, so connecting stops moving it. */
let hasPickedPortByHand = false;

function describePort(portName) {
  const description = knownPorts.get(portName) || "";
  const note = presentPortNames.has(portName) ? "" : "not there now";
  const parts = [description, note].filter(Boolean).join(", ");
  return parts ? `${portName} - ${parts}` : portName;
}

/** Adds a port to the list; returns true if it had not been seen before. */
function rememberPort(portName, description) {
  if (!portName) return false;
  const isNew = !knownPorts.has(portName);
  if (isNew || description) knownPorts.set(portName, description || knownPorts.get(portName) || "");
  return isNew;
}

function fillPortSelects() {
  for (const select of [portSelect, manualPortSelect]) {
    const previousValue = select.value;
    select.innerHTML = "";
    if (select === manualPortSelect) select.add(new Option("Every port", ""));
    for (const portName of knownPorts.keys()) select.add(new Option(describePort(portName), portName));
    select.value = previousValue;
  }
}

async function refreshPorts() {
  const ports = await invoke("list_ports");
  presentPortNames = new Set(ports.map(port => port.port_name));
  for (const port of ports) rememberPort(port.port_name, port.description);
  fillPortSelects();
  // "Every port" is there to be chosen, not to be the opening guess.
  const firstPortName = knownPorts.keys().next().value;
  if (!manualPortSelect.value && !hasPickedPortByHand && firstPortName) manualPortSelect.value = firstPortName;
}

/** Offers the port of the last battery connected, from the session before this one. */
async function selectLastUsedPort() {
  const lastPortName = await invoke("get_last_port");
  if (!lastPortName || hasPickedPortByHand) return;
  if (rememberPort(lastPortName, "")) fillPortSelects();
  manualPortSelect.value = lastPortName;
  portSelect.value = lastPortName;
  log(`Last battery was on ${lastPortName}; Advanced is set to it.`);
}

/** Points Advanced at the port a battery was just found on, unless the user chose one. */
function suggestPort(portName) {
  if (rememberPort(portName, "")) fillPortSelects();
  if (hasPickedPortByHand) return;
  manualPortSelect.value = portName;
  portSelect.value = portName;
}

// --- Connection chip ---

let connectedBattery = null;

function showConnection(battery) {
  const isNewBattery = battery && (!connectedBattery || connectedBattery.port_name !== battery.port_name
    || connectedBattery.serial_number !== battery.serial_number || connectedBattery.address !== battery.address);
  connectedBattery = battery;
  if (isNewBattery) resetLiveView();
  if (isNewBattery || !battery) resetSettingsView();
  if (isNewBattery || !battery) resetCalibrationView();
  showLiveAvailability();
  showUpdateBattery();
  refreshRescueStatus().catch(error => log("Error: " + error));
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
    ? "Use Recovery on the Firmware update tab."
    : [battery.model, battery.serial_number && "SN " + battery.serial_number].filter(Boolean).join(" · ");
  suggestPort(battery.port_name);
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
  if (rememberPort(update.port_name, update.description)) fillPortSelects();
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

manualPortSelect.onchange = () => { hasPickedPortByHand = true; };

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

// --- Catch mode: keep opening the port until a dying pack answers, then write at once ---

const catchStartButton = element("catch-start");
const catchStopButton = element("catch-stop");
const catchStatusLabel = element("catch-status");

function showCatchStatus(status) {
  catchStartButton.hidden = status.is_running;
  catchStopButton.hidden = !status.is_running;
  catchStatusLabel.textContent = status.is_running
    ? `Catching: ${status.note} (${status.attempt_count} tries)`
    : status.note === "off" ? "" : `Catch mode ${status.note}.`;
}

catchStartButton.onclick = async () => {
  try {
    await invoke("start_catching", {
      portName: manualPortSelect.value || "",
      baudRate: Number(element("manual-baud").value),
      address: Number(element("manual-address").value),
      utcOffsetMinutes: utcOffsetMinutes(),
    });
  } catch (error) {
    log("Catch mode: " + error);
  }
};

catchStopButton.onclick = () => invoke("stop_catching");

// --- Poll speed ---

const pollIntervalSelect = element("poll-interval");
const pollIntervalCustom = element("poll-interval-custom");

async function applyPollInterval() {
  const isCustom = pollIntervalSelect.value === "custom";
  pollIntervalCustom.hidden = !isCustom;
  const interval_ms = isCustom ? Math.round(Number(pollIntervalCustom.value) * 1000) : Number(pollIntervalSelect.value);
  if (!interval_ms) return;
  const appliedInterval_ms = await invoke("set_poll_interval", { intervalMs: interval_ms });
  if (isCustom) pollIntervalCustom.value = appliedInterval_ms / 1000;
}

pollIntervalSelect.onchange = applyPollInterval;
pollIntervalCustom.onchange = applyPollInterval;

// --- Live tab ---

const CHART_HISTORY_SECONDS = 7200;
const liveEmpty = element("live-empty");
const liveContent = element("live-content");
const liveFreshness = element("live-freshness");
const cellGrid = element("cell-grid");
const chartCanvas = element("chart");
const chartWindowSelect = element("chart-window");
const allPacksPanel = element("all-packs-panel");
const allPacksBody = element("all-packs").querySelector("tbody");
const csvNameInput = element("csv-name");
const csvRecordButton = element("csv-record");

let cellLimits = null;
let lastLiveData = null;
let lastGoodPollTime = null;
let chartSamples = [];
/** Alarm text → { severity, startedAt, clearedAt }, this session only. */
let alarmHistory = new Map();
/** RS485: address → last LiveData. */
let allPacks = new Map();
let csvRecordingPath = null;

function resetLiveView() {
  lastLiveData = null;
  lastGoodPollTime = null;
  chartSamples = [];
  alarmHistory = new Map();
  allPacks = new Map();
  cellLimits = null;
}

function showLiveAvailability() {
  const isLive = connectedBattery !== null && connectedBattery.state === "AppRunning";
  liveEmpty.hidden = isLive || lastLiveData !== null;
  liveContent.hidden = !liveEmpty.hidden;
  if (!connectedBattery) liveFreshness.className = "identity stale";
  if (!connectedBattery && lastLiveData) liveFreshness.textContent = "Disconnected. Last data " + lastGoodPollTime.toLocaleTimeString();
  if (connectedBattery?.state === "InBootloader") liveEmpty.textContent = "The pack is in the bootloader. Use Recovery on the Firmware update tab.";
  else liveEmpty.textContent = "Connect to a battery to see live data.";
  if (!csvNameInput.value) csvNameInput.value = defaultCsvName();
}

function formatDuration(minutes) {
  if (minutes === null || minutes === undefined) return "–";
  const hours = Math.floor(minutes / 60);
  return hours > 0 ? `${hours} h ${minutes % 60} min` : `${minutes} min`;
}

function temperatureName(index, count) {
  if (count >= 3 && index === count - 2) return "MOSFET";
  if (count >= 3 && index === count - 1) return "Ambient";
  return "Cell T" + (index + 1);
}

/** Where a cell sits: "beyond-low", "near-low", "", "near-high" or "beyond-high", from the D1/D3 limits. */
function cellLimitClass(voltage_mV) {
  if (!cellLimits) return "";
  const { under_voltage, over_voltage } = cellLimits;
  if (voltage_mV <= under_voltage.protect_mv) return "beyond-low";
  if (voltage_mV <= under_voltage.alarm_mv) return "near-low";
  if (voltage_mV >= over_voltage.protect_mv) return "beyond-high";
  if (voltage_mV >= over_voltage.alarm_mv) return "near-high";
  return "";
}

/** 0–100: the cell's place between under-voltage and over-voltage protect (or 2.5–3.65 V if unknown). */
function cellBarPercent(voltage_mV) {
  const low_mV = cellLimits ? cellLimits.under_voltage.protect_mv : 2500;
  const high_mV = cellLimits ? cellLimits.over_voltage.protect_mv : 3650;
  return Math.max(0, Math.min(100, (voltage_mV - low_mV) / (high_mV - low_mV) * 100));
}

function renderTiles(live) {
  const analog = live.analog;
  const current_A = analog.current_ma / 1000;
  element("tile-soc").textContent = analog.state_of_charge_percent ?? "–";
  element("tile-soc").textContent += " %";
  element("tile-voltage").textContent = (analog.pack_voltage_mv / 1000).toFixed(2) + " V";
  const currentTile = element("tile-current");
  currentTile.textContent = (current_A > 0 ? "+" : "") + current_A.toFixed(2) + " A";
  currentTile.className = "tile-value " + (current_A > 0 ? "charging" : current_A < 0 ? "discharging" : "");
  element("tile-current-direction").textContent = current_A > 0 ? "charging" : current_A < 0 ? "discharging" : "idle";
  element("tile-power").textContent = Math.round(live.power_w) + " W";
  element("tile-capacity").textContent = `${(analog.remaining_capacity_mah / 1000).toFixed(1)} / ${(analog.full_capacity_mah / 1000).toFixed(1)} Ah`;
  element("tile-soh").textContent = analog.state_of_health_percent === null ? "–" : analog.state_of_health_percent + " %";
  element("tile-cycles").textContent = analog.cycle_count;
  const isCharging = live.minutes_to_full !== null;
  element("tile-time-label").textContent = isCharging ? "Time to full" : "Time to empty";
  element("tile-time").textContent = formatDuration(isCharging ? live.minutes_to_full : live.minutes_to_empty);
}

function renderStatusBar(live) {
  const statusBar = element("status-bar");
  statusBar.innerHTML = "";
  const status = live.status;
  if (!status) {
    statusBar.textContent = "Status: no 0x44 reply this round.";
    return;
  }
  const items = [
    ["Charge MOSFET", status.is_charge_mosfet_on, true],
    ["Discharge MOSFET", status.is_discharge_mosfet_on, true],
    ["Current limit", status.is_current_limit_on, false],
    ["Heater", status.is_heater_on, false],
    ["AC in", status.is_ac_in, false],
    ["Fully charged", status.is_fully_charged, false],
  ];
  for (const [name, isOn, shouldBeOn] of items) {
    const badge = document.createElement("span");
    badge.textContent = `${name}: ${isOn ? "on" : "off"}`;
    if (isOn) badge.className = "on";
    else if (shouldBeOn) badge.className = "off-warning";
    statusBar.appendChild(badge);
  }
}

function renderCells(live) {
  const cells = live.analog.cell_voltages_mv;
  cellGrid.innerHTML = "";
  cells.forEach((voltage_mV, index) => {
    const cell = document.createElement("div");
    cell.className = ["cell", cellLimitClass(voltage_mV),
      index === live.highest_cell_index && "highest", index === live.lowest_cell_index && "lowest"].filter(Boolean).join(" ");
    const isBalancing = live.balancing_cells[index];
    const state = live.alarms?.cell_states[index];
    cell.title = [isBalancing && "Balancing", state && state !== "Normal" && "Alarm: " + state].filter(Boolean).join(", ");
    cell.innerHTML = `<span class="cell-number"><span>Cell ${index + 1}</span><span class="balancing">${isBalancing ? "⇄" : ""}</span></span>
      <span class="cell-voltage">${(voltage_mV / 1000).toFixed(3)} V</span>
      <span class="cell-bar"><div style="width:${cellBarPercent(voltage_mV)}%"></div></span>`;
    cellGrid.appendChild(cell);
  });
  const balancingCount = live.balancing_cells.filter(Boolean).length;
  element("cell-summary").textContent = cells.length === 0 ? "" :
    `min ${cells[live.lowest_cell_index]} mV (cell ${live.lowest_cell_index + 1}) · max ${cells[live.highest_cell_index]} mV (cell ${live.highest_cell_index + 1}) · spread ${live.cell_spread_mv} mV`
    + (balancingCount ? ` · ${balancingCount} balancing` : "");
}

function renderTemperatures(live) {
  const list = element("temperature-list");
  list.innerHTML = "";
  const temperatures = live.analog.temperatures_celsius;
  temperatures.forEach((temperature, index) => {
    const badge = document.createElement("span");
    const state = live.alarms?.temperature_states[index];
    if (state && state !== "Normal") badge.className = "alarm";
    badge.textContent = `${temperatureName(index, temperatures.length)}: ${temperature.toFixed(1)} °C`;
    list.appendChild(badge);
  });
}

function updateAlarmHistory(live) {
  const now = new Date();
  const activeTexts = new Set(live.active_alarms.map(alarm => alarm.text));
  for (const alarm of live.active_alarms) {
    const entry = alarmHistory.get(alarm.text);
    if (!entry || entry.clearedAt) {
      alarmHistory.set(alarm.text, { severity: alarm.severity, startedAt: now, clearedAt: null });
      log(`Alarm started: ${alarm.text} (${alarm.severity})`);
    }
  }
  for (const [text, entry] of alarmHistory) {
    if (!entry.clearedAt && !activeTexts.has(text)) {
      entry.clearedAt = now;
      log(`Alarm cleared: ${text}`);
    }
  }
}

function renderAlarms() {
  const list = element("alarm-list");
  list.innerHTML = "";
  const entries = [...alarmHistory.entries()].sort(([, first], [, second]) =>
    (first.clearedAt ? 1 : 0) - (second.clearedAt ? 1 : 0) || second.startedAt - first.startedAt);
  if (!entries.some(([, entry]) => !entry.clearedAt)) {
    const row = document.createElement("li");
    row.className = "none";
    row.textContent = "No active alarms.";
    list.appendChild(row);
  }
  for (const [text, entry] of entries) {
    const row = document.createElement("li");
    const name = document.createElement("span");
    name.className = entry.clearedAt ? "cleared" : entry.severity;
    name.textContent = `${entry.severity}: ${text}`;
    const times = document.createElement("span");
    times.className = "identity";
    times.textContent = `started ${entry.startedAt.toLocaleTimeString()}` + (entry.clearedAt ? `, cleared ${entry.clearedAt.toLocaleTimeString()}` : ", active");
    row.append(name, times);
    list.appendChild(row);
  }
}

// --- Chart: four stacked panels drawn on one canvas, no library ---

const CHART_SERIES = [
  { name: "Pack voltage", unit: "V", value: sample => sample.voltage_V, color: "#228b54", decimals: 2 },
  { name: "Current", unit: "A", value: sample => sample.current_A, color: "#b7791f", decimals: 1 },
  { name: "SOC", unit: "%", value: sample => sample.soc_percent, color: "#2b6cb0", decimals: 0 },
  { name: "Cell spread", unit: "mV", value: sample => sample.spread_mV, color: "#c53030", decimals: 0 },
];

function drawChart() {
  if (liveContent.hidden || element("tab-live").hidden) return;
  const pixelRatio = window.devicePixelRatio || 1;
  const width = chartCanvas.clientWidth;
  const height = chartCanvas.clientHeight;
  chartCanvas.width = width * pixelRatio;
  chartCanvas.height = height * pixelRatio;
  const context = chartCanvas.getContext("2d");
  context.scale(pixelRatio, pixelRatio);
  context.clearRect(0, 0, width, height);
  const styles = getComputedStyle(document.documentElement);
  const mutedColor = styles.getPropertyValue("--muted");
  const borderColor = styles.getPropertyValue("--border");
  context.font = "11px system-ui, sans-serif";

  const windowSeconds = Number(chartWindowSelect.value);
  const now = Date.now();
  const samples = chartSamples.filter(sample => now - sample.time <= windowSeconds * 1000);
  const panelHeight = height / CHART_SERIES.length;
  const plotLeft = 110;
  const plotWidth = width - plotLeft - 8;

  CHART_SERIES.forEach((series, panelIndex) => {
    const top = panelIndex * panelHeight + 6;
    const plotHeight = panelHeight - 14;
    context.strokeStyle = borderColor;
    context.strokeRect(plotLeft, top, plotWidth, plotHeight);
    const values = samples.map(series.value).filter(value => value !== null && value !== undefined);
    context.fillStyle = mutedColor;
    context.fillText(series.name, 4, top + 12);
    if (values.length === 0) return;
    let minimum = Math.min(...values);
    let maximum = Math.max(...values);
    if (maximum - minimum < 1e-9) { minimum -= 1; maximum += 1; }
    context.fillText(`${maximum.toFixed(series.decimals)} ${series.unit}`, 4, top + 26);
    context.fillText(`${minimum.toFixed(series.decimals)} ${series.unit}`, 4, top + plotHeight);
    context.strokeStyle = series.color;
    context.lineWidth = 1.5;
    context.beginPath();
    let hasStarted = false;
    for (const sample of samples) {
      const value = series.value(sample);
      if (value === null || value === undefined) continue;
      const x = plotLeft + plotWidth * (1 - (now - sample.time) / (windowSeconds * 1000));
      const y = top + plotHeight - (value - minimum) / (maximum - minimum) * plotHeight;
      if (hasStarted) context.lineTo(x, y); else context.moveTo(x, y);
      hasStarted = true;
    }
    context.stroke();
  });
}

chartWindowSelect.onchange = drawChart;
window.addEventListener("resize", drawChart);

// --- RS485 all packs ---

function renderAllPacks() {
  const isStack = (connectedBattery?.rs485_addresses.length ?? 0) > 1;
  allPacksPanel.hidden = !isStack;
  if (!isStack) return;
  allPacksBody.innerHTML = "";
  for (const address of connectedBattery.rs485_addresses) {
    const live = allPacks.get(address);
    const row = document.createElement("tr");
    if (address === connectedBattery.address) row.className = "selected";
    const cells = live?.analog.cell_voltages_mv ?? [];
    const columns = live ? [
      address,
      (live.analog.state_of_charge_percent ?? "–") + " %",
      (live.analog.pack_voltage_mv / 1000).toFixed(2) + " V",
      (live.analog.current_ma / 1000).toFixed(2) + " A",
      cells[live.lowest_cell_index] + " mV",
      cells[live.highest_cell_index] + " mV",
      live.active_alarms.map(alarm => alarm.text).join(", ") || "none",
    ] : [address, "…", "", "", "", "", ""];
    for (const column of columns) {
      const cell = document.createElement("td");
      cell.textContent = column;
      row.appendChild(cell);
    }
    row.onclick = () => invoke("select_address", { address }).catch(error => log("Error: " + error));
    allPacksBody.appendChild(row);
  }
}

function showLiveData(live) {
  allPacks.set(live.address, live);
  renderAllPacks();
  if (!connectedBattery || live.address !== connectedBattery.address) return;
  lastLiveData = live;
  lastGoodPollTime = new Date();
  showLiveAvailability();
  liveFreshness.className = "identity";
  liveFreshness.textContent = `ADR ${live.address} · updated ${lastGoodPollTime.toLocaleTimeString()}`;
  chartSamples.push({
    time: lastGoodPollTime.getTime(),
    voltage_V: live.analog.pack_voltage_mv / 1000,
    current_A: live.analog.current_ma / 1000,
    soc_percent: live.analog.state_of_charge_percent,
    spread_mV: live.cell_spread_mv,
  });
  const oldestTime = Date.now() - CHART_HISTORY_SECONDS * 1000;
  while (chartSamples.length && chartSamples[0].time < oldestTime) chartSamples.shift();
  renderTiles(live);
  renderStatusBar(live);
  renderCells(live);
  renderTemperatures(live);
  updateAlarmHistory(live);
  renderAlarms();
  drawChart();
  showCalibrationReadings(live.analog);
  updateRescueBanner();
}

function showLiveError(problem) {
  liveFreshness.className = "identity stale";
  liveFreshness.textContent = `No reply: ${problem}` + (lastGoodPollTime ? ` (last good ${lastGoodPollTime.toLocaleTimeString()})` : "");
}

// --- CSV recording ---

function defaultCsvName() {
  const now = new Date();
  const pad = number => String(number).padStart(2, "0");
  const stamp = `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}_${pad(now.getHours())}${pad(now.getMinutes())}`;
  return `${connectedBattery?.serial_number || "pack"}_${stamp}.csv`;
}

function showCsvRecording(path) {
  csvRecordingPath = path;
  csvRecordButton.textContent = path ? "Stop recording" : "Record CSV";
  csvRecordButton.classList.toggle("recording", Boolean(path));
  csvNameInput.disabled = Boolean(path);
}

csvRecordButton.onclick = async () => {
  try {
    if (csvRecordingPath) {
      const path = await invoke("stop_csv_recording");
      if (path) log(`CSV saved: ${path}`);
      csvNameInput.value = defaultCsvName();
    } else {
      const path = await invoke("start_csv_recording", { fileName: csvNameInput.value, utcOffsetMinutes: -new Date().getTimezoneOffset() });
      log(`Recording every poll to ${path}`);
    }
  } catch (error) {
    log("Error: " + error);
  }
};

// --- Settings tab ---

const SETTING_SECTION_TITLES = {
  Voltage: "Voltage", Current: "Current", Temperature: "Temperature",
  BalancingSleep: "Balancing / sleep", SecondLevel: "Second level", Other: "Other",
};
const SETTINGS_CHECK_DELAY_MS = 300;
const settingsStatus = element("settings-status");
const settingsProblemList = element("settings-problems");
const settingsSections = element("settings-sections");
const settingsConfirmDialog = element("settings-confirm-dialog");
const settingsReadButton = element("settings-read");
const settingsWriteButton = element("settings-write");
const settingsRestoreButton = element("settings-restore-defaults");
const settingsImportFile = element("settings-import-file");

let settingsLayout = [];
/** Field key → value last read from the pack (null until read). */
let packSettings = null;
/** Field key → { row, input, packCell, field, isWritable }. */
const settingInputs = new Map();
let settingsCheckTimer = null;

function formatSetting(field, value) {
  if (value === undefined || value === null) return "–";
  if (field.is_flag) return value ? "on" : "off";
  return Number(value).toFixed(field.decimals);
}

function renderSettingsLayout() {
  settingsSections.innerHTML = "";
  settingInputs.clear();
  for (const [section, title] of Object.entries(SETTING_SECTION_TITLES)) {
    const groups = settingsLayout.filter(group => group.section === section);
    if (groups.length === 0) continue;
    const heading = document.createElement("div");
    heading.className = "settings-section-title";
    heading.textContent = title;
    const grid = document.createElement("div");
    grid.className = "settings-groups";
    for (const group of groups) {
      const panel = document.createElement("div");
      panel.className = "panel settings-group";
      panel.dataset.group = group.key;
      const panelTitle = document.createElement("div");
      panelTitle.className = "panel-title";
      panelTitle.textContent = group.title;
      const table = document.createElement("table");
      const body = table.createTBody();
      for (const field of group.fields) {
        const row = body.insertRow();
        const input = document.createElement("input");
        if (field.is_flag) {
          input.type = "checkbox";
        } else {
          input.type = "number";
          input.step = 10 ** -field.decimals;
          input.title = `Allowed: ${field.minimum} to ${field.maximum} ${field.unit}`;
        }
        input.disabled = true;
        input.oninput = scheduleSettingsCheck;
        row.insertCell().textContent = field.label;
        const inputCell = row.insertCell();
        const unit = document.createElement("span");
        unit.className = "unit";
        unit.textContent = " " + field.unit;
        inputCell.append(input, unit);
        const packCell = row.insertCell();
        packCell.className = "pack-value";
        packCell.title = "Value on the pack";
        settingInputs.set(field.key, { row, input, packCell, field, isWritable: group.is_writable });
      }
      panel.append(panelTitle, table);
      grid.appendChild(panel);
    }
    settingsSections.append(heading, grid);
  }
}

/** Puts `values` in the form (only the keys it has). */
function fillSettingsForm(values, shouldSkipReadOnly = false) {
  for (const [key, value] of Object.entries(values)) {
    const entry = settingInputs.get(key);
    if (!entry || (shouldSkipReadOnly && !entry.isWritable)) continue;
    if (entry.field.is_flag) entry.input.checked = value !== 0;
    else entry.input.value = Number(value).toFixed(entry.field.decimals);
  }
  for (const entry of settingInputs.values()) entry.input.disabled = !entry.isWritable;
}

function showPackSettings(values) {
  packSettings = values;
  for (const [key, entry] of settingInputs) entry.packCell.textContent = key in values ? formatSetting(entry.field, values[key]) : "not read";
}

/** The form as field key → number; blank number fields are listed separately. */
function readSettingsForm() {
  const values = {};
  const blankKeys = [];
  for (const [key, entry] of settingInputs) {
    if (entry.input.disabled && !entry.isWritable && packSettings && key in packSettings) {
      values[key] = packSettings[key];
    } else if (entry.field.is_flag) {
      values[key] = entry.input.checked ? 1 : 0;
    } else if (entry.input.value === "" || !Number.isFinite(Number(entry.input.value))) {
      if (!entry.input.disabled) blankKeys.push(key);
    } else {
      values[key] = Number(entry.input.value);
    }
  }
  return { values, blankKeys };
}

function showSettingsCheck(plan, blankKeys) {
  const problemKeys = new Set(blankKeys);
  settingsProblemList.innerHTML = "";
  const messages = blankKeys.map(key => `${settingInputs.get(key).field.label}: enter a number`);
  for (const problem of plan?.problems ?? []) {
    for (const key of problem.field_keys) problemKeys.add(key);
    messages.push(problem.message);
  }
  for (const message of messages) {
    const item = document.createElement("li");
    item.textContent = message;
    settingsProblemList.appendChild(item);
  }
  const { values } = readSettingsForm();
  for (const [key, entry] of settingInputs) {
    const isChanged = packSettings !== null && key in values && key in packSettings
      && Math.abs(values[key] - packSettings[key]) > 1e-9;
    entry.row.classList.toggle("changed", isChanged);
    entry.row.classList.toggle("invalid", problemKeys.has(key));
  }
  if (plan) {
    const changedCount = plan.changes.length;
    settingsStatus.textContent = changedCount === 0 ? "No changes." : `${changedCount} group(s) changed, not written yet.`;
  }
}

async function checkSettings() {
  const { values, blankKeys } = readSettingsForm();
  if (packSettings === null) return showSettingsCheck(null, blankKeys);
  try {
    const plan = await invoke("check_settings", { values });
    showSettingsCheck(plan, blankKeys);
    return { plan, values, blankKeys };
  } catch (error) {
    settingsStatus.textContent = String(error);
  }
}

function scheduleSettingsCheck() {
  clearTimeout(settingsCheckTimer);
  settingsCheckTimer = setTimeout(checkSettings, SETTINGS_CHECK_DELAY_MS);
}

function resetSettingsView() {
  packSettings = null;
  for (const entry of settingInputs.values()) {
    entry.input.value = "";
    entry.input.checked = false;
    entry.input.disabled = true;
    entry.packCell.textContent = "";
    entry.row.classList.remove("changed", "invalid");
  }
  for (const panel of settingsSections.querySelectorAll(".settings-group")) panel.classList.remove("write-ok", "write-failed");
  settingsProblemList.innerHTML = "";
  settingsStatus.textContent = connectedBattery ? "Press Read all." : "Connect to a battery, then press Read all.";
}

function describeBattery(battery) {
  return [battery.model, battery.serial_number && "SN " + battery.serial_number, battery.port_name, "ADR " + battery.address]
    .filter(Boolean).join(" · ");
}

/** Shows the confirm dialog; resolves true if the user pressed the action button. */
function askSettingsConfirmation(title, rows, note, submitLabel) {
  element("settings-confirm-title").textContent = title;
  element("settings-confirm-battery").textContent = "Battery: " + describeBattery(connectedBattery);
  element("settings-confirm-note").textContent = note;
  element("settings-confirm-submit").textContent = submitLabel;
  const table = element("settings-confirm-table");
  table.hidden = rows.length === 0;
  const body = table.querySelector("tbody");
  body.innerHTML = "";
  for (const columns of rows) {
    const row = body.insertRow();
    for (const column of columns) row.insertCell().textContent = column;
  }
  settingsConfirmDialog.returnValue = "";
  settingsConfirmDialog.showModal();
  return new Promise(resolve => {
    settingsConfirmDialog.onclose = () => resolve(settingsConfirmDialog.returnValue === "confirm");
  });
}

element("settings-confirm-cancel").onclick = () => settingsConfirmDialog.close();

function utcOffsetMinutes() {
  return -new Date().getTimezoneOffset();
}

settingsReadButton.onclick = async () => {
  if (connectedBattery?.state !== "AppRunning") return log("Connect to a running pack first.");
  setButtonBusy(settingsReadButton, true);
  settingsStatus.textContent = "Reading…";
  try {
    const result = await invoke("read_settings");
    for (const panel of settingsSections.querySelectorAll(".settings-group")) panel.classList.remove("write-ok", "write-failed");
    showPackSettings(result.values);
    fillSettingsForm(result.values);
    await checkSettings();
    settingsStatus.textContent = `Read at ${new Date().toLocaleTimeString()}` +
      (result.problems.length ? `; ${result.problems.length} group(s) did not answer (see Log).` : ".");
    log(`Settings read from ${describeBattery(connectedBattery)}.`);
  } catch (error) {
    settingsStatus.textContent = String(error);
    log("Error: " + error);
  }
  setButtonBusy(settingsReadButton, false);
};

settingsWriteButton.onclick = async () => {
  if (packSettings === null) return log("Read the settings first.");
  const checked = await checkSettings();
  if (!checked) return;
  const { plan, values, blankKeys } = checked;
  if (blankKeys.length || plan.problems.length) return log("Not written: fix the red fields first.");
  if (plan.changes.length === 0) return log("Nothing changed, nothing to write.");
  const rows = plan.changes.flatMap(change => change.field_changes.map(fieldChange => {
    const field = settingInputs.get(fieldChange.key).field;
    const unit = field.unit ? " " + field.unit : "";
    return [`${change.title}: ${fieldChange.label}`, formatSetting(field, fieldChange.old_value) + unit, formatSetting(field, fieldChange.new_value) + unit];
  }));
  const isConfirmed = await askSettingsConfirmation(
    `Write ${plan.changes.length} group(s) to the battery?`, rows,
    "A backup of the settings on the pack is saved first. Each group is read back after writing.", "Write to battery");
  if (!isConfirmed) return log("Write cancelled.");
  setButtonBusy(settingsWriteButton, true);
  settingsStatus.textContent = "Writing…";
  try {
    const report = await invoke("write_settings", { values, utcOffsetMinutes: utcOffsetMinutes() });
    const failed = report.results.filter(result => result.problem || !result.does_read_back_match);
    for (const result of report.results) {
      const panel = settingsSections.querySelector(`[data-group="${result.group_key}"]`);
      panel?.classList.toggle("write-ok", !failed.includes(result));
      panel?.classList.toggle("write-failed", failed.includes(result));
    }
    showPackSettings(report.values);
    await checkSettings();
    settingsStatus.textContent = failed.length
      ? `${failed.length} of ${report.results.length} group(s) failed (red). Backup: ${report.backup_path}`
      : `All ${report.results.length} group(s) written and read back. Backup: ${report.backup_path}`;
  } catch (error) {
    settingsStatus.textContent = String(error);
    log("Error: " + error);
  }
  setButtonBusy(settingsWriteButton, false);
};

element("settings-export").onclick = async () => {
  const { values, blankKeys } = readSettingsForm();
  if (blankKeys.length || Object.keys(values).length === 0) return log("Read or import the settings before exporting.");
  try {
    const path = await invoke("export_settings_xml", { values, utcOffsetMinutes: utcOffsetMinutes() });
    log(`Settings exported: ${path}`);
  } catch (error) {
    log("Export failed: " + error);
  }
};

element("settings-import").onclick = () => settingsImportFile.click();

settingsImportFile.onchange = async () => {
  const file = settingsImportFile.files[0];
  settingsImportFile.value = "";
  if (!file) return;
  try {
    const imported = await invoke("import_settings_xml", { document: await file.text() });
    fillSettingsForm(imported.values, packSettings !== null);
    await checkSettings();
    const changedCount = settingsSections.querySelectorAll("tr.changed").length;
    log(`Imported ${file.name}: ${changedCount} value(s) differ from the pack` +
      (imported.missing_field_keys.length ? `, ${imported.missing_field_keys.length} not in the file` : "") +
      ". Nothing is written until you press Write changes.");
    if (packSettings === null) settingsStatus.textContent = "Imported. Read the pack's settings before writing.";
  } catch (error) {
    log("Import failed: " + error);
  }
};

settingsRestoreButton.onclick = async () => {
  if (packSettings === null) return log("Read the settings first (they are saved as a backup before the restore).");
  const isConfirmed = await askSettingsConfirmation("Restore the factory default settings?", [],
    "Every setting on the pack is replaced by the PACE defaults (A4). A backup is saved first.", "Restore defaults");
  if (!isConfirmed) return log("Restore defaults cancelled.");
  setButtonBusy(settingsRestoreButton, true);
  try {
    const result = await invoke("restore_default_settings", { utcOffsetMinutes: utcOffsetMinutes() });
    showPackSettings(result.values);
    fillSettingsForm(result.values);
    await checkSettings();
    settingsStatus.textContent = "Factory defaults restored and read back.";
  } catch (error) {
    settingsStatus.textContent = String(error);
    log("Error: " + error);
  }
  setButtonBusy(settingsRestoreButton, false);
};

invoke("get_settings_layout").then(layout => {
  settingsLayout = layout;
  renderSettingsLayout();
});

// --- Calibration and control ---

const HISTORY_TABLE_LIMIT = 2000;
const calibrationStatus = element("calibration-status");
const calibrationRows = [...element("calibration-table").querySelectorAll("tbody tr")];
const historyBody = element("history-table").querySelector("tbody");
const historyStatus = element("history-status");
const historyReadButton = element("history-read");
const historyStopButton = element("history-stop");

let packCapacity = null;
let historyCount = 0;

const ampereHours = milliampereHours => (milliampereHours / 1000).toFixed(2);

/** What the pack reads for one calibration row, in the row's unit (V or A); as `CalibrationTarget::live_reading`. */
function calibrationReading(target, analog) {
  const cells = analog.cell_voltages_mv;
  switch (target) {
    case "PackVoltage": return analog.pack_voltage_mv / 1000;
    case "CellReference": return cells.length ? cells.reduce((sum, voltage) => sum + voltage, 0) / cells.length / 1000 : 0;
    case "DischargeCurrent": return -analog.current_ma / 1000;
    default: return analog.current_ma / 1000;
  }
}

function formatReading(row, value) {
  return row.dataset.unit === "V" ? `${value.toFixed(3)} V` : `${value.toFixed(2)} A`;
}

function showCalibrationReadings(analog) {
  for (const row of calibrationRows) {
    row.querySelector(".pack-value").textContent = analog ? formatReading(row, calibrationReading(row.dataset.target, analog)) : "";
  }
}

function showCapacity(capacity) {
  packCapacity = capacity;
  const fields = [["remaining", "remaining_capacity_mah"], ["full", "full_capacity_mah"], ["design", "design_capacity_mah"]];
  for (const [name, key] of fields) {
    element(`capacity-${name}-pack`).textContent = capacity ? ampereHours(capacity[key]) + " Ah" : "";
    element(`capacity-${name}`).value = capacity ? ampereHours(capacity[key]) : "";
  }
  element("soc-new").value = capacity && capacity.full_capacity_mah
    ? Math.round(capacity.remaining_capacity_mah * 100 / capacity.full_capacity_mah) : "";
}

let voltageStateOfCharge = null;

function showVoltageStateOfCharge(estimate) {
  voltageStateOfCharge = estimate;
  const text = element("soc-voltage-estimate");
  if (!estimate) {
    text.textContent = "Press Read.";
    return;
  }
  const notes = [];
  if (!estimate.is_resting) notes.push("current is flowing: wait until it rests");
  if (estimate.is_in_flat_range) notes.push("flat part of the curve: rough guess");
  text.textContent = `${estimate.state_of_charge_percent} % (average cell ${(estimate.average_cell_voltage_mv / 1000).toFixed(3)} V)` +
    (notes.length ? ` — ${notes.join("; ")}` : "");
}

element("soc-voltage-use").onclick = () => {
  if (!voltageStateOfCharge) return log("Press Read first.");
  if (!voltageStateOfCharge.is_resting) log("Warning: current is flowing, so the voltage SOC may be wrong.");
  element("soc-new").value = voltageStateOfCharge.state_of_charge_percent;
  log(`SOC box set to ${voltageStateOfCharge.state_of_charge_percent} % from voltage. Press Set SOC to write it.`);
};

function showClock(text) {
  element("clock-pack").textContent = text ?? "";
}

function resetCalibrationView() {
  showCapacity(null);
  showVoltageStateOfCharge(null);
  showClock(null);
  for (const row of calibrationRows) {
    row.querySelector(".pack-value").textContent = "";
    row.querySelector(".result").textContent = "";
    const input = row.querySelector("input");
    if (input) input.value = "";
  }
  element("capacity-result").textContent = "";
  element("clock-result").textContent = "";
  element("serial-number-bms").value = "";
  element("serial-number-pack").value = connectedBattery?.serial_number ?? "";
  historyBody.innerHTML = "";
  historyCount = 0;
  historyStatus.textContent = "";
  calibrationStatus.textContent = connectedBattery ? "Press Read." : "Connect to a battery, then press Read.";
}

function pcClockTime() {
  const now = new Date();
  return {
    year: now.getFullYear(), month: now.getMonth() + 1, day: now.getDate(),
    hour: now.getHours(), minute: now.getMinutes(), second: now.getSeconds(),
  };
}

function showPcClock() {
  const time = pcClockTime();
  const pad = number => String(number).padStart(2, "0");
  element("clock-pc").textContent = `${time.year}-${pad(time.month)}-${pad(time.day)} ${pad(time.hour)}:${pad(time.minute)}:${pad(time.second)}`;
}

setInterval(showPcClock, 1000);
showPcClock();

function isRunningPackConnected() {
  if (connectedBattery?.state === "AppRunning") return true;
  log("Connect to a running pack first.");
  return false;
}

element("calibration-read").onclick = async () => {
  if (!isRunningPackConnected()) return;
  const button = element("calibration-read");
  setButtonBusy(button, true);
  calibrationStatus.textContent = "Reading…";
  try {
    const values = await invoke("read_calibration_values");
    showCalibrationReadings(values.analog);
    showCapacity(values.capacity);
    showVoltageStateOfCharge(values.voltage_state_of_charge);
    showClock(values.clock && formatClock(values.clock));
    calibrationStatus.textContent = `Read at ${new Date().toLocaleTimeString()}` +
      (values.problems.length ? `; ${values.problems.join("; ")}` : ".");
  } catch (error) {
    calibrationStatus.textContent = String(error);
    log("Error: " + error);
  }
  setButtonBusy(button, false);
};

function formatClock(time) {
  const pad = number => String(number).padStart(2, "0");
  return `${time.year}-${pad(time.month)}-${pad(time.day)} ${pad(time.hour)}:${pad(time.minute)}:${pad(time.second)}`;
}

for (const row of calibrationRows) {
  const button = row.querySelector("button");
  const resultCell = row.querySelector(".result");
  button.onclick = async () => {
    if (!isRunningPackConnected()) return;
    const target = row.dataset.target;
    const input = row.querySelector("input");
    const isZero = target === "ZeroCurrent";
    const measured = isZero ? 0 : Number(input.value);
    if (!isZero && (input.value === "" || !Number.isFinite(measured))) return log("Type the measured value first.");
    const title = row.cells[0].textContent;
    const packReads = row.querySelector(".pack-value").textContent || "?";
    const isConfirmed = await askSettingsConfirmation(`Calibrate ${title}?`,
      [[title, packReads, isZero ? "0 A" : formatReading(row, measured)]],
      "The pack's calibration is changed. It is read again afterwards.", "Calibrate");
    if (!isConfirmed) return log("Calibration cancelled.");
    setButtonBusy(button, true);
    resultCell.className = "result";
    resultCell.textContent = "Writing…";
    try {
      const report = await invoke("calibrate", { target, measured: Math.round(measured * 1000) });
      resultCell.classList.add("ok");
      resultCell.textContent = `${formatReading(row, report.before / 1000)} → ${formatReading(row, report.after / 1000)}`;
    } catch (error) {
      resultCell.classList.add("failed");
      resultCell.textContent = String(error);
      log("Error: " + error);
    }
    setButtonBusy(button, false);
  };
}

function describeCapacity(capacity) {
  return `${ampereHours(capacity.remaining_capacity_mah)} / ${ampereHours(capacity.full_capacity_mah)} / ${ampereHours(capacity.design_capacity_mah)} Ah`;
}

async function writeCapacity(button, request, rows) {
  if (!isRunningPackConnected()) return;
  if (packCapacity === null) return log("Press Read first.");
  const isConfirmed = await askSettingsConfirmation("Write the capacity to the battery?", rows,
    "Written with A7, then read back (A6).", "Write to battery");
  if (!isConfirmed) return log("Capacity write cancelled.");
  setButtonBusy(button, true);
  const resultText = element("capacity-result");
  resultText.textContent = "Writing…";
  try {
    const report = await invoke("write_capacity", request);
    showCapacity(report.after);
    resultText.textContent = `Remaining / full / design: ${describeCapacity(report.before)} → ${describeCapacity(report.after)}`;
  } catch (error) {
    resultText.textContent = String(error);
    log("Error: " + error);
  }
  setButtonBusy(button, false);
}

element("capacity-write").onclick = () => {
  const toMilliampereHours = name => Math.round(Number(element(`capacity-${name}`).value) * 1000);
  const capacity = {
    remaining_capacity_mah: toMilliampereHours("remaining"),
    full_capacity_mah: toMilliampereHours("full"),
    design_capacity_mah: toMilliampereHours("design"),
  };
  if (packCapacity === null) return log("Press Read first.");
  const rows = [["remaining_capacity_mah", "Remaining"], ["full_capacity_mah", "Full"], ["design_capacity_mah", "Design"]]
    .map(([key, label]) => [label, ampereHours(packCapacity[key]) + " Ah", ampereHours(capacity[key]) + " Ah"]);
  writeCapacity(element("capacity-write"), { capacity, stateOfChargePercent: null }, rows);
};

element("soc-write").onclick = () => {
  const percent = Number(element("soc-new").value);
  if (!Number.isInteger(percent) || percent < 0 || percent > 100) return log("SOC must be 0–100 %.");
  if (packCapacity === null) return log("Press Read first.");
  const oldPercent = Math.round(packCapacity.remaining_capacity_mah * 100 / packCapacity.full_capacity_mah);
  writeCapacity(element("soc-write"), { capacity: null, stateOfChargePercent: percent },
    [["SOC (sets the remaining capacity)", oldPercent + " %", percent + " %"]]);
};

element("clock-set").onclick = async () => {
  if (!isRunningPackConnected()) return;
  const button = element("clock-set");
  const time = pcClockTime();
  setButtonBusy(button, true);
  const resultText = element("clock-result");
  try {
    const report = await invoke("set_clock", { time });
    showClock(report.after);
    resultText.textContent = `${report.before} → ${report.after}`;
  } catch (error) {
    resultText.textContent = String(error);
    log("Error: " + error);
  }
  setButtonBusy(button, false);
};

const CONTROL_WARNINGS = {
  ChargeMosfetOff: "The pack stops taking charge until it is switched on again.",
  DischargeMosfetOff: "The pack stops giving power: anything it supplies switches off.",
  Sleep: "The pack goes to sleep and stops answering until it is woken (button or charger).",
  SystemLockOn: "The BMS locks itself (\"BMS locked\") and may switch its output off until it is unlocked again.",
  SystemLockOff: "Clears \"BMS locked\". Fix the alarm that caused it first.",
  ClearHistory: "Every record in the pack's history log is deleted. Read and export it first.",
};

for (const button of document.querySelectorAll("[data-action]")) {
  button.onclick = async () => {
    if (!isRunningPackConnected()) return;
    const action = button.dataset.action;
    const title = `${button.closest(".row").querySelector(".control-label")?.textContent ?? ""} ${button.textContent}`.trim();
    const isConfirmed = await askSettingsConfirmation(`${title}?`, [], CONTROL_WARNINGS[action] ?? "Sent once to the pack.", title);
    if (!isConfirmed) return log(`${title} cancelled.`);
    setButtonBusy(button, true);
    try {
      await invoke("run_control_action", { action });
    } catch (error) {
      log("Error: " + error);
    }
    setButtonBusy(button, false);
  };
}

for (const [kind, name] of [["Bms", "bms"], ["Pack", "pack"]]) {
  const button = element(`serial-number-${name}-write`);
  button.onclick = async () => {
    if (!isRunningPackConnected()) return;
    const serialNumber = element(`serial-number-${name}`).value.trim();
    if (!serialNumber) return log("Type the serial number first.");
    const label = kind === "Bms" ? "BMS SN" : "Pack SN";
    const isConfirmed = await askSettingsConfirmation(`Write the ${label}?`,
      [[label, kind === "Pack" ? connectedBattery.serial_number : "?", serialNumber]],
      "Read back afterwards. Backups and logs use the pack SN.", "Write to battery");
    if (!isConfirmed) return log("Serial number write cancelled.");
    setButtonBusy(button, true);
    try {
      await invoke("write_serial_number", { kind, serialNumber });
    } catch (error) {
      log("Error: " + error);
    }
    setButtonBusy(button, false);
  };
}

function addHistoryRow(record) {
  historyCount += 1;
  historyStatus.textContent = `${historyCount} record(s)…`;
  if (historyBody.rows.length >= HISTORY_TABLE_LIMIT) return;
  const cells = record.cell_voltages_mv;
  const row = historyBody.insertRow();
  for (const text of [
    record.index,
    record.time,
    (record.pack_voltage_mv / 1000).toFixed(2) + " V",
    (record.current_ma / 1000).toFixed(2) + " A",
    ampereHours(record.remaining_capacity_mah) + " Ah",
    cells.length ? `${Math.min(...cells)} / ${Math.max(...cells)} mV` : "",
    record.alarms.join(", ") + (record.is_boot_record ? " (boot)" : ""),
  ]) row.insertCell().textContent = text;
}

listen("history-record", event => addHistoryRow(event.payload));

historyReadButton.onclick = async () => {
  if (!isRunningPackConnected()) return;
  historyBody.innerHTML = "";
  historyCount = 0;
  setButtonBusy(historyReadButton, true);
  historyStopButton.hidden = false;
  historyStatus.textContent = "Reading (about 4 records a second)…";
  try {
    const count = await invoke("read_history");
    historyStatus.textContent = `${count} record(s) read` +
      (count > HISTORY_TABLE_LIMIT ? `, the first ${HISTORY_TABLE_LIMIT} shown; Export CSV has them all.` : ".");
  } catch (error) {
    historyStatus.textContent = String(error);
    log("Error: " + error);
  }
  historyStopButton.hidden = true;
  setButtonBusy(historyReadButton, false);
};

historyStopButton.onclick = () => invoke("stop_history_read");

element("history-export").onclick = async () => {
  try {
    log(`History exported: ${await invoke("export_history_csv", { utcOffsetMinutes: utcOffsetMinutes() })}`);
  } catch (error) {
    log("Export failed: " + error);
  }
};

// --- Padlock: one unlock for the whole app ---

const ACCESS_RANK = { Locked: 0, Technician: 1, Admin: 2 };
const ACTIVITY_REPORT_INTERVAL_MS = 30_000;
const padlockButton = element("padlock");
const unlockDialog = element("unlock-dialog");
const unlockPassword = element("unlock-password");
const unlockError = element("unlock-error");
const passwordDialog = element("password-dialog");
const passwordError = element("password-error");

let accessLevel = "Locked";
/** Buttons a running job has disabled stay disabled whatever the access level. */
const busyButtons = new Set();
let lastActivityReport = 0;

function isAllowed(requiredLevel) {
  return ACCESS_RANK[accessLevel] >= ACCESS_RANK[requiredLevel];
}

/** `data-access="technician"` or `"admin"` on a button; "Locked" (always allowed) without one. */
function requiredLevelOf(button) {
  return { technician: "Technician", admin: "Admin" }[button.dataset.access] ?? "Locked";
}

/** `data-show="technician"` or `"admin"` on any element (tabs, panels): the level needed to see it. */
function shownLevelOf(item) {
  return { technician: "Technician", admin: "Admin" }[item.dataset.show] ?? "Locked";
}

/** Hides every `data-access` button and `data-show` element the current level may not use, so end
 *  customers (no password) see only the live data and the wake-up button. */
function showAccess(status) {
  const wasUnlocked = accessLevel !== "Locked";
  accessLevel = status.level;
  const isUnlocked = accessLevel !== "Locked";
  if (wasUnlocked && !isUnlocked) log("Locked (30 minutes without use, or locked by hand).");
  element("padlock-label").textContent = isUnlocked ? accessLevel : "Locked";
  padlockButton.classList.toggle("unlocked", isUnlocked);
  padlockButton.title = isUnlocked
    ? `Click to lock. Locks by itself after ${Math.ceil(status.seconds_until_lock / 60)} min without use.`
    : "Service passwords: Technician for firmware, Admin for settings";
  for (const button of document.querySelectorAll("[data-access]")) {
    const requiredLevel = requiredLevelOf(button);
    const allowed = isAllowed(requiredLevel);
    button.hidden = !allowed;
    button.disabled = !allowed || busyButtons.has(button);
  }
  for (const item of document.querySelectorAll("[data-show]")) item.hidden = !isAllowed(shownLevelOf(item));
  const activeTab = document.querySelector(".tab.active");
  if (activeTab?.hidden) showTab("live");
  updateRescueBanner();
}

function setButtonBusy(button, isBusy) {
  if (isBusy) busyButtons.add(button); else busyButtons.delete(button);
  button.disabled = isBusy || !isAllowed(requiredLevelOf(button));
}

padlockButton.onclick = async () => {
  if (accessLevel !== "Locked") return showAccess(await invoke("lock"));
  unlockPassword.value = "";
  unlockError.textContent = "";
  unlockDialog.showModal();
  unlockPassword.focus();
};

element("unlock-form").onsubmit = async event => {
  event.preventDefault();
  try {
    showAccess(await invoke("unlock", { password: unlockPassword.value }));
    unlockDialog.close();
  } catch (error) {
    unlockError.textContent = String(error);
    unlockPassword.select();
  }
  unlockPassword.value = "";
};

element("unlock-cancel").onclick = () => unlockDialog.close();

element("open-password-dialog").onclick = () => {
  unlockDialog.close();
  for (const input of [element("new-password"), element("repeat-password")]) input.value = "";
  passwordError.textContent = isAllowed("Admin") ? "" : "Unlock as Admin first.";
  passwordDialog.showModal();
};

element("password-form").onsubmit = async event => {
  event.preventDefault();
  const newPassword = element("new-password").value;
  if (newPassword !== element("repeat-password").value) {
    passwordError.textContent = "The two passwords are not the same.";
    return;
  }
  try {
    await invoke("change_password", { level: element("password-level").value, newPassword });
    passwordDialog.close();
  } catch (error) {
    passwordError.textContent = String(error);
  }
};

element("password-cancel").onclick = () => passwordDialog.close();

/** Clicks and keys keep the app unlocked; told to the backend at most every 30 s. */
async function reportActivity() {
  if (accessLevel === "Locked" || Date.now() - lastActivityReport < ACTIVITY_REPORT_INTERVAL_MS) return;
  lastActivityReport = Date.now();
  showAccess(await invoke("record_activity"));
}

document.addEventListener("pointerdown", reportActivity, true);
document.addEventListener("keydown", reportActivity, true);
setInterval(async () => showAccess(await invoke("get_access_status")), ACTIVITY_REPORT_INTERVAL_MS);

// --- Recovery ---

listen("log", event => log(event.payload));
listen("progress", event => { progressBar.value = event.payload; });
listen("scan-update", event => showScanUpdate(event.payload));
listen("connection", event => showConnection(event.payload));
listen("live-data", event => showLiveData(event.payload));
listen("live-error", event => showLiveError(event.payload));
listen("cell-limits", event => {
  cellLimits = event.payload;
  if (!cellLimits) log("Could not read the cell voltage limits (D1/D3); cells are coloured without them.");
  refreshRescueStatus().catch(error => log("Error: " + error));
});
listen("csv-recording", event => showCsvRecording(event.payload));
listen("catch-status", event => showCatchStatus(event.payload));
element("refresh").onclick = refreshPorts;

const firmwareCheckList = element("firmware-checks");

/** Shows the file checks as a green/red list; OTA files are unwrapped, anything unsafe is refused. */
async function showFirmwareChecks() {
  firmwareCheckList.innerHTML = "";
  const file = fileInput.files[0];
  if (!file) return null;
  const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
  const check = await invoke("check_firmware_file", { fileName: file.name, bytes });
  for (const item of check.items) {
    const row = document.createElement("li");
    row.className = item.is_ok ? "ok" : "refused";
    row.textContent = `${item.is_ok ? "✓" : "✗"} ${item.name}: ${item.detail}`;
    firmwareCheckList.appendChild(row);
  }
  const summary = document.createElement("li");
  summary.className = check.is_usable ? "ok" : "refused";
  summary.textContent = check.is_usable
    ? `Usable: ${check.image_length} bytes to send, version ${check.version ?? "?"}, SHA-256 ${check.image_sha256}`
    : "Refused: this file will not be sent.";
  firmwareCheckList.appendChild(summary);
  return { check, bytes };
}

fileInput.onchange = () => showFirmwareChecks().catch(error => log("Error: " + error));

// --- Firmware: normal update ---

const updateFirmwareButton = element("update-firmware");

function showUpdateBattery() {
  element("update-battery").textContent = connectedBattery
    ? `${describeBattery(connectedBattery)}${connectedBattery.state === "InBootloader" ? " (in the bootloader: the upload starts straight away)" : ""}`
    : "Connect to the battery first.";
}

updateFirmwareButton.onclick = async () => {
  const file = fileInput.files[0];
  if (!connectedBattery) return log("Connect to the battery first.");
  if (!file) return log("Pick an app file first.");
  setButtonBusy(updateFirmwareButton, true);
  try {
    const { check, bytes } = await showFirmwareChecks();
    if (!check.is_usable) throw "file refused, nothing sent (see the red lines).";
    const question = `Update ${describeBattery(connectedBattery)} to version ${check.version ?? "?"} (${file.name})?\n\n`
      + "Keep the battery powered and the cable in until it says DONE.";
    if (!confirm(question)) return;
    const isDone = await invoke("update_firmware", { fileName: file.name, bytes });
    if (isDone) log("Reconnect to check the new version.");
  } catch (error) {
    log("Error: " + error);
  } finally {
    setButtonBusy(updateFirmwareButton, false);
  }
};

// --- Firmware: recovery ---

repairButton.onclick = async () => {
  const file = fileInput.files[0];
  if (!portSelect.value || !file) return log("Pick a COM port and an app file first.");
  setButtonBusy(repairButton, true);
  try {
    const { check, bytes } = await showFirmwareChecks();
    if (!check.is_usable) throw "file refused, nothing sent (see the red lines).";
    log(`File: ${file.name}`);
    await invoke("repair", { portName: portSelect.value, fileName: file.name, bytes });
  } catch (error) {
    log("Error: " + error);
  }
  setButtonBusy(repairButton, false);
};

// --- Recovery: bootloader console ---

const consoleStatus = element("console-status");
// Console replies, sweep lines and recovery output all go to the same log under the console.
const consoleWrite = log;

function readHexByte(inputId) {
  const value = parseInt(element(inputId).value.trim(), 16);
  if (!(value >= 0 && value <= 255)) throw `${element(inputId).value || "(empty)"} is not a hex byte (00–FF)`;
  return value;
}

function consoleTimeout() {
  return Math.max(50, Number(element("console-timeout").value) || 1000);
}

/** Runs one console call with its button busy; the reply line goes to the console log. */
async function runConsoleCall(button, call) {
  setButtonBusy(button, true);
  try {
    const line = await call();
    if (line) consoleWrite(line);
  } catch (error) {
    consoleWrite("Error: " + error);
  } finally {
    setButtonBusy(button, false);
  }
}

function sendConsoleCommand(button, command, dataHex) {
  return runConsoleCall(button, () => invoke("console_send_command", { command, dataHex, timeoutMs: consoleTimeout() }));
}

/** The 0x62 length or a 0x63 block from the chosen file (OTA unwrapped). */
async function readConsoleFileData(offset) {
  const file = fileInput.files[0];
  if (!file) throw "pick an app file first";
  const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
  return invoke("console_file_data", { fileName: file.name, bytes, offset });
}

element("console-open").onclick = event => runConsoleCall(event.target, async () => {
  if (!portSelect.value) throw "pick a COM port first";
  const text = await invoke("console_open", { portName: portSelect.value, baudRate: Number(element("console-baud").value) });
  consoleStatus.textContent = `Open: ${portSelect.value} at ${element("console-baud").value} baud.`;
  return text;
});

element("console-close").onclick = async () => {
  await invoke("console_close");
  consoleStatus.textContent = "Closed.";
  consoleWrite("Console closed.");
};

element("console-send").onclick = event => runConsoleCall(event.target, () => invoke("console_send_command", {
  command: readHexByte("console-command"),
  dataHex: element("console-data").value,
  timeoutMs: consoleTimeout(),
}));

for (const presetButton of document.querySelectorAll(".console-preset")) {
  presetButton.onclick = () => sendConsoleCommand(presetButton, parseInt(presetButton.dataset.command, 16), "");
}

element("console-preset-length").onclick = event => runConsoleCall(event.target, async () => {
  const { length_hex } = await readConsoleFileData(0);
  return invoke("console_send_command", { command: 0x62, dataHex: length_hex, timeoutMs: Math.max(consoleTimeout(), 5000) });
});

element("console-preset-block").onclick = event => runConsoleCall(event.target, async () => {
  const { block_hex } = await readConsoleFileData(Number(element("console-block-offset").value) || 0);
  return invoke("console_send_command", { command: 0x63, dataHex: block_hex, timeoutMs: Math.max(consoleTimeout(), 15000) });
});

element("console-flush").onclick = event => runConsoleCall(event.target, () =>
  invoke("console_send_raw", { bytesHex: "FF".repeat(140), timeoutMs: consoleTimeout() }));

element("console-send-raw").onclick = event => runConsoleCall(event.target, () =>
  invoke("console_send_raw", { bytesHex: element("console-raw").value, timeoutMs: consoleTimeout() }));

element("sweep-start").onclick = event => runConsoleCall(event.target, async () => {
  const plan = {
    first_command: readHexByte("sweep-first"),
    last_command: readHexByte("sweep-last"),
    data: Array.from(element("console-data").value.replace(/[\s,]/g, "").match(/../g) ?? [], pair => parseInt(pair, 16)),
    is_known_skipped: element("sweep-skip-known").checked,
    is_handshake_between: element("sweep-handshake").checked,
    timeout_ms: consoleTimeout(),
  };
  if (plan.data.some(Number.isNaN)) throw "the data is not hex";
  consoleWrite(`Sweep ${plan.first_command.toString(16).toUpperCase()}–${plan.last_command.toString(16).toUpperCase()} started.`);
  await invoke("console_sweep", { plan });
});

element("sweep-stop").onclick = () => invoke("console_stop");
element("console-clear").onclick = () => { element("recovery-log").textContent = ""; };

// --- Low-voltage rescue ---

const rescueStartButton = element("rescue-start");
const rescueBanner = element("rescue-banner");
const rescueRestoreButton = element("rescue-restore");
const oneClickUnlockButton = element("one-click-unlock");
/** The rescue backup of the connected pack that still needs a restore, or null. */
let rescueStatus = null;

function formatVolts(millivolts, decimals) {
  return (millivolts / 1000).toFixed(decimals) + " V";
}

function describeRestoreTarget(status) {
  return `lowest cell above ${formatVolts(status.restore_above_cell_voltage_mv, 3)} and pack above ${formatVolts(status.restore_above_pack_voltage_mv, 2)}`;
}

function isChargedEnoughToRestore() {
  if (!rescueStatus || !lastLiveData) return false;
  const lowestCellVoltage_mV = lastLiveData.analog.cell_voltages_mv[lastLiveData.lowest_cell_index];
  return lowestCellVoltage_mV > rescueStatus.restore_above_cell_voltage_mv
    && lastLiveData.analog.pack_voltage_mv > rescueStatus.restore_above_pack_voltage_mv;
}

/** Shows the yellow banner while rescue limits are active; Restore is greyed out until the pack is charged. */
function updateRescueBanner() {
  rescueBanner.hidden = rescueStatus === null;
  if (!rescueStatus) return;
  const isReady = isChargedEnoughToRestore();
  const what = rescueStatus.has_backup
    ? `Rescue limits active (since ${rescueStatus.saved_at})`
    : "Under-voltage limits are lower than normal and there is no backup (Restore writes safe defaults)";
  element("rescue-banner-text").textContent = isReady
    ? `${what}. The pack is charged: restore the normal limits now.`
    : `${what}: charge the battery, then restore after charging (${describeRestoreTarget(rescueStatus)}).`;
  rescueRestoreButton.disabled = !isReady || busyButtons.has(rescueRestoreButton);
  rescueRestoreButton.title = isReady ? "" : "Charge first: " + describeRestoreTarget(rescueStatus);
}

/** Looks for a rescue backup of the connected pack (no serial I/O). */
async function refreshRescueStatus() {
  rescueStatus = connectedBattery?.state === "AppRunning"
    ? await invoke("get_rescue_status", { cellUnderVoltageProtectMv: cellLimits?.under_voltage.protect_mv ?? null })
    : null;
  updateRescueBanner();
}

function describeWriteFailure(report) {
  const failed = report.results.find(result => result.problem || !result.does_read_back_match);
  return failed ? `${failed.title}: ${failed.problem ?? "read-back differs"}` : "not every group was written";
}

rescueStartButton.onclick = async () => {
  if (connectedBattery?.state !== "AppRunning") return log("Connect to a running pack first.");
  setButtonBusy(rescueStartButton, true);
  try {
    const { pack, plan } = await invoke("plan_low_voltage_rescue");
    const rows = plan.changes.flatMap(change => change.field_changes.map(fieldChange => [
      `${change.title}: ${fieldChange.label}`, `${fieldChange.old_value.toFixed(3)} ${fieldChange.unit}`, `${fieldChange.new_value.toFixed(3)} ${fieldChange.unit}`,
    ]));
    const note = `Now: lowest cell ${formatVolts(plan.lowest_cell_voltage_mv, 3)}, pack ${formatVolts(plan.pack_voltage_mv, 2)}. `
      + "A copy of every setting on the battery is saved first, then each group is written in this order and read back. "
      + `Charge the battery now. Press Restore normal limits when the ${describeRestoreTarget(plan)}.`;
    const isConfirmed = await askSettingsConfirmation(`Low battery rescue on ${pack}?`, rows, note, "Write rescue limits");
    if (!isConfirmed) return log("Rescue cancelled.");
    const report = await invoke("run_low_voltage_rescue", { utcOffsetMinutes: utcOffsetMinutes() });
    log(report.is_complete
      ? `Rescue limits written and read back. Charge the battery now. Old limits: ${report.backup_path}`
      : `Rescue stopped: ${describeWriteFailure(report)}. ${report.backup_path ? "Old limits: " + report.backup_path : "Nothing was changed."}`);
  } catch (error) {
    log("Rescue: " + error);
  } finally {
    setButtonBusy(rescueStartButton, false);
    await refreshRescueStatus().catch(error => log("Error: " + error));
  }
};

/** One click, no password and no confirm box: lowers the under-voltage limits just below the
 *  present voltage and switches both MOSFETs on. Everything it does goes to the log. */
oneClickUnlockButton.onclick = async () => {
  if (connectedBattery?.state !== "AppRunning") return log("Connect to a running pack first.");
  setButtonBusy(oneClickUnlockButton, true);
  try {
    const report = await invoke("lower_limits_and_switch_mosfets_on", { utcOffsetMinutes: utcOffsetMinutes() });
    const limits = report.limits
      ? (report.limits.is_complete
        ? `Limits lowered and read back (old limits: ${report.limits.backup_path}).`
        : `Limits stopped: ${describeWriteFailure(report.limits)}. ${report.limits.backup_path ? "Old limits: " + report.limits.backup_path : "Nothing was changed."}`)
      : report.limits_note;
    const output = report.switch_on_problem ? `Output NOT switched on: ${report.switch_on_problem}` : "Both MOSFETs switched on.";
    log(`One-click unlock on ${report.pack}: ${limits} ${output}`);
  } catch (error) {
    log("One-click unlock: " + error);
  } finally {
    setButtonBusy(oneClickUnlockButton, false);
    await refreshRescueStatus().catch(error => log("Error: " + error));
  }
};

rescueRestoreButton.onclick = async () => {
  if (!rescueStatus) return;
  const source = rescueStatus.has_backup
    ? `the limits saved in ${rescueStatus.backup_path}`
    : "safe default limits (cell protect 2.80 V, recover 2.90 V; pack 44.8 / 46.4 V; 2nd level 2.40 / 38.4 V; sleep 3.15 V), because no backup was found";
  const isConfirmed = await askSettingsConfirmation("Restore the normal limits?", [],
    `Writes back ${source}, in reverse order, each read back.`, "Restore");
  if (!isConfirmed) return log("Restore cancelled.");
  setButtonBusy(rescueRestoreButton, true);
  try {
    const report = await invoke("restore_normal_limits");
    log(report.is_complete ? "Normal limits restored and read back." : `Restore stopped: ${describeWriteFailure(report)}. Press Restore again.`);
  } catch (error) {
    log("Restore: " + error);
  } finally {
    setButtonBusy(rescueRestoreButton, false);
    await refreshRescueStatus().catch(error => log("Error: " + error));
  }
};

const refreshPortsQuietly = () => refreshPorts().catch(error => log("Ports: " + error));
element("advanced").addEventListener("toggle", refreshPortsQuietly);
window.addEventListener("focus", refreshPortsQuietly);

refreshPorts().then(selectLastUsedPort).catch(error => log("Ports: " + error));
invoke("get_access_status").then(showAccess);

// --- Self-update: one portable exe, replaced in place (never a second install) ---
const updateBanner = element("update-banner");
const updateInstallButton = element("update-install");
const showUpdateIfAvailable = async () => {
  try {
    const check = await invoke("check_for_update");
    if (!check.is_update_available) return;
    element("update-text").textContent = `Version ${check.latest_version} is available (you have ${check.current_version}).`;
    updateBanner.hidden = false;
  } catch (error) {
    console.log("Update check: " + error); // offline is fine
  }
};
updateInstallButton.onclick = async () => {
  setButtonBusy(updateInstallButton, true);
  try {
    await invoke("install_update"); // the app restarts on success
  } catch (error) {
    log("Update: " + error);
    setButtonBusy(updateInstallButton, false);
  }
};
element("update-later").onclick = () => { updateBanner.hidden = true; };
showUpdateIfAvailable();
