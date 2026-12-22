const $ = (id) => document.getElementById(id);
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
const local = Intl.DateTimeFormat().resolvedOptions().timeZone;
for (const select of [zone, $("prefZone")]) {
  select.add(new Option(`Local (${local})`, ""));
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
function formatter(options, select = zone) {
  return new Intl.DateTimeFormat("en-US", { timeZone: select.value || undefined, ...options });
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
for (const m of [15, 60, 360, 1440]) {
  $("range" + m).onclick = () => {
    minutes = m;
    renderHistory(lastStatus);
  };
}
window.onresize = () => {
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
  dry_run: "Would shut down",
  sent: "Sent",
  local_error: "Shutdown failed",
};
async function api(path, body) {
  if (!token) throw Error("Sign in again.");
  const response = await fetch("/api/" + path, {
    redirect: "error",
    signal: AbortSignal.timeout(8000),
    method: body ? "PUT" : "GET",
    headers: {
      Authorization: "Bearer " + token,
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
  $("action").textContent = seconds > 0 ? label + " · " + seconds + "s" : "Awaiting next poll";
  if (seconds <= 0) clearInterval(countdown);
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
  lastStatus = data;
  const state = data.state;
  $("source").textContent = $("serverSource").textContent = data.ups + " @ " + data.host;
  $("power").textContent = $("serverState").textContent = labels[state.power];
  for (const id of ["indicator", "serverPower"]) $(id).classList.toggle("alert", state.power !== "online");
  $("sample").textContent = state.sampled_at
    ? "Updated " + formatDate(state.sampled_at)
    : data.nut_error || "No current UPS data";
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
    $(id).textContent = value == null ? "—" : String(value);
    if (value != null) {
      const suffix = document.createElement("small");
      suffix.textContent = unit;
      $(id).append(suffix);
    }
  }
  $("mode").textContent = data.dry_run ? "Dry run" : "Live";
  $("mode").classList.toggle("live", !data.dry_run);
  if (data.action === "pending") updateCountdown();
  else $("action").textContent = labels[data.action];
  $("failure").textContent = data.shutdown_error ? "Last shutdown failed · " + data.shutdown_error : "";
  $("warning").hidden = data.dry_run || data.force;
  $("forceSummary").hidden = !data.force;
  for (const key of criteria) {
    const value = data.rules[key];
    $(key + "Summary").hidden = value == null;
    const [scale, unit] = units(key, value);
    $(key + "Value").textContent = value / scale + (unit === "%" ? "%" : " " + unit);
  }
  if (page === "overview") renderHistory(data);
  if (page === "prefs") $("prefZone").onchange();
}
async function refresh() {
  clearTimeout(timer);
  const request = ++statusRequest;
  const requestedAt = performance.now();
  try {
    const data = await api("status");
    if (request !== statusRequest) return;
    show(data, requestedAt);
    timer = setTimeout(refresh, 3000);
  } catch {
    if (request !== statusRequest) return;
    session++;
    clearInterval(countdown);
    token = undefined;
    lastStatus = undefined;
    if (modal) $(modal).close();
    $("dashboard").hidden = true;
    $("login").hidden = false;
    $("error").textContent = "Disconnected. Check the monitor and sign in again.";
  }
}
$("login").onsubmit = async (event) => {
  event.preventDefault();
  const current = ++session;
  token = $("token").value;
  try {
    // A save from the disconnected session may commit during sign-in.
    // Do not reveal the dashboard until its status reflects that save.
    let data, requestedAt, request;
    do {
      request = ++statusRequest;
      requestedAt = performance.now();
      data = await api("status");
      if (current !== session) return;
    } while (request !== statusRequest);
    $("error").textContent = "";
    $("login").hidden = true;
    $("token").value = "";
    $("dashboard").hidden = false;
    show(data, requestedAt);
    timer = setTimeout(refresh, 3000);
    if (modal) $(modal).showModal();
  } catch (error) {
    if (current === session) $("error").textContent = error.message;
  }
};
$("logout").onclick = () => location.reload();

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

function fillPage(doc) {
  edit = doc;
  dirty = false;
  $("notice").textContent = "";
  resetProbe();
  if (page === "configuration") {
    for (const key of ["host", "port", "ups"]) $(key).value = doc.config.nut[key];
    $("poll_seconds").value = doc.config.poll_seconds;
    $("authenticate").checked = doc.config.nut.authenticate;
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
  } else if (page === "prefs") {
    $("keep_running_on_closeRow").hidden = !doc.desktop;
    for (const key of ["keep_running_on_close", "power_api_enabled"]) $(key).checked = doc.config[key];
    $("prefZone").value = zone.value;
    $("prefZone").onchange();
  }
}
function setPage(next) {
  page = next;
  for (const [id, nav] of [
    ["overview", "home"],
    ["configuration", "settings"],
    ["prefs", "preferences"],
  ]) {
    $(id).hidden = page !== id;
    if (page === id) $(nav).setAttribute("aria-current", "page");
    else $(nav).removeAttribute("aria-current");
  }
  if (lastStatus && page === "overview") renderHistory(lastStatus);
}
setPage("overview");
async function openView(next) {
  if (saving || modal) return;
  const current = session,
    request = ++editorRequest;
  try {
    const doc = next === "overview" ? null : next === "raw" ? edit : await api("config");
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
      setPage(next);
      fillPage(doc);
    }
  } catch (error) {
    if (current === session && request === editorRequest) $("notice").textContent = error.message;
  }
}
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
function resetProbe() {
  probeRequest++;
  $("result").textContent = "";
  $("test").disabled = false;
}
$("test").onclick = async () => {
  if (!$("connectionForm").reportValidity()) return;
  const request = ++probeRequest;
  $("test").disabled = true;
  $("result").textContent = "Testing…";
  try {
    await api("test-connection", draft("connection"));
    if (request === probeRequest) $("result").textContent = "Connection successful";
  } catch (error) {
    if (request === probeRequest) $("result").textContent = error.message;
  } finally {
    if (request === probeRequest) $("test").disabled = false;
  }
};
function draft(kind) {
  const { revision, config } = structuredClone(edit);
  if (kind === "raw") return { revision, yaml: $("yaml").value };
  if (kind === "editor") {
    for (const key of ["dry_run", "force"]) config.shutdown[key] = $(key).checked;
    for (const key of criteria) {
      const scale = $(key + "Unit").value === "min" ? 60 : 1;
      config.shutdown[key] = $(key).disabled ? null : $(key).valueAsNumber * scale;
    }
  } else if (kind === "prefs") {
    if (edit.desktop) config.keep_running_on_close = $("keep_running_on_close").checked;
    config.power_api_enabled = $("power_api_enabled").checked;
  } else {
    for (const key of ["host", "ups"]) config.nut[key] = $(key).value;
    config.nut.port = $("port").valueAsNumber;
    config.nut.authenticate = $("authenticate").checked;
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
    $(kind + "Form").oninput = () => {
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
  fillPage(saved ?? edit);
  $("notice").textContent = "Changes saved";
  // A status request can disconnect while the save is committing.
  // Retire the saved draft even if the next sign-in is still pending.
  if (!lastStatus || !saved) return;
  show(saved.status, requestedAt);
  await refresh();
}
