const $ = (id) => document.getElementById(id);
// Writing equal text still replaces the node and repeats layout and paint.
function setText(id, text) {
  if ($(id).textContent !== text) $(id).textContent = text;
}
let token, timer, lastStatus, countdown, deadline;
let session = 0,
  statusRequest = 0,
  editorRequest = 0,
  probeRequest = 0;
let page = "overview",
  edit,
  modal,
  saving = false,
  dirty = false;
const zone = $("timezone");
let localZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
const localOptions = [];
for (const select of [zone, $("prefZone")]) {
  const option = new Option(`Local (${localZone})`, "");
  localOptions.push(option);
  select.add(option);
  select.add(new Option("UTC", "UTC"));
  for (const name of Intl.supportedValuesOf?.("timeZone") ?? [])
    select.add(new Option(name.replaceAll("_", " "), name));
}
try {
  zone.value = localStorage.getItem("wnc.timeZone") || "";
  if (zone.selectedIndex < 0) zone.value = "";
} catch {
  // Storage may be disabled in this browser.
}
zone.onchange = () => {
  if (lastStatus) show(lastStatus);
  try {
    localStorage.setItem("wnc.timeZone", zone.value);
  } catch {
    // Keep the selection for this page only.
  }
};
const clockOptions = {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hourCycle: "h23",
  timeZoneName: "short",
};
// Building a formatter costs far more than using one, so keep the last few.
// Keep local and explicit zones separate. Some browsers report a local
// zone name that they cannot accept as an explicit timeZone.
const formatters = new Map();
let localZoneRead = -Infinity;
function formatter(options, select = zone) {
  if (performance.now() - localZoneRead >= 1000) {
    const current = Intl.DateTimeFormat().resolvedOptions().timeZone;
    if (current !== localZone) {
      localZone = current;
      formatters.clear();
      for (const option of localOptions) option.text = `Local (${current})`;
    }
    localZoneRead = performance.now();
  }
  const key = JSON.stringify([select.value, options]);
  if (!formatters.has(key)) {
    if (formatters.size === 12) formatters.clear();
    formatters.set(key, new Intl.DateTimeFormat("en-US", { timeZone: select.value || undefined, ...options }));
  }
  return formatters.get(key);
}
function formatDate(timestamp, select = zone) {
  const date = new Date(timestamp);
  return (
    formatter({ dateStyle: "medium" }, select).format(date) +
    " · " +
    formatter(clockOptions, select).format(date)
  );
}
$("prefZone").onchange = () => {
  $("timePreview").textContent = formatDate(Date.now(), $("prefZone"));
};
for (const m of [15, 60, 360, 720, 1440]) {
  $("range" + m).onclick = () => {
    minutes = m;
    renderHistory(lastStatus);
  };
}
window.onresize = document.onvisibilitychange = () => {
  if (lastStatus && page === "overview") renderHistory(lastStatus);
};
const labels = {
  online: "Online",
  calibrating: "Calibrating",
  on_battery: "On battery",
  low_battery: "Low battery",
  forced_shutdown: "Forced shutdown",
  unknown: "Unknown",
  idle: "Idle",
  pending: "Pending",
  awaiting_metric: "Awaiting UPS reading",
  shutdown: "Shutdown requested",
  sleep: "Sleep requested",
  hibernate: "Hibernation requested",
  dry_run: "Would shut down",
  sent: "Sent",
  local_error: "Power action failed",
};
async function api(path, body) {
  if (!token && path !== "login") throw Error("Sign in again.");
  const response = await fetch("/api/" + path, {
    redirect: "error",
    signal: AbortSignal.timeout(8000),
    method: body ? "PUT" : "GET",
    headers: {
      ...(token ? { Authorization: "Bearer " + token } : {}),
      "Content-Type": "application/json",
    },
    body: body ? JSON.stringify(body) : undefined,
  });
  if (!response.ok) {
    throw Error((await response.text()) || "Check your configuration.");
  }
  return response.json();
}
function updateCountdown() {
  const seconds = Math.ceil((deadline - performance.now()) / 1000);
  const label = lastStatus.state.power === "unknown" ? "Contact loss" : "Pending";
  setText("action", seconds > 0 ? label + " · " + seconds + "s" : "Awaiting next poll");
  if (lastStatus.controls) {
    const action = lastStatus.rules.action ?? "shutdown";
    const label = { shutdown: "Shutdown", hibernate: "Hibernate", sleep: "Sleep" }[action];
    setText("countdownLabel", (lastStatus.dry_run ? "Dry run · " : "") + label +
      (seconds > 0 ? " in " + seconds + "s" : " · Awaiting next poll"));
    $("remaining").max = lastStatus.rules.delay_seconds + (lastStatus.controls.extended ? 60 : 0);
    $("remaining").value = Math.max(0, seconds);
    $("extend").disabled = seconds <= 0 || changingCountdown || lastStatus.controls.extended;
    $("expedite").disabled = seconds <= 0 || changingCountdown;
  }
  if (seconds <= 0) clearInterval(countdown);
}
function sourceName(nut) {
  return nut.ups + " @ " + nut.host + ":" + nut.port;
}

function showMonitors(data) {
  const extra = data.additional ?? [];
  $("monitors").hidden = !extra.length;
  const list = $("monitorList");
  const sources = JSON.stringify(extra.map(sourceName));
  if (list.sources !== sources) {
    list.sources = sources;
    list.replaceChildren();
    for (const nut of extra) {
      const source = sourceName(nut);
      const row = document.createElement("div");
      const device = document.createElement("button");
      const history = document.createElement("button");
      device.type = history.type = "button";
      device.className = "pointer monitorName";
      device.textContent = source;
      device.onclick = () => openView("device", null, source);
      history.className = "pointer";
      history.textContent = "History";
      history.setAttribute("aria-label", "History for " + source);
      history.onclick = () => openView("archive", null, source);
      row.append(device, document.createElement("b"), document.createElement("span"), history);
      list.append(row);
    }
  }
  extra.forEach(({state, nut_error}, i) => {
    const [, power, metrics] = list.children[i].children;
    power.textContent = labels[state.power];
    power.className = state.power === "online" ? "healthy" : "problem";
    const seconds = state.runtime_seconds;
    const duration = seconds == null ? "—" : seconds < 60 ? seconds + " sec" : Math.floor(seconds / 60) + " min";
    const pct = value => value == null ? "—" : value + "%";
    metrics.textContent = nut_error || (state.sampled_at
      ? "Charge " + pct(state.battery_percent) + " · Runtime " + duration + " · Load " + pct(state.load_percent)
      : "No current UPS data");
  });
}

function show(data, requestedAt) {
  if (requestedAt !== undefined) {
    clearInterval(countdown);
    if (data.action === "pending") {
      // The monitor and browser run on this PC. Subtract only time since
      // status generation, bounded by the round trip in case the clock moved.
      const now = performance.now();
      const age = Number.isFinite(data.generated_at_ms)
        ? Math.min(now - requestedAt, Math.max(0, Date.now() - data.generated_at_ms))
        : 0;
      deadline = now + data.remaining_seconds * 1000 - age;
      countdown = setInterval(updateCountdown, 250);
    }
  }
  if (requestedAt !== undefined && !data.history_keep) fullHistoryAt = requestedAt + 300000;
  lastStatus = data;
  $("archiveFailure").hidden = data.archive_available !== false;
  if (data.updates) showUpdates(data.updates);
  const state = data.state;
  const primary = data.additional?.length ? "This PC · " + sourceName(data) : data.ups + " @ " + data.host;
  for (const id of ["source", "serverSource"]) setText(id, primary);
  showMonitors(data);
  for (const id of ["power", "serverState"]) setText(id, labels[state.power]);
  for (const id of ["indicator", "serverPower"]) $(id).classList.toggle("alert", state.power !== "online");
  setText("sample", state.sampled_at
    ? "Updated " + formatDate(state.sampled_at)
    : data.nut_error || "No current UPS data");
  $("charge").style.width = (state.battery_percent ?? 0) + "%";
  const seconds = state.runtime_seconds;
  for (const [id, value, unit] of [
    ["battery", state.battery_percent, "%"],
    ["load", state.load_percent, "%"],
    [
      "runtime",
      seconds == null || seconds < 60 ? seconds : Math.floor(seconds / 60),
      seconds < 60 ? " sec" : " min",
    ],
  ]) {
    if ($(id).textContent === (value == null ? "—" : value + unit)) continue;
    $(id).textContent = value == null ? "—" : String(value);
    if (value != null) {
      const suffix = document.createElement("small");
      suffix.textContent = unit;
      $(id).append(suffix);
    }
  }
  const ordinary = data.rules.action ?? "shutdown";
  setText("rulesTitle", ({sleep:"Sleep", hibernate:"Hibernate", shutdown:"Shutdown"})[ordinary] + " rules");
  setText("mode", data.dry_run ? "Dry run" : "Live");
  $("mode").classList.toggle("live", !data.dry_run);
  $("countdown").hidden = !data.controls;
  if (data.action === "pending") updateCountdown();
  else if (state.power === "on_battery" && ordinary !== "shutdown" && data.action === "dry_run") {
    setText("action", "Would " + ordinary);
  } else setText("action", labels[data.action]);
  setText("failure", data.shutdown_error ? "Power action failed · " + data.shutdown_error : "");
  $("warning").hidden = data.dry_run || data.force;
  $("forceSummary").hidden = !data.force;
  for (const key of criteria) {
    const value = data.rules[key];
    $(key + "Summary").hidden = value == null;
    const [scale, unit] = units(key, value);
    setText(key + "Value", value / scale + (unit === "%" ? "%" : " " + unit));
  }
  if (page === "device") showDevice(data);
  if (page === "diagnostics") {
    showHealth(data);
    if (!diagnostics && !$("diagnosticStatus").textContent) loadDiagnostics();
  }
  if (page === "overview") renderHistory(data);
  if (page === "prefs") $("prefZone").onchange();
}
let changingCountdown = false;
async function changeCountdown(choice) {
  const current = session, controls = lastStatus?.controls;
  if (!controls || changingCountdown) return;
  if (choice === "now" && !lastStatus.dry_run &&
      !confirm("Request " + lastStatus.rules.action + " now if the UPS still qualifies?")) return;
  changingCountdown = true;
  updateCountdown();
  try {
    const start = performance.now();
    const data = await api("countdown", { id: controls.id, choice });
    if (current === session && controls.id === lastStatus?.controls?.id) {
      show(data, start);
      $("notice").textContent = "";
    }
  } catch (error) {
    if (current === session) $("notice").textContent = error.message;
  } finally {
    changingCountdown = false;
    if (current === session) await refresh();
  }
}
$("extend").onclick = () => changeCountdown("extend");
$("expedite").onclick = () => changeCountdown("now");

// Only extend the status actually shown. A late response cannot change the
// next request's cursor. Refresh the full snapshot every five minutes.
let fullHistoryAt = 0;
async function fetchStatus() {
  const base = lastStatus;
  const cursor = performance.now() < fullHistoryAt ? base?.history_cursor : "";
  const variables = page === "device" ? "variables=true&" + (selectedDevice ? "source=" + encodeURIComponent(selectedDevice) + "&" : "") : "";
  const data = await api("status?" + variables + "since=" + (cursor ?? ""));
  if (data.history_keep) {
    const [start, end] = data.history_keep;
    data.history = base.history.filter((p) => p.at >= start && p.at < end).concat(data.history);
  }
  return data;
}

async function refresh() {
  clearTimeout(timer);
  const request = ++statusRequest;
  const requestedAt = performance.now();
  try {
    const data = await fetchStatus();
    if (request !== statusRequest) return;
    show(data, requestedAt);
    timer = setTimeout(refresh, 3000);
  } catch {
    if (request !== statusRequest) return;
    session++;
    clearDiagnostics();
    clearDeviceReading();
    clearInterval(countdown);
    token = undefined;
    lastStatus = undefined;
    if (modal) $(modal).close();
    $("passwordDialog").close();
    $("dashboard").hidden = true;
    if ($("logout").hidden) {
      $("reconnect").hidden = false;
    } else {
      $("login").hidden = false;
      $("error").textContent = "Disconnected. Check the monitor and sign in again.";
    }
  }
}
$("login").onsubmit = async (event) => {
  event.preventDefault();
  return signIn(false);
};
async function signIn(passwordless) {
  const current = ++session;
  try {
    const length = Array.from($("token").value).length;
    if (!$("codeRow").hidden && (length < 12 || length > 256)) throw Error("Use a password of 12–256 characters.");
    const result = await api("login", passwordless ? {} : {
      password: $("token").value,
      code: $("codeRow").hidden ? undefined : $("code").value,
    });
    if (current !== session) return;
    token = result.token;
    $("code").value = "";
    $("token").value = "";
    $("logout").hidden = passwordless;
    $("passwordRow").hidden = !passwordless;
    loginMode(false);
    // A save from the disconnected session may commit during sign-in.
    // Do not reveal the dashboard until its status reflects that save.
    let data, requestedAt, request;
    do {
      request = ++statusRequest;
      requestedAt = performance.now();
      data = await fetchStatus();
      if (current !== session) return;
    } while (request !== statusRequest);
    $("error").textContent = "";
    $("login").hidden = $("reconnect").hidden = true;
    $("token").value = "";
    $("dashboard").hidden = false;
    show(data, requestedAt);
    timer = setTimeout(refresh, 3000);
    if (modal) $(modal).showModal();
  } catch (error) {
    if (current === session) {
      if (passwordless) {
        $("reconnect").hidden = false;
        return;
      }
      $("login").hidden = false;
      $("error").textContent = error.message;
    }
  }
}
$("logout").onclick = async () => {
  try { await api("logout", {}); } finally { location.reload(); }
};

function loginMode(reset) {
  $("loginTitle").textContent = reset ? "Reset password" : "Sign in";
  $("passwordLabel").textContent = reset ? "New password (12–256 characters)" : "Password";
  $("token").autocomplete = reset ? "new-password" : "current-password";
  $("token").minLength = reset ? 12 : 1;
  $("codeRow").hidden = !reset;
  $("code").required = reset;
  $("forgot").textContent = reset ? "Back" : "Forgot password?";
  $("forgot").onclick = () => loginMode(!reset);
  $("error").textContent = "";
}
loginMode(false);
async function connect() {
  const current = session;
  $("retry").disabled = true;
  try {
    const passwordless = await api("login");
    if (current !== session) return;
    if (passwordless) return await signIn(true);
    $("reconnect").hidden = true;
    $("login").hidden = false;
  } catch {
    if (current === session) $("reconnect").hidden = false;
  } finally {
    $("retry").disabled = false;
  }
}
$("retry").onclick = connect;
connect();

$("setPassword").onclick = () => {
  $("passwordError").textContent = "";
  $("passwordDialog").showModal();
};
$("passwordCancel").onclick = () => $("passwordDialog").close();
$("passwordDialog").onclose = () => {
  $("newPassword").value = $("confirmPassword").value = "";
};
$("passwordForm").onsubmit = async (event) => {
  event.preventDefault();
  const password = $("newPassword").value;
  const length = Array.from(password).length;
  if (length < 12 || length > 256) {
    $("passwordError").textContent = "Use a password of 12–256 characters.";
    return;
  }
  if (password !== $("confirmPassword").value) {
    $("passwordError").textContent = "Passwords do not match.";
    return;
  }
  const current = session;
  $("passwordSave").disabled = $("passwordCancel").disabled = true;
  $("passwordDialog").oncancel = (event) => event.preventDefault();
  clearTimeout(timer);
  statusRequest++;
  try {
    const result = await api("password", { password });
    if (current !== session) return;
    token = result.token;
    $("passwordRow").hidden = true;
    $("logout").hidden = false;
    $("passwordDialog").close();
    $("notice").textContent = "Dashboard password set";
  } catch (error) {
    $("passwordError").textContent = error.message;
  } finally {
    $("passwordSave").disabled = $("passwordCancel").disabled = false;
    $("passwordDialog").oncancel = null;
    if (current === session) await refresh();
  }
};

for (const [i, day] of ["Sunday","Monday","Tuesday","Wednesday","Thursday","Friday","Saturday"].entries())
  $("weekday").add(new Option(day, i));
$("autoUpdate").onchange = () => {
  $("schedule").hidden = !$("autoUpdate").checked;
  $("updateTime").required = $("autoUpdate").checked;
};
function showUpdates(info) {
  setText("version", "Version " + info.current);
  setText("updateMessage", info.rollback && info.rollback !== info.current
    ? "Version " + info.rollback + " rolled back. " + info.message : info.message);
  $("checkUpdates").disabled = info.busy || !info.supported;
  $("installUpdate").hidden = !info.latest || info.busy;
  $("available").hidden = !info.latest || page === "prefs";
  setText("available", "Version " + info.latest + " available · View updates");
}
async function update(install) {
  if (install && (dirty || !confirm("Restart monitoring to install the latest version? You’ll need to sign in again."))) {
    if (dirty) $("notice").textContent = "Save or cancel changes first.";
    return;
  }
  try { showUpdates(await api("update", { install })); }
  catch (error) { $("notice").textContent = error.message; }
}
$("available").onclick = () => openView("prefs");
$("checkUpdates").onclick = () => update(false);
$("installUpdate").onclick = () => update(true);

const criteria = [
  "battery_below",
  "runtime_below_seconds",
  "on_battery_seconds",
  "delay_seconds",
  "contact_loss_seconds",
];
const minuteRules = ["runtime_below_seconds", "on_battery_seconds"];
function units(key, value) {
  if (key === "battery_below") return [1, "%"];
  if (minuteRules.includes(key) && (value == null || value % 60 === 0)) return [60, "min"];
  return [1, "sec"];
}
function fillRules(config) {
  const rules = config.shutdown;
  $("powerAction").value = rules.action ?? "shutdown";
  $("powerAction").onchange = () => {
    $("suspendWarning").hidden = $("powerAction").value === "shutdown";
  };
  $("powerAction").onchange();
  $("reason").replaceChildren();
  $("reason").add(new Option("Windows default", ""));
  for (const [code, label] of Object.entries(edit.reasons ?? {}))
    $("reason").add(new Option(label + " (" + code + ")", code));
  $("reasonRow").hidden = !Object.keys(edit.reasons ?? {}).length;
  $("reason").value = rules.reason ?? "";
  for (const key of ["dry_run", "force"]) $(key).checked = rules[key];
  for (const key of criteria) {
    const input = $(key),
      value = rules[key];
    const [scale, unit] = units(key, value);
    const suffix = $(key + "Unit");
    if (minuteRules.includes(key)) {
      suffix.value = unit;
      suffix.onchange = () => {
        input.max = suffix.value === "min" ? 10080 : 604800;
      };
    } else suffix.textContent = unit;
    input.min = key === "contact_loss_seconds" ? 2 * config.poll_seconds : 0;
    input.max = key === "battery_below" ? 100 : 604800 / scale;
    input.value = value == null ? "" : value / scale;
    if (key === "delay_seconds") continue;
    const toggle = $(key + "Enabled");
    toggle.checked = value != null;
    input.disabled = !toggle.checked;
    if (minuteRules.includes(key)) suffix.disabled = input.disabled;
    toggle.onchange = () => {
      input.disabled = !toggle.checked;
      if (minuteRules.includes(key)) suffix.disabled = input.disabled;
      if (toggle.checked) input.focus();
    };
  }
}

$("authenticate").onchange = () => {
  $("secondary").disabled = !$("authenticate").checked;
  if ($("secondary").disabled) $("secondary").checked = false;
};

function fillPage(doc, index = 0) {
  edit = doc;
  dirty = false;
  $("notice").textContent = "";
  resetProbe();
  if (page === "configuration") {
    connections = structuredClone([doc.config.nut, ...(doc.config.additional ?? [])]);
    $("poll_seconds").value = doc.config.poll_seconds;
    editTarget(index);
    $("preview").replaceChildren();
    for (const [index, line] of doc.yaml.trimEnd().split("\n").entries()) {
      const row = document.createElement("span");
      const number = document.createElement("em");
      number.textContent = index + 1;
      const split = line.indexOf(":") + 1;
      const value = document.createElement("strong");
      value.textContent = line.slice(split);
      row.append(number, line.slice(0, split), value);
      $("preview").append(row);
    }
  } else if (page === "archive") {
    $("history_days").value = doc.config.history_days || "";
    $("retentionMessage").textContent = "Leave blank to keep all history.";
  } else if (page === "prefs") {
    $("desktopTitle").hidden = $("desktopSettings").hidden = !doc.desktop;
    $("notifications").checked = doc.config.notifications;
    $("power_api_enabled").checked = doc.config.power_api_enabled;
    $("autoUpdate").checked = doc.config.updates?.enabled ?? false;
    $("weekday").value = doc.config.updates?.day ?? 0;
    $("updateTime").value = doc.config.updates?.time ?? "03:00";
    $("autoUpdate").onchange();
    if (lastStatus?.updates) showUpdates(lastStatus.updates);
    $("prefZone").value = zone.value;
    $("prefZone").onchange();
  }
}
function setPage(next) {
  if (page === "device" && next !== page) clearDeviceReading();
  page = next;
  if (lastStatus?.updates) showUpdates(lastStatus.updates);
  for (const [id, nav] of [
    ["overview", "home"],
    ["device", "deviceNav"],
    ["diagnostics", "diagnosticsNav"],
    ["archive", "historyNav"],
    ["configuration", "settings"],
    ["prefs", "preferences"],
  ]) {
    $(id).hidden = page !== id;
    if (page === id) $(nav).setAttribute("aria-current", "page");
    else $(nav).removeAttribute("aria-current");
  }
  if (lastStatus && page === "device") showDevice(lastStatus);
  if (lastStatus && page === "overview") renderHistory(lastStatus);
}
setPage("overview");
async function openView(next, archiveEnd, source) {
  if (saving || modal) return;
  const current = session,
    request = ++editorRequest;
  try {
    const doc = ["overview", "device", "diagnostics"].includes(next) ? null : next === "raw" ? edit : await api("config");
    if (current !== session || request !== editorRequest) return;
    if (dirty && !confirm("Discard unsaved changes?")) return;
    if (next === "editor" || next === "raw") {
      modal = next;
      fillPage(doc);
      if (next === "editor") fillRules(doc.config);
      else $("yaml").value = doc.yaml;
      $(modal + "Problem").textContent = "";
      $(modal).showModal();
    } else {
      if (next === "device") selectedDevice = source ?? "";
      setPage(next);
      fillPage(doc);
      if (next === "device") await refresh();
      if (next === "diagnostics") await loadDiagnostics();
      if (next === "archive") await loadArchive(archiveEnd, source);
    }
  } catch (error) {
    if (current === session && request === editorRequest) $("notice").textContent = error.message;
  }
}
$("diagnosticsNav").onclick = () => openView("diagnostics");
$("deviceNav").onclick = () => openView("device");
$("historyNav").onclick = () => openView("archive");
$("allEvents").onclick = async () => {
  await openView("archive", $("allEvents").archiveEnd);
  if (page === "archive") {
    $("eventSection").focus();
    $("eventSection").scrollIntoView();
  }
};
$("home").onclick = () => openView("overview");
$("settings").onclick = () => openView("configuration");
$("preferences").onclick = () => openView("prefs");
$("rules").onclick = () => openView("editor");
$("editYaml").onclick = () => openView("raw");
$("copy").onclick = async () => {
  try {
    await navigator.clipboard.writeText(edit.yaml);
    $("notice").textContent = "YAML copied";
  } catch {
    $("notice").textContent = "Clipboard unavailable. Select and copy the YAML manually.";
  }
};
let connections, targetIndex;
function editTarget(index) {
  resetProbe();
  targetIndex = index;
  const picker = $("target");
  picker.replaceChildren();
  connections.forEach((nut, i) => {
    const role = i ? "Monitor only" : "This PC";
    picker.add(new Option(role + " · " + (nut.ups ? sourceName(nut) : "New UPS"), String(i)));
  });
  picker.value = String(index);
  $("addUps").disabled = connections.length >= 16;
  $("removeUps").hidden = index === 0;
  $("secondaryRow").hidden = index !== 0;
  setText("intervalLabel", connections.length > 1 ? "Poll interval for all UPS devices (seconds)" : "Poll interval (seconds)");
  const nut = connections[index];
  for (const key of ["host", "port", "ups"]) $(key).value = nut[key];
  $("authenticate").checked = nut.authenticate;
  $("secondary").checked = nut.secondary ?? false;
  updateAuthentication();
}

function updateAuthentication() {
  const {host, port} = readTarget();
  const remote = targetIndex !== 0 && (port !== connections[0].port ||
    host.toLowerCase() !== connections[0].host.toLowerCase());
  $("authLimit").hidden = !remote;
  $("authenticate").disabled = remote;
  if (remote) $("authenticate").checked = false;
  $("authenticate").onchange();
}

function readTarget() {
  const host = $("host").value;
  const original = connections[targetIndex].host;
  return {
    // Keep the existing archive key when only the host's capitalization changes.
    host: original && host.toLowerCase() === original.toLowerCase() ? original : host,
    ups: $("ups").value,
    port: $("port").value === "" ? 3493 : $("port").valueAsNumber,
    authenticate: $("authenticate").checked,
    secondary: targetIndex === 0 && $("secondary").checked,
  };
}

$("target").onchange = () => {
  if (!$("connectionForm").reportValidity()) {
    $("target").value = String(targetIndex);
    return;
  }
  connections[targetIndex] = readTarget();
  editTarget(Number($("target").value));
};
$("addUps").onclick = () => {
  if (!$("connectionForm").reportValidity()) return;
  connections[targetIndex] = readTarget();
  connections.push({ ...connections[targetIndex], ups: "", secondary: false });
  dirty = true;
  editTarget(connections.length - 1);
  $("ups").focus();
};
$("removeUps").onclick = () => {
  if (!targetIndex) return;
  connections.splice(targetIndex, 1);
  dirty = true;
  editTarget(0);
};

// Probe only the visible draft. An incomplete or duplicate name in another
// draft should never redirect discovery or a connection test.
function probeDraft() {
  const { revision, config } = structuredClone(edit);
  updateAuthentication();
  config.nut = readTarget();
  config.additional = [];
  return { revision, config, monitor_only: targetIndex !== 0 };
}

function resetProbe() {
  probeRequest++;
  $("result").className = "";
  $("result").textContent = "";
  $("test").disabled = false;
  $("discover").disabled = false;
  $("devices").hidden = true;
}
$("port").onblur = () => {
  if ($("port").value === "") $("port").value = "3493";
};
$("discover").onclick = async () => {
  if (!$("host").reportValidity() || !$("port").reportValidity()) return;
  resetProbe();
  const request = probeRequest;
  $("discover").disabled = true;
  $("result").textContent = "Searching…";
  try {
    const body = probeDraft();
    body.config.nut.secondary = false;
    const devices = await api("discover", body);
    if (request !== probeRequest) return;
    const entries = Object.entries(devices);
    const list = $("devices");
    list.replaceChildren();
    list.add(new Option("Select a UPS", ""));
    for (const [name, description] of entries)
      list.add(new Option(description ? name + " · " + description : name, name));
    list.hidden = !entries.length;
    $("result").textContent = entries.length ? "" : "No devices found. Enter the UPS name manually.";
    if (entries.length) list.focus();
  } catch (error) {
    if (request === probeRequest) $("result").textContent = error.message;
  } finally {
    if (request === probeRequest) $("discover").disabled = false;
  }
};
$("devices").onchange = () => {
  if (!$("devices").value) return;
  $("ups").value = $("devices").value;
  dirty = true;
  resetProbe();
  $("ups").focus();
};
$("test").onclick = async () => {
  if (!$("connectionForm").reportValidity()) return;
  resetProbe();
  const request = probeRequest;
  $("test").disabled = true;
  $("result").className = "";
  $("result").textContent = "Testing…";
  try {
    await api("test-connection", probeDraft());
    if (request === probeRequest) {
      $("result").className = "success";
      $("result").textContent = "Connection successful";
    }
  } catch (error) {
    if (request === probeRequest) {
      $("result").className = "failure";
      $("result").textContent = error.message;
    }
  } finally {
    if (request === probeRequest) $("test").disabled = false;
  }
};
function draft(kind) {
  const { revision, config } = structuredClone(edit);
  if (kind === "raw") return { revision, yaml: $("yaml").value };
  if (kind === "editor") {
    if ("action" in config.shutdown) config.shutdown.action = $("powerAction").value;
    if ("reason" in config.shutdown) config.shutdown.reason = $("reason").value || null;
    for (const key of ["dry_run", "force"]) config.shutdown[key] = $(key).checked;
    for (const key of criteria) {
      const scale = $(key + "Unit").value === "min" ? 60 : 1;
      config.shutdown[key] = $(key).disabled ? null : $(key).valueAsNumber * scale;
    }
  } else if (kind === "retention") {
    config.history_days = $("history_days").valueAsNumber || 0;
  } else if (kind === "prefs") {
    if (config.updates) config.updates = {
      enabled: $("autoUpdate").checked, day: Number($("weekday").value), time: $("updateTime").value || config.updates.time,
    };
    if (edit.desktop) config.notifications = $("notifications").checked;
    config.power_api_enabled = $("power_api_enabled").checked;
  } else {
    connections[targetIndex] = readTarget();
    config.nut = connections[0];
    config.additional = connections.slice(1);
    config.poll_seconds = $("poll_seconds").valueAsNumber;
  }
  return { revision, config };
}
function dismiss() {
  if (saving) return;
  $(modal).close();
  modal = undefined;
}
for (const kind of ["connection", "prefs", "editor", "raw"]) {
  $(kind + "Form").onsubmit = (event) => {
    event.preventDefault();
    if (!saving) return save(kind);
  };
  if (kind === "connection" || kind === "prefs") {
    $(kind + "Form").oninput = (event) => {
      if (event?.target === $("devices") || event?.target === $("target")) return;
      if (event?.target === $("host") || event?.target === $("port")) updateAuthentication();
      dirty = true;
      resetProbe();
    };
    $(kind + "cancel").onclick = () => {
      if (!saving) fillPage(edit);
    };
  } else {
    $(kind + "cancel").onclick = $(kind + "Close").onclick = dismiss;
    $(kind).oncancel = (event) => {
      event.preventDefault();
      dismiss();
    };
  }
}
async function save(kind) {
  const body = draft(kind);
  const problem = $(modal ? modal + "Problem" : "notice");
  problem.textContent = "";
  editorRequest++;
  resetProbe();
  saving = true;
  const controls = [...$(kind + "Form").elements].filter((control) => !control.disabled);
  for (const control of controls) control.disabled = true;
  let saved, requestedAt;
  try {
    if (kind !== "prefs" || JSON.stringify(body.config) !== JSON.stringify(edit.config)) {
      requestedAt = performance.now();
      saved = await api("config", body);
      statusRequest++;
    }
  } catch (error) {
    problem.textContent = error.message;
    return;
  } finally {
    saving = false;
    for (const control of controls) control.disabled = false;
  }
  if (kind === "prefs") {
    zone.value = $("prefZone").value;
    zone.onchange();
  }
  if (modal) dismiss();
  fillPage(saved ?? edit, kind === "connection" ? targetIndex : 0);
  $("notice").textContent = "Changes saved";
  // A status request can disconnect while the save is committing.
  // Retire the saved draft even if the next sign-in is still pending.
  if (!lastStatus || !saved) return;
  show(saved.status, requestedAt);
  await refresh();
}


$("retentionForm").oninput = () => { dirty = true; };
$("retentionForm").onsubmit = async (event) => {
  event.preventDefault();
  if (saving) return;
  const days = $("history_days").valueAsNumber;
  if (days && !confirm("Permanently delete readings older than " + days + " days for all UPS sources?")) return;
  await save("retention");
  if (!dirty && page === "archive") await loadArchive(null, $("sourceFilter").value);
};

function facts(id, fields) {
  const list = $(id);
  fields.forEach(([name, value, hidden = false], index) => {
    let field = list.children[index];
    if (!field) {
      field = document.createElement("div");
      const label = document.createElement("dt");
      label.textContent = name;
      field.append(label, document.createElement("dd"));
      list.append(field);
    }
    field.hidden = hidden;
    const reading = field.lastElementChild;
    const text = value || "—";
    if (reading.textContent !== text) reading.textContent = text;
  });
}

function registrationStatus(data) {
  if (!data.secondary) return "Off";
  return data.dry_run ? "Inactive in dry run" : data.registration || "Connecting…";
}

let selectedDevice = "";
$("devicePicker").onchange = () => {
  selectedDevice = $("devicePicker").value;
  showDevice(lastStatus);
  return refresh();
};

function showDevice(primary) {
  const extra = primary.additional ?? [];
  const selected = extra.find(nut => sourceName(nut) === selectedDevice);
  if (!selected) selectedDevice = "";
  const picker = $("devicePicker");
  const sources = JSON.stringify([primary, ...extra].map(sourceName));
  if (picker.sources !== sources) {
    picker.sources = sources;
    picker.replaceChildren();
    picker.add(new Option("This PC · " + sourceName(primary), ""));
    for (const nut of extra) picker.add(new Option("Monitor only · " + sourceName(nut), sourceName(nut)));
  }
  picker.value = selectedDevice;
  picker.hidden = !extra.length;
  $("deviceSource").hidden = !!extra.length;
  const data = selected ?? primary;
  const source = sourceName(data);
  if (source !== variableSource || !data.state.sampled_at) {
    variableSource = source;
    clearDeviceReading();
  }
  // Save and countdown replies are summaries. Keep the last detailed
  // reading and its own timestamp until the immediate refresh arrives.
  if (data.variables || !deviceReading) deviceReading = data;
  const v = deviceReading.variables ?? {};
  renderVariables(deviceReading);
  $("deviceSource").textContent = data.ups + " @ " + data.host;
  $("deviceState").textContent = deviceReading.nut_error || (deviceReading.state.sampled_at
    ? "Updated " + formatDate(deviceReading.state.sampled_at) : "No current UPS data");
  facts("identity", [
    ["Manufacturer", v["device.mfr"] || v["ups.mfr"]],
    ["Model", v["device.model"] || v["ups.model"]],
    ["Serial number", v["device.serial"] || v["ups.serial"]],
    ["Firmware", v["ups.firmware"]], ["Driver", v["driver.name"]],
    ["Status", v["ups.status"]],
    ["Secondary", registrationStatus(data), !!selected],
  ]);
  function measurement(key, unit) {
    const raw = v[key]?.trim();
    const n = Number(raw);
    if (!raw || !Number.isFinite(n) || (unit !== "°C" && n < 0)) return;
    return n + " " + unit;
  }
  const watts = measurement("ups.realpower", "W") ?? measurement("output.realpower", "W");
  const rated = Number(v["ups.realpower.nominal"]);
  const load = deviceReading.state.load_percent;
  const estimate = rated > 0 && load != null ? rated * load / 100 : NaN;
  facts("electrical", [
    ["Input voltage", measurement("input.voltage", "V")],
    ["Output voltage", measurement("output.voltage", "V")],
    ["Battery voltage", measurement("battery.voltage", "V")],
    ["Input frequency", measurement("input.frequency", "Hz")],
    ["Output frequency", measurement("output.frequency", "Hz")],
    ["Power", watts ?? (Number.isFinite(estimate) ? Math.round(estimate) + " W (estimated)" : null)],
    ["UPS temperature", measurement("ups.temperature", "°C")],
    ["Battery temperature", measurement("battery.temperature", "°C")],
    ["Apparent power", measurement("ups.power", "VA")],
  ]);
}

let descriptionRequest = 0, variableSource, variableRows, deviceReading;
function clearDeviceReading() {
  deviceReading = undefined;
  descriptionRequest++;
  $("variableDescription").textContent = "";
}
function renderVariables(data) {
  const filter = $("variableFilter").value.trim().toLowerCase();
  const entries = Object.entries(data.variables ?? {}).filter(([key, value]) =>
    (key + " " + value).toLowerCase().includes(filter));
  $("variableCount").textContent = entries.length + (data.variables_truncated ? " (partial)" : "");
  const keys = JSON.stringify(entries.map(([key]) => key));
  const table = $("variables");
  if (keys !== variableRows) {
    variableRows = keys;
    table.replaceChildren();
    for (const [key] of entries) {
      const row = document.createElement("tr");
      const name = document.createElement("td");
      const button = document.createElement("button");
      button.type = "button";
      button.className = "pointer";
      button.textContent = key;
      button.title = "Read description";
      button.onclick = async () => {
        const request = ++descriptionRequest, current = session;
        const target = $("variableDescription");
        target.textContent = key + " · Loading…";
        let message;
        try {
          const query = selectedDevice ? "?source=" + encodeURIComponent(selectedDevice) : "";
          message = await api("description" + query, key);
        } catch (error) { message = error.message; }
        if (request === descriptionRequest && current === session && page === "device")
          target.textContent = key + " · " + message;
      };
      name.append(button);
      row.append(name, document.createElement("td"));
      table.append(row);
    }
  }
  entries.forEach(([, value], index) => {
    const cell = table.rows[index].cells[1];
    if (cell.textContent !== value) cell.textContent = value;
  });
}
$("variableFilter").oninput = () => { if (deviceReading) renderVariables(deviceReading); };

let diagnostics, diagnosticRequest = 0, diagnosticSource;
function clearDiagnostics() {
  diagnosticRequest++;
  diagnostics = undefined;
  $("exportReport").disabled = true;
  $("logLines").textContent = $("logCount").textContent = "";
  $("diagnosticStatus").textContent = "";
}
function showHealth(data) {
  const source = JSON.stringify([data.host, data.port, data.ups]);
  if (source !== diagnosticSource) {
    clearDiagnostics();
    diagnosticSource = source;
  }
  const [server, protocol] = diagnostics?.versions ?? [];
  facts("health", [
    ["NUT server", server], ["Protocol", protocol], ["Secondary", registrationStatus(data)],
    ["UPS", data.additional?.length ? "This PC · " + sourceName(data) : data.ups + " @ " + data.host], ["Variables", String(data.variable_count ?? 0)],
    ["Last reading", data.state.sampled_at && formatDate(data.state.sampled_at)],
    ["Connection error", data.nut_error], ["Power action error", data.shutdown_error],
  ]);
}
function filterLog() {
  const filter = $("logFilter").value.toLowerCase();
  const entries = diagnostics?.lines?.filter(line => line.toLowerCase().includes(filter));
  $("logCount").textContent = entries ? entries.length + " of " + diagnostics.lines.length : "";
  $("logLines").textContent = entries ? entries.join("\n") || "No matching entries" : "Log unavailable";
}
async function loadDiagnostics() {
  clearDiagnostics();
  if (!lastStatus) return;
  showHealth(lastStatus);
  const request = diagnosticRequest;
  $("diagnosticStatus").textContent = "Reading diagnostics…";
  try {
    const result = await api("diagnostics");
    if (request !== diagnosticRequest || page !== "diagnostics") return;
    diagnostics = result;
    $("diagnosticStatus").textContent = "Snapshot · " + formatDate(result.report.generated_at);
    $("exportReport").disabled = false;
    showHealth(lastStatus);
    filterLog();
  } catch (error) {
    if (request === diagnosticRequest) $("diagnosticStatus").textContent = error.message;
  }
}
$("refreshDiagnostics").onclick = loadDiagnostics;
$("logFilter").oninput = filterLog;
$("exportReport").onclick = () => {
  if (!diagnostics) return;
  const link = document.createElement("a");
  const file = new Blob([JSON.stringify(diagnostics.report, null, 2)], { type: "application/json" });
  link.href = URL.createObjectURL(file);
  link.download = "wnc-diagnostics.json";
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
};
