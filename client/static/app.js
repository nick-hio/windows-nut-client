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
// One modal for actions that need explicit confirmation. Escape, disconnect
// and the default focused action all leave the draft alone.
function confirmAction(message, action) {
  const dialog = $("warningDialog");
  if (dialog.onclose) return Promise.resolve(false);
  const current = session;
  $("warningText").textContent = message;
  $("warningAccept").textContent = action;
  return new Promise(resolve => {
    dialog.returnValue = "";
    dialog.onclose = () => {
      dialog.onclose = null;
      resolve(current === session && dialog.returnValue === "accept");
    };
    $("warningCancel").onclick = () => dialog.close();
    $("warningAccept").onclick = () => dialog.close("accept");
    dialog.showModal();
  });
}

for (const kind of ["events", "rows"]) {
  const size = $(kind + "Size");
  try {
    const value = localStorage.getItem("wnc." + size.id);
    if ([...size.options].some(option => option.value === value)) size.value = value;
  } catch {
    // Keep the page default when browser storage is unavailable.
  }
}

const zone = $("timezone");
let localZone = Intl.DateTimeFormat().resolvedOptions().timeZone;
const localOptions = [];
for (const select of [zone, $("prefZone")]) {
  const option = new Option(tr("Local ({{zone}})", {zone:localZone}), "");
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
function formatter(options, select = zone, language = locale) {
  if (performance.now() - localZoneRead >= 1000) {
    const current = Intl.DateTimeFormat().resolvedOptions().timeZone;
    if (current !== localZone) {
      localZone = current;
      formatters.clear();
      for (const option of localOptions) option.text = tr("Local ({{zone}})", {zone:current});
    }
    localZoneRead = performance.now();
  }
  const key = JSON.stringify([language, select.value, options]);
  if (!formatters.has(key)) {
    if (formatters.size === 32) formatters.clear();
    formatters.set(key, new Intl.DateTimeFormat(language, { timeZone: select.value || undefined, ...options }));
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
// Let the SVG scale during a resize. Rebuild it once at the final width.
let resizeTimer;
window.onresize = () => {
  $("timelineTip").hidden = true;
  positionHelp();
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(redrawCharts, 100);
};
document.onvisibilitychange = redrawCharts;
function redrawCharts() {
  if (lastStatus && page === "archive") redrawArchive?.();
  if (lastStatus && page === "overview") renderHistory(lastStatus);
}
function statusLabels() {
  return {
    online: tr("Online"),
    restored: tr("Power restored"),
    calibrating: tr("Calibrating"),
    on_battery: tr("On battery"),
    low_battery: tr("Low battery"),
    forced_shutdown: tr("Forced shutdown"),
    unknown: tr("Unknown"),
    idle: tr("Idle"),
    pending: tr("Pending"),
    awaiting_metric: tr("Awaiting UPS reading"),
    shutdown: tr("Shutdown requested"),
    sleep: tr("Sleep requested"),
    hibernate: tr("Hibernation requested"),
    dry_run: tr("Would shut down"),
    sent: tr("Sent"),
    local_error: tr("Power action failed"),
  };
}
let labels = statusLabels();
async function api(path, body) {
  if (!token && path !== "login") throw Error(tr("Sign in again."));
  try {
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
      const detail = await response.text();
      throw Error(monitorMessage(detail) || tr("Check your configuration."), {cause:detail});
    }
    return await response.json();
  } catch (error) {
    if (error.name === "TimeoutError") throw Error(tr("Monitor request timed out"), {cause:error});
    if (error.name === "TypeError") throw Error(tr("Monitor unavailable"), {cause:error});
    throw error;
  }
}
function updateCountdown() {
  const seconds = Math.ceil((deadline - performance.now()) / 1000);
  const label = lastStatus.state.power === "unknown" ? tr("Contact loss") : tr("Pending");
  setText("action", seconds > 0 ? label + " · " + seconds + tr("s") : tr("Awaiting next poll"));
  if (lastStatus.controls) {
    const action = lastStatus.rules.action ?? "shutdown";
    const label = seconds > 0 ? {
      shutdown: tr("Shutdown in {{seconds}}s", {seconds}),
      hibernate: tr("Hibernate in {{seconds}}s", {seconds}),
      sleep: tr("Sleep in {{seconds}}s", {seconds}),
    } : {
      shutdown: tr("Shutdown · Awaiting next poll"),
      hibernate: tr("Hibernate · Awaiting next poll"),
      sleep: tr("Sleep · Awaiting next poll"),
    };
    setText("countdownLabel", (lastStatus.dry_run ? tr("Dry run") + " · " : "") + label[action]);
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

// Display this separately from the name. sourceName is also the archive key.
function endpoint(nut) {
  return nut.host + "@" + nut.port;
}

function showPower(element, nut) {
  const power = nut.state.power;
  const lost = power === "unknown" && nut.nut_error;
  // OL describes input power. An OFF output cannot power this machine.
  const off = nut.backup_priority && power !== "forced_shutdown" && nut.state.status?.split(/\s+/).includes("OFF");
  const style = "powerState " + (lost ? "lost" : off ? "output_off" : power);
  if (element.className !== style) element.className = style;
  const text = lost ? tr("Lost contact") : off ? tr("Output off") : labels[power];
  if (element.textContent !== text) element.textContent = text;
}

function metrics(state) {
  return [formatPercent(state.battery_percent), formatDuration(state.runtime_seconds), formatPercent(state.load_percent)];
}

function summary(state) {
  const [charge, duration, load] = metrics(state);
  return [tr("{{charge}} charge", {charge}), duration, tr("{{load}} load", {load})].join(" · ");
}

function upsButton(nut, label, action) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "pointer";
  button.setAttribute("aria-label", label + " " + sourceName(nut));
  button.onclick = action;
  return button;
}

function roleName(nut, additional) {
  if (!additional) return tr("Main UPS");
  return nut.backup_priority ? tr("Backup {{rank}}", {rank:nut.backup_priority}) : tr("Monitor Only");
}
function roleClass(nut, additional) {
  return "upsRole " + (!additional ? "mainRole" : nut.backup_priority ? "backupRole" : "monitorRole");
}
function roleBadge(element, nut, additional) {
  const name = roleName(nut, additional);
  if (element.textContent === name) return;
  element.className = roleClass(nut, additional);
  element.textContent = name;
}
function deviceRoles(devices) {
  return locale + JSON.stringify(devices.map(n => [sourceName(n), n.backup_priority]));
}
function showMonitors(data) {
  const extra = data.additional ?? [];
  $("monitors").hidden = !extra.length;
  $("addMonitor").disabled = extra.length >= 15;
  const list = $("monitorList");
  const sources = deviceRoles(extra);
  if (list.sources !== sources) {
    list.sources = sources;
    list.replaceChildren();
    for (const nut of extra) {
      const source = sourceName(nut);
      const row = document.createElement("div");
      const device = upsButton(nut, tr("Inspect"), () => openView("device", source));
      device.className = "pointer upsLink";
      const address = document.createElement("span");
      const role = document.createElement("span");
      roleBadge(role, nut, true);
      address.textContent = endpoint(nut);
      address.className = "source";
      device.append(nut.ups, role, address);
      const history = upsButton(nut, tr("History for"), () => openView("archive", source));
      history.innerHTML = '<svg aria-hidden="true"><use href="/icons.svg#clock" /></svg>' + tr("History");
      const settings = upsButton(nut, tr("Connection for"), () => openView("device", source, {focusConnection:true}));
      settings.setAttribute("aria-haspopup", "dialog");
      settings.innerHTML = $("deviceConnection").innerHTML;
      const readings = document.createElement("div");
      readings.className = "monitorStats";
      readings.append(document.createElement("b"), document.createElement("b"), document.createElement("b"));
      const actions = document.createElement("div");
      actions.className = "row";
      actions.append(history, settings);
      row.append(device, document.createElement("span"), document.createElement("span"), readings, actions);
      list.append(row);
    }
  }
  extra.forEach((nut, i) => {
    const [, power, error, readings] = list.children[i].children;
    showPower(power, nut);
    error.textContent = monitorMessage(nut.nut_error) || (nut.state.sampled_at ? "" : tr("No current UPS data"));
    error.hidden = !error.textContent;
    readings.hidden = !error.hidden;
    if (readings.hidden) return;
    const [charge, duration, load] = metrics(nut.state);
    [tr("{{charge}} charge", {charge}), duration, tr("{{load}} load", {load})].forEach((text, index) => {
      const field = readings.children[index];
      if (field.textContent !== text) field.textContent = text;
    });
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
  for (const id of ["primaryName", "pcName"]) setText(id, data.ups);
  for (const id of ["source", "pcEndpoint"]) setText(id, endpoint(data));
  showMonitors(data);
  $("activeBackup").hidden = !data.active_backup && !data.checking_backup;
  $("activeBackup").disabled = !data.active_backup;
  if (data.active_backup) {
    const backup = data.active_backup;
    $("backupRole").hidden = false;
    roleBadge($("backupRole"), backup, true);
    setText("backupStatus", tr("Online") + " · " + backup.ups);
    $("activeBackup").onclick = () => openView("device", sourceName(backup));
  } else if (data.checking_backup) {
    $("backupRole").hidden = true;
    setText("backupStatus", tr("Checking backup power…"));
    $("activeBackup").onclick = null;
  }
  setText("power", labels[state.power]);
  $("indicator").classList.toggle("alert", state.power !== "online");
  if (page === "archive") refreshTimelineStatus(data);
  setText("sample", state.sampled_at
    ? tr("Updated {{time}}", {time:formatDate(state.sampled_at)})
    : monitorMessage(data.nut_error) || tr("No current UPS data"));
  const percent = state.battery_percent ?? 0;
  $("charge").style.width = percent + "%";
  // Interpolate red → amber → green, with solid colors at the extremes.
  const hue = percent <= 50 ? Math.max(5, percent) - 5
    : 45 + 95 * (Math.min(99, percent) - 50) / 49;
  $("charge").style.backgroundColor = `hsl(${hue} 85% 52%)`;
  const seconds = state.runtime_seconds;
  for (const [id, value, unit] of [
    ["battery", state.battery_percent, percentUnit],
    ["load", state.load_percent, percentUnit],
    [
      "runtime",
      seconds == null || seconds < 60 ? seconds : Math.floor(seconds / 60),
      seconds < 60 ? " " + tr("sec") : " min",
    ],
  ]) {
    const number = value == null ? "—" : measurementNumber.format(value);
    if ($(id).textContent === (value == null ? number : number + unit)) continue;
    $(id).textContent = number;
    if (value != null) {
      const suffix = document.createElement("small");
      suffix.textContent = unit;
      $(id).append(suffix);
    }
  }
  const ordinary = data.rules.action ?? "shutdown";
  setText("rulesTitle", {sleep:tr("Sleep Rules"), hibernate:tr("Hibernate Rules"), shutdown:tr("Shutdown Rules")}[ordinary]);
  setText("mode", data.dry_run ? tr("Dry run") : tr("Live"));
  $("mode").classList.toggle("live", !data.dry_run);
  $("countdown").hidden = !data.controls;
  if (data.action === "pending") updateCountdown();
  else if (state.power === "on_battery" && ordinary !== "shutdown" && data.action === "dry_run") {
    setText("action", ordinary === "sleep" ? tr("Would sleep") : tr("Would hibernate"));
  } else setText("action", labels[data.action]);
  setText("failure", data.shutdown_error ? tr("Power action failed") + " · " + monitorMessage(data.shutdown_error) : "");
  $("warning").hidden = data.dry_run || data.force;
  $("forceSummary").hidden = !data.force;
  for (const key of criteria) {
    const value = data.rules[key];
    $(key + "Summary").hidden = value == null;
    const [scale, unit] = units(key, value);
    setText(key + "Value", measurementNumber.format(value / scale) + (unit === "%" ? percentUnit : " " + tr(unit)));
  }
  if (page === "device") showDevice(data);
  if ($("diagnosticDialog").open && !$("health").hidden) {
    showHealth(data);
    if (!diagnostics && !$("diagnosticStatus").textContent) loadDiagnostics();
  }
  if (page === "overview") renderHistory(data);
  if (page === "prefs") $("prefZone").onchange();
  positionHelp();
}
let changingCountdown = false;
async function changeCountdown(choice) {
  const current = session, controls = lastStatus?.controls;
  if (!controls || changingCountdown) return;
  if (choice === "now" && !lastStatus.dry_run &&
      !await confirmAction({
        shutdown: tr("Request shutdown now if the UPS still qualifies?"),
        sleep: tr("Request sleep now if the UPS still qualifies?"),
        hibernate: tr("Request hibernate now if the UPS still qualifies?"),
      }[lastStatus.rules.action ?? "shutdown"], tr("Run now"))) return;
  if (controls.id !== lastStatus?.controls?.id) return;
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

// A scheduled handoff can finish between polls. Probe without credentials:
// never retain the old session or replay a password across a restart.
let installing = false, loginMarker, disconnectedVersion, reconnectUntil = 0;
const reconnectWindow = 90000;
async function probeLogin() {
  const response = await fetch("/api/login?state", {redirect:"error", signal:AbortSignal.timeout(4000)});
  if (!response.ok) throw Error(tr("Monitor unavailable"));
  const state = await response.json();
  // Older monitors ignore the query and return a boolean after rollback.
  if (typeof state === "boolean") return {passwordless:state, marker:""};
  if (typeof state?.passwordless !== "boolean" || typeof state.marker !== "string") throw Error(tr("Invalid login response"));
  return state;
}

// The event suffix disappears on an ordinary restart of the same build.
// A new build or a new handoff (including a rollback) needs fresh assets.
function changedMonitor(previous, marker) {
  return marker && marker !== "installing" && marker !== previous && marker !== previous?.split(":")[0];
}

// A tab can sit on the login screen across a scheduled update. Stop
// checking as soon as a sign-in starts, including a password reset.
function watchLogin(marker) {
  loginMarker = marker;
  const current = session;
  timer = setTimeout(async () => {
    if (current !== session || $("login").hidden) return;
    const probe = await probeLogin().catch(() => null);
    if (current !== session || $("login").hidden) return;
    if (changedMonitor(marker, probe?.marker)) {
      await reloadAfterUpdate(probe.marker);
      return;
    }
    watchLogin(marker);
  }, installing && performance.now() < reconnectUntil ? 1500 : 30000);
}

function waitingForMonitor() {
  $("reconnect").hidden = false;
  $("retry").hidden = true;
  setText("reconnectTitle", installing ? tr("Updating WNC") : tr("Reconnecting"));
  setText("restartMessage", installing ? tr("Waiting for the monitor to restart…") : "");
}

function retryReconnect(previous) {
  waitingForMonitor();
  if (performance.now() < reconnectUntil) {
    timer = setTimeout(() => connect(previous), 1500);
  } else {
    setText("restartMessage", tr("The monitor has not reconnected. Check the monitor PC and try again."));
    $("retry").hidden = false;
    $("retry").onclick = () => {
      reconnectUntil = performance.now() + reconnectWindow;
      return connect(previous);
    };
  }
}

// Use the same retry window before and after loading the replacement assets.
// Only the deadline and public update marker cross the reload.
async function connect(previous) {
  const current = session;
  $("retry").hidden = true;
  const probe = await probeLogin().catch(() => null);
  if (current !== session) return;
  let restarted;
  try { restarted = JSON.parse(sessionStorage.getItem("wnc.restarted")); } catch { /* Storage disabled. */ }
  if (restarted) {
    if (!reconnectUntil) {
      reconnectUntil = performance.now() + Math.min(reconnectWindow, restarted.until - Date.now());
    }
    // Another handoff may finish while this page is loading.
    if (typeof restarted.marker === "string" && restarted.marker) {
      previous ??= {update_id:restarted.marker};
    }
  }
  const marker = probe?.marker;
  if (marker === "installing") {
    installing = true;
    reconnectUntil ||= performance.now() + reconnectWindow;
    return retryReconnect(previous ?? {});
  }
  const retry = restarted || installing || previous?.supported;
  if (!probe && retry) return retryReconnect(previous);

  $("retry").onclick = () => connect();
  if (previous && changedMonitor(previous.update_id, marker)) {
    $("retry").hidden = false;
    return reloadAfterUpdate(marker);
  }
  setText("reconnectTitle", tr("Disconnected"));
  setText("restartMessage", "");
  // Only compare to a known marker.
  const baseline = marker || previous?.update_id || "";
  if (probe?.passwordless) {
    // The monitor can exit between the probe, login and first status.
    loginMarker = baseline;
    if (await signIn(true) === false) {
      if (retry) return retryReconnect(previous);
      $("retry").hidden = false;
      return;
    }
    if ($("dashboard").hidden) return;
    if (restarted && !installing) {
      updateToastLabel();
      $("updateToast").hidden = false;
    }
  } else if (probe || (previous && !$("logout").hidden)) {
    $("reconnect").hidden = true;
    $("login").hidden = false;
    if (restarted) {
      $("loginUpdate").hidden = false;
      $("loginUpdate").classList.toggle("success", !!probe.updated_to);
      setText("loginUpdate", probe.updated_to
        ? tr("WNC has updated to {{version}}.", {version:probe.updated_to})
        : tr("WNC restarted. Please sign in again."));
    } else if (previous) {
      setText("error", installing ? tr("Sign in to check update progress.")
        : tr("Disconnected. Check the monitor and sign in again."));
    }
    watchLogin(baseline);
  } else {
    $("reconnect").hidden = $("retry").hidden = false;
  }
  if (restarted) {
    try { sessionStorage.removeItem("wnc.restarted"); } catch { /* Storage disabled. */ }
  }
}

// Clear the local token immediately. A stopped monitor has already lost
// its sessions, but a failed status request can leave a live one behind.
function releaseSession() {
  if (!token) return;
  const logout = api("logout", {}).catch(() => {});
  token = undefined;
  return logout;
}

async function reloadAfterUpdate(marker) {
  loginMarker = marker;
  // Preserve unsaved drafts on automatic installs until the user approves.
  if ((dirty || saving || $("themeEditor").returnValue === "paused" || (modal && !$(modal + "save").disabled)) &&
      !await confirmAction(tr("The monitor is back. Reload the dashboard and discard unsaved changes?"), tr("Reload"))) {
    disconnectedVersion = undefined;
    if (!$("login").hidden) {
      watchLogin(marker);
      return false;
    }
    setText("reconnectTitle", tr("Monitor reconnected"));
    setText("restartMessage", tr("Reconnect to keep editing. Reload after saving."));
    return;
  }
  // Capture the deadline before logout, which can finish after it expires.
  const now = performance.now();
  const laterUpdate = !$("login").hidden && reconnectUntil <= now;
  const remaining = reconnectUntil && !laterUpdate ? reconnectUntil - now : reconnectWindow;
  const until = Date.now() + remaining;
  // If sign-in raced the handoff, revoke the session we just created.
  // Do this only after the user has agreed to discard any unsaved edits.
  if (token) {
    $("login").hidden = true;
    waitingForMonitor();
    await releaseSession();
  }
  try {
    sessionStorage.setItem("wnc.restarted", JSON.stringify({until, marker}));
  } catch { /* Storage disabled. */ }
  location.reload();
  return true;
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
    if (page === "device" && deviceRoles([data, ...(data.additional ?? [])]) !==
        deviceRoles([edit.config.nut, ...(edit.config.additional ?? [])])) {
      await refreshDevices(request);
    }
  } catch {
    if (request !== statusRequest) return;
    session++;
    plotRequest = plotPage = plotDevices = undefined;
    $("plotSource").value = "";
    if (page === "archive") cancelArchive();
    $("diagnosticDialog").close();
    clearDiagnostics();
    clearDeviceReading();
    clearInterval(countdown);
    resetProbe();
    connections?.forEach((draft, i) => discardReplacement(draft, i === targetIndex));
    $("nutPassword").value = "";
    if (connections?.[targetIndex]) {
      updateAuthentication();
      updateDirty("connection");
    }
    const previous = lastStatus?.updates;
    // Probe immediately even if the old monitor cannot answer logout.
    void releaseSession();
    lastStatus = undefined;
    $("updateToast").hidden = true;
    if (modal) $(modal).close();
    if ($("hooks").open) closeHooks();
    if ($("themeEditor").open) $("themeEditor").close("paused");
    $("passwordDialog").close();
    $("warningDialog").close();
    for (const menu of document.querySelectorAll(".choiceMenu")) menu.hidePopover?.();
    hideHelp();
    $("dashboard").hidden = true;
    disconnectedVersion = previous?.current;
    reconnectUntil = performance.now() + reconnectWindow;
    waitingForMonitor();
    await connect(previous ?? {});
  }
}
$("login").onsubmit = async (event) => {
  event.preventDefault();
  return signIn(false);
};
async function signIn(passwordless) {
  const current = ++session;
  clearTimeout(timer);
  try {
    const length = Array.from($("token").value).length;
    if (!$("codeRow").hidden && (length < 12 || length > 256)) throw Error(tr("Use a password of 12–256 characters."));
    const login = api("login", passwordless ? {} : {
      password: $("token").value,
      code: $("codeRow").hidden ? undefined : $("code").value,
    });
    $("code").value = "";
    $("token").value = "";
    const result = await login;
    if (current !== session) return;
    token = result.token;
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
    // Sign-in may have raced the next background check.
    const {update_id: marker, current: version} = data.updates ?? {};
    const newMonitor = loginMarker && changedMonitor(loginMarker, marker);
    // A sleeping tab can miss the handoff and a subsequent reboot.
    const newVersion = version && disconnectedVersion && version !== disconnectedVersion;
    if ((newMonitor || newVersion) && await reloadAfterUpdate(marker ?? "")) return;
    loginMarker = disconnectedVersion = undefined;
    reconnectUntil = 0;
    $("error").textContent = "";
    $("loginUpdate").hidden = true;
    $("login").hidden = $("reconnect").hidden = true;
    $("token").value = "";
    $("dashboard").hidden = false;
    show(data, requestedAt);
    if (page === "archive") {
      redrawArchive?.();
      if ($("traversal").model) $("traversal").render?.();
    }
    timer = setTimeout(refresh, 3000);
    if (modal) $(modal).showModal();
    if ($("themeEditor").returnValue === "paused") $("themeEditor").showModal();
  } catch (error) {
    if (current === session) {
      // Login may have succeeded before the first status request failed.
      await releaseSession();
      if (current !== session) return;
      if (passwordless) {
        $("reconnect").hidden = false;
        return false;
      }
      $("login").hidden = false;
      $("error").textContent = error.message;
      if (loginMarker !== undefined) watchLogin(loginMarker);
    }
  }
}
$("logout").onclick = async () => {
  try { await api("logout", {}); } finally { location.reload(); }
};

function loginMode(reset) {
  $("loginTitle").textContent = reset ? tr("Reset password") : tr("Sign in");
  $("passwordLabel").textContent = reset ? tr("New password (12–256 characters)") : tr("Password");
  $("token").autocomplete = reset ? "new-password" : "current-password";
  $("token").minLength = reset ? 12 : 1;
  $("codeRow").hidden = !reset;
  $("code").required = reset;
  $("forgot").textContent = reset ? tr("Back") : tr("Forgot password?");
  $("forgot").onclick = () => loginMode(!reset);
  $("error").textContent = "";
}
loginMode(false);
$("retry").onclick = () => connect();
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
    $("passwordError").textContent = tr("Use a password of 12–256 characters.");
    return;
  }
  if (password !== $("confirmPassword").value) {
    $("passwordError").textContent = tr("Passwords do not match.");
    return;
  }
  const current = session;
  $("passwordSave").disabled = $("passwordCancel").disabled = true;
  $("passwordDialog").oncancel = (event) => event.preventDefault();
  clearTimeout(timer);
  statusRequest++;
  try {
    $("newPassword").value = $("confirmPassword").value = "";
    const result = await api("password", { password });
    if (current !== session) return;
    token = result.token;
    $("passwordRow").hidden = true;
    $("logout").hidden = false;
    $("passwordDialog").close();
    $("notice").textContent = tr("Dashboard password set");
  } catch (error) {
    $("passwordError").textContent = error.message;
  } finally {
    $("passwordSave").disabled = $("passwordCancel").disabled = false;
    $("passwordDialog").oncancel = null;
    if (current === session) await refresh();
  }
};

function fillWeekdays() {
  const day = formatter({weekday:"long", timeZone:"UTC"});
  $("weekday").replaceChildren();
  for (let i = 0; i < 7; i++) $("weekday").add(new Option(day.format(Date.UTC(2023, 0, 1 + i)), i));
}
fillWeekdays();
$("autoUpdate").onchange = () => {
  $("schedule").hidden = !$("autoUpdate").checked;
  $("updateTime").required = $("autoUpdate").checked;
};
function updateToastLabel() {
  setText("updateToast", installing
    ? tr("Preparing update. WNC will reconnect after restart.")
    : tr("Monitor reconnected. Check the version in Preferences."));
}
function showUpdates(info) {
  const preparing = !!(info.installing || info.restarting);
  if (installing !== preparing || (preparing && $("updateToast").hidden)) {
    const toast = $("updateToast");
    toast.hidden = true;
    void toast.offsetWidth; // Restart the dismiss animation after a reconnect notice.
    toast.hidden = !preparing;
    installing = preparing;
    if (preparing) updateToastLabel();
  }
  setText("version", tr("Version {{version}}", {version:info.current}));
  setText("monitorClock", info.time_zone || "");
  const paused = info.install_paused;
  const message = monitorMessage(info.recovery_message ?? info.message);
  setText("updateMessage", info.rollback && info.rollback !== info.current
    ? tr("The update to version {{version}} did not complete.", {version:info.rollback}) + " " + message : message);
  $("checkUpdates").disabled = info.busy || !info.supported;
  $("recoveryGuide").hidden = !paused;
  $("keepVersion").hidden = !paused || !info.can_resume;
  $("keepVersion").disabled = info.busy;
  $("installUpdate").hidden = paused || !info.latest || info.busy;
  $("available").hidden = (!paused && !info.latest) || page === "prefs";
  setText("available", paused ? tr("Installs and history cleanup paused · View updates")
    : tr("Version {{version}} available · View updates", {version:info.latest}));
}
async function update(install) {
  const prompt = tr("Restart monitoring to install the latest version?") +
    ($("logout").hidden ? "" : " " + tr("You’ll need to sign in again."));
  if (install && (dirty || !await confirmAction(prompt, tr("Install now")))) {
    if (dirty) $("notice").textContent = tr("Save or cancel changes first.");
    return;
  }
  const current = session;
  try {
    const info = await api("update", { install });
    if (current !== session) return;
    lastStatus.updates = info;
    showUpdates(info);
    await refresh();
  } catch (error) {
    if (current === session) $("notice").textContent = error.message;
  }
}
$("available").onclick = () => openView("prefs");
$("checkUpdates").onclick = () => update(false);
$("installUpdate").onclick = () => update(true);
$("keepVersion").onclick = async () => {
  if (dirty || saving) {
    $("notice").textContent = tr("Save or cancel changes first.");
    return;
  }
  const { revision, config } = edit;
  const version = lastStatus.updates.current;
  let warning = tr("Keep version {{version}}? Future installs can replace the recovery backup.", {version});
  if (config.updates?.enabled) warning += " " + tr("Automatic installs will resume.");
  const days = config.history_days;
  if (days) warning += " " + (days === 1
    ? tr("Readings older than 1 day will be permanently deleted.")
    : tr("Readings older than {{days}} days will be permanently deleted.", {days}));
  if (!await confirmAction(warning, tr("Keep this version"))) return;
  const current = session;
  try {
    const updates = await api("update/resume", { version, revision });
    if (session !== current) return;
    lastStatus.updates = updates;
    showUpdates(updates);
    $("notice").textContent = tr("Recovery complete");
  } catch (error) {
    if (session === current) $("notice").textContent = error.message;
  }
};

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
let ruleDevices;

function fillSources(config) {
  const list = $("ruleDevices");
  list.replaceChildren();
  // Keep the rows in place when devices exchange roles.
  ruleDevices = [config.nut, ...(config.additional ?? [])].map(original => ({...original, original}));
  // Repeated selections on one row replace that row's previous choice.
  // Switching rows commits the visible order as the next starting point.
  let editing, previousRanks;
  function resetRanks() {
    for (const [device, rank] of previousRanks) device.backup_priority = rank;
  }
  const rows = ruleDevices.map((nut, index) => {
    const row = document.createElement("label");
    const name = document.createElement("b");
    name.textContent = nut.ups;
    const address = document.createElement("span");
    address.className = "source";
    address.textContent = endpoint(nut);
    const choice = document.createElement("select");
    choice.className = "pointer";
    choice.setAttribute("aria-label", tr("Power source for {{source}}", {source:sourceName(nut)}));
    choice.onchange = async () => {
      if (choice.value === "main") {
        choice.value = nut.backup_priority ?? "";
        // Apply only the final swap to the original list. Cycling through
        // candidates must not reorder monitors or lose registration on undo.
        const ordered = rows.map(row => row.nut);
        if (!await promote(ordered, index, nut, ruleDevices[0])) return;
        ruleDevices = ordered;
        if (nut.original.secondary) nut.secondary = true;
        if (editing === nut) {
          resetRanks();
          delete nut.backup_priority;
        }
        editing = undefined;
      } else {
        if (editing !== nut) {
          editing = nut;
          previousRanks = new Map(ruleDevices.map(device => [device, device.backup_priority]));
        } else resetRanks();
        setPriority(ruleDevices, nut, Number(choice.value) || undefined);
      }
      sync();
      updateDirty("editor");
    };
    row.append(name, address, choice);
    list.append(row);
    return { nut, choice };
  });
  function sync() {
    $("contact_loss_seconds").min = 2 * (ruleDevices[0].poll_seconds ?? config.poll_seconds);
    for (const {nut, choice} of rows) {
      choice.disabled = nut === ruleDevices[0];
      priorityOptions(choice, ruleDevices, nut, true);
    }
  }
  sync();
}

function fillRules(config) {
  fillSources(config);
  const rules = config.shutdown;
  $("powerAction").value = rules.action ?? "shutdown";
  $("powerAction").onchange = () => {
    $("suspendWarning").hidden = $("powerAction").value === "shutdown";
  };
  $("powerAction").onchange();
  $("reason").replaceChildren();
  $("reason").add(new Option(tr("Windows default"), ""));
  for (const [code, label] of Object.entries(edit.reasons ?? {}))
    $("reason").add(new Option(label + " (" + code + ")", code));
  $("reasonRow").hidden = !Object.keys(edit.reasons ?? {}).length;
  $("reason").value = rules.reason ?? "";
  $("dry_run").checked = rules.dry_run;
  $("force").value = rules.force ? "force" : "normal";
  $("force").onchange = () => {
    setText("forceHint", $("force").value === "force"
      ? tr("Windows closes apps without warning. Unsaved work can be lost.")
      : tr("Apps can ask you to save and block shutdown."));
  };
  $("force").onchange();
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
    } else suffix.textContent = tr(unit);
    if (key !== "contact_loss_seconds") input.min = 0;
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
  $("nutLogin").hidden = !$("authenticate").checked;
  if ($("nutLogin").hidden) {
    // Discard the replacement as a pair, including after a device switch.
    const saved = savedLogin(connections[targetIndex]);
    if (saved && $("nutUsername").value) $("nutUsername").value = saved.username;
    $("nutPassword").value = "";
    delete connections[targetIndex].pendingPassword;
  }
  const current = connections[targetIndex];
  $("nutPassword").placeholder = current.pendingPassword ? tr("New password entered") :
    !current.credential || !$("nutUsername").value ? "" :
    savedLogin(current) && !edit.missing_credentials?.includes(current.credential)
      ? tr("Saved") : tr("Re-enter password");
  $("secondary").disabled = !$("authenticate").checked;
  if ($("secondary").disabled) $("secondary").checked = false;
};

function fillPage(doc, index = 0) {
  edit = doc;
  connections = [];
  $("nutPassword").value = "";
  dirty = false;
  $("notice").textContent = "";
  resetProbe();
  if (page === "device") {
    connections = [doc.config.nut, ...(doc.config.additional ?? [])].map(original => ({...original, original}));
    if (typeof index === "string") {
      const target = connections.findIndex(nut => sourceName(nut) === index);
      editTarget(Math.max(0, target));
      if (target < 0) $("notice").textContent = tr("UPS no longer configured.");
    } else editTarget(connections[index] ? index : 0);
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
    trackChanges("connection");
  } else if (page === "prefs") {
    $("desktopTitle").hidden = $("desktopSettings").hidden = !doc.desktop;
    $("notifications").checked = doc.config.notifications;
    $("power_api_enabled").checked = doc.config.power_api_enabled;
    $("autoUpdate").checked = doc.config.updates?.enabled ?? false;
    $("weekday").value = doc.config.updates?.day ?? 0;
    $("updateTime").value = doc.config.updates?.time ?? "03:00";
    $("autoUpdate").onchange();
    if (lastStatus?.updates) showUpdates(lastStatus.updates);
    $("language").value = locale;
    $("prefZone").value = zone.value;
    $("prefZone").onchange();
    trackChanges("prefs");
  }
}
function setPage(next) {
  if (next !== page) {
    $("savedConfig").hidden = true;
    $("showConfig").setAttribute("aria-expanded", "false");
    hideHelp();
    window.scrollTo(0, 0);
  }
  if (page === "device" && next !== page) clearDeviceReading();
  if (page === "archive" && next !== page) {
    cancelArchive();
    $("eventDevice").value = $("eventType").value = "";
  }
  page = next;
  if (lastStatus?.updates) showUpdates(lastStatus.updates);
  for (const [id, nav] of [
    ["overview", "home"],
    ["device", "deviceNav"],
    ["archive", "historyNav"],
    ["prefs", "preferences"],
  ]) {
    $(id).hidden = page !== id;
    if (page === id) $(nav).setAttribute("aria-current", "page");
    else $(nav).removeAttribute("aria-current");
  }
  if (lastStatus && page === "overview") renderHistory(lastStatus);
}
setPage("overview");
async function openView(next, source, {end, range, focusConnection, filterEvents} = {}) {
  if (saving || modal) return;
  const current = session,
    request = ++editorRequest;
  try {
    const doc = ["overview", "archive"].includes(next) ? null : next === "raw" ? edit : await api("config");
    if (current !== session || request !== editorRequest || $("warningDialog").onclose) return;
    if (dirty && !await confirmAction(tr("Discard unsaved changes?"), tr("Discard"))) return;
    if (current !== session || request !== editorRequest) return;
    if (next === "editor" || next === "raw" || next === "shared" || next === "retention") {
      if (next !== "raw" || dirty) fillPage(doc, savedSelection());
      modal = next;
      if (next === "editor") fillRules(doc.config);
      else if (next === "shared") $("sharedPoll").value = doc.config.poll_seconds;
      else if (next === "retention") $("history_days").value = doc.config.history_days || "";
      else $("yaml").value = doc.yaml;
      trackChanges(next);
      $(modal + "Problem").textContent = "";
      $(modal).showModal();
    } else {
      if (next === "device") {
        $("deviceSearch").value = "";
        $("deviceSearch").oninput();
      }
      setPage(next);
      const adding = next === "device" && source === "add";
      fillPage(doc, next === "device" && !adding ? source : undefined);
      if (adding) $("addUps").onclick();
      else if (next === "device" && focusConnection && (!source || savedSelection() === source)) openConnection();
      else if (next === "device") await refresh();
      if (next === "archive") await loadArchive({end, source, range}, filterEvents);
    }
  } catch (error) {
    if (current === session && request === editorRequest) $("notice").textContent = error.message;
  }
}
$("deviceNav").onclick = () => openView("device");
$("primaryDevice").onclick = $("pcSource").onclick = () => openView("device", sourceName(lastStatus));
$("editPrimary").onclick = () => openView("device", sourceName(lastStatus), {focusConnection:true});
$("addMonitor").onclick = () => openView("device", "add", {focusConnection:true});
$("openRetention").onclick = () => openView("retention");
$("historyNav").onclick = () => openView("archive");
chartHover($("plot"));
chartHover($("archivePlot"));
$("plotSource").onchange = () => renderHistory(lastStatus);
$("allEvents").onclick = async () => {
  await openView("archive", $("plotSource").value, {
    end: plotPage?.data?.generated_at_ms ?? lastStatus.generated_at_ms, range: minutes, filterEvents: true,
  });
  if (page === "archive") {
    $("eventSection").focus();
    $("eventSection").scrollIntoView();
  }
};
$("home").onclick = () => openView("overview");
$("preferences").onclick = () => openView("prefs");
$("rules").onclick = () => openView("editor");
$("openShared").onclick = () => openView("shared");
$("editYaml").onclick = () => openView("raw");
$("copy").onclick = async () => {
  try {
    await navigator.clipboard.writeText(edit.yaml);
    $("notice").textContent = tr("YAML copied");
  } catch {
    $("notice").textContent = tr("Clipboard unavailable. Select and copy the YAML manually.");
  }
};
let connections, targetIndex;
// A draft can be renamed, promoted or discarded. Keep its saved identity
// when another editor refreshes the Devices page.
function savedSelection() {
  const original = page === "device" && connections?.[targetIndex]?.original;
  return original?.ups ? sourceName(original) : 0;
}
$("showConfig").onclick = () => {
  const preview = $("savedConfig");
  preview.hidden = !preview.hidden;
  $("showConfig").setAttribute("aria-expanded", String(!preview.hidden));
};

// Use the top layer so the help stays visible inside narrow panels.
const help = $("help");
let helpButton;
function showHelp(button) {
  helpButton = button;
  help.textContent = button.getAttribute("aria-label");
  positionHelp();
}
function positionHelp() {
  if (!helpButton) return;
  const rect = helpButton.getBoundingClientRect();
  // Scrolling out of view does not end keyboard focus. Escape and blur do.
  if (rect.bottom <= 0 || rect.top >= innerHeight || !rect.width) return help.hidePopover();
  if (!help.matches(":popover-open")) help.showPopover();
  help.style.left = Math.max(8, Math.min(rect.left, innerWidth - help.offsetWidth - 8)) + "px";
  const top = rect.bottom + help.offsetHeight + 8 < innerHeight
    ? rect.bottom + 6 : rect.top - help.offsetHeight - 6;
  help.style.top = Math.max(8, top) + "px";
}
function hideHelp() {
  helpButton = null;
  help.hidePopover?.();
}
for (const button of document.querySelectorAll(".info")) {
  if (!help.showPopover) {
    const syncTitle = () => { button.title = button.getAttribute("aria-label"); };
    syncTitle();
    i18next.on("languageChanged", syncTitle);
    continue;
  }
  button.onmouseenter = button.onfocus = () => showHelp(button);
  button.onmouseleave = button.onblur = () => {
    if (button !== helpButton || button.matches(":hover, :focus-visible")) return;
    const next = document.querySelector(".info:hover, .info:focus-visible");
    if (next) showHelp(next);
    else hideHelp();
  };
}
document.onkeydown = event => {
  if (event.key !== "Escape" || event.defaultPrevented) return;
  $("timelineTip").hidden = true;
  if (!helpButton) return;
  if (help.matches(":popover-open")) event.preventDefault();
  hideHelp();
};
document.onpointerdown = event => {
  if (!$("timelineTip").hidden && !event.target.closest(".timelineBar")) $("timelineTip").hidden = true;
};
document.onscroll = () => {
  $("timelineTip").hidden = true;
  positionHelp();
};
$("connection").onscroll = $("editor").onscroll = positionHelp;

function editTarget(index) {
  resetProbe();
  targetIndex = index;
  $("addUps").disabled = connections.length >= 16;
  $("removeUps").hidden = index === 0 || !connections[index].original.ups;
  $("secondaryRow").hidden = index !== 0;
  $("makeMain").hidden = $("backupPriority").hidden = index === 0;
  $("powerRole").hidden = index === 0;
  const nut = connections[index];
  $("poll_seconds").value = nut.poll_seconds ?? "";
  $("poll_seconds").placeholder = edit.config.poll_seconds;
  priorityOptions($("backupPriority"), connections, nut);
  for (const key of ["host", "port", "ups"]) $(key).value = nut[key];
  $("nutUsername").value = nut.username ?? "";
  $("nutPassword").value = "";
  $("authenticate").checked = nut.authenticate;
  $("secondary").checked = nut.secondary ?? false;
  updateAuthentication();
  if (lastStatus) showDevice(lastStatus);
}

// Offer occupied positions for reordering, plus the next available slot.
// Keep sparse priorities from hand-edited YAML selectable.
function priorityOptions(priority, devices, selected, includeMain = false) {
  priority.className = "pointer " + roleClass(selected, selected !== devices[0]);
  const current = selected.backup_priority;
  const ranks = new Set(devices.map(n => n.backup_priority).filter(Boolean));
  let next = 1;
  while (ranks.has(next)) next++;
  if (next <= 15 && (!current || next < Math.max(...ranks))) ranks.add(next);
  const original = selected.original;
  if (original?.backup_priority) ranks.add(original.backup_priority);
  priority.replaceChildren();
  if (includeMain) {
    priority.add(new Option(tr("Main UPS"), "main"));
    if (selected === devices[0]) {
      priority.value = "main";
      return;
    }
  }
  priority.add(new Option(tr("Monitor Only"), ""));
  for (const rank of [...ranks].sort((a, b) => a - b)) {
    const other = devices.find(n => n.backup_priority === rank);
    const label = other && rank !== current ? " · " + other.ups : "";
    priority.add(new Option(tr("Backup {{rank}}", {rank}) + label, String(rank)));
  }
  priority.value = current ?? "";
}

function updateAuthentication() {
  const {host, port} = readTarget();
  const remote = targetIndex !== 0 && (port !== connections[0].port ||
    host.toLowerCase() !== connections[0].host.toLowerCase());
  $("authLimit").textContent = remote
    ? tr("Use this UPS’s own credentials on a different server.")
    : tr("Leave both fields blank to use the NUT credentials from the environment.");
  $("authenticate").onchange();
}

function storedLogin(draft) {
  if (!draft.credential) return;
  return [edit.config.nut, ...(edit.config.additional ?? [])]
    .find(device => device.credential === draft.credential);
}

// Discard the paired username whenever a replacement password is forgotten.
// Keep unrelated draft edits, including deliberate username-only changes.
function discardReplacement(draft, visible) {
  if (!draft.pendingPassword && !(visible && $("nutPassword").value)) return;
  const saved = storedLogin(draft);
  if (saved) {
    draft.username = saved.username;
    if (visible) $("nutUsername").value = saved.username;
  }
  delete draft.pendingPassword;
  if (visible) $("nutPassword").value = "";
}

function savedLogin(draft) {
  const saved = storedLogin(draft);
  const port = $("port").value === "" ? 3493 : $("port").valueAsNumber;
  if (saved && saved.host.toLowerCase() === $("host").value.toLowerCase() &&
      saved.port === port && saved.ups === $("ups").value) return saved;
}

function readTarget() {
  const host = $("host").value;
  const draft = connections[targetIndex];
  const original = draft.original.host;
  // A missing reference is cleared only when disabling an active login.
  const disableMissing = draft.authenticate && edit.missing_credentials?.includes(draft.credential);
  const username = $("authenticate").checked ? $("nutUsername").value || undefined :
    $("nutUsername").value && !disableMissing ? storedLogin(draft)?.username : undefined;
  const pendingPassword = $("authenticate").checked
    ? $("nutPassword").value || draft.pendingPassword : undefined;
  return {
    original: draft.original,
    // Keep the existing archive key when only the host's capitalization changes.
    host: original && host.toLowerCase() === original.toLowerCase() ? original : host,
    ups: $("ups").value,
    port: $("port").value === "" ? 3493 : $("port").valueAsNumber,
    authenticate: $("authenticate").checked,
    username,
    credential: username ? draft.credential : undefined,
    pendingPassword,
    poll_seconds: $("poll_seconds").value === "" ? undefined : $("poll_seconds").valueAsNumber,
    backup_priority: draft.backup_priority,
    secondary: targetIndex === 0 && $("secondary").checked,
  };
}

async function promote(devices, index, main, previous = devices[0]) {
  const registration = previous.secondary ? " " + tr("NUT secondary registration will turn off.") : "";
  if (!await confirmAction(tr("Make {{source}} the main UPS?", {source:sourceName(main)}) + "\n\n" +
      tr("{{source}} will become monitor-only.", {source:sourceName(previous)}) + registration, tr("Assign as Main UPS"))) return false;
  delete main.backup_priority;
  previous.secondary = false;
  devices[index] = devices[0];
  devices[0] = main;
  return true;
}

$("makeMain").onclick = async () => {
  if (!targetIndex || saving || !$("connectionForm").reportValidity()) return;
  if (!await promote(connections, targetIndex, readTarget())) return;
  restorePriorities();
  editTarget(0);
  updateDirty("connection");
  $("host").focus();
};

function setPriority(devices, selected, rank) {
  const other = rank && devices.find(n => n.backup_priority === rank);
  if (other && other !== selected) {
    if (selected.backup_priority) {
      other.backup_priority = selected.backup_priority;
    } else {
      // Insert a new backup without changing the order of existing feeds.
      // Shift toward the previous free slot if the last ranks are full.
      const slots = new Map(devices.map(n => [n.backup_priority, n]));
      let free = rank;
      while (slots.has(free)) free++;
      if (free > 15) {
        free = rank;
        while (slots.has(free)) free--;
      }
      const step = Math.sign(free - rank);
      for (let i = rank; i !== free; i += step) slots.get(i).backup_priority += step;
    }
  }
  selected.backup_priority = rank;
}

// Connection edits only one UPS. Replay the final choice against saved
// ranks, so browsing options cannot reorder the other devices.
function restorePriorities() {
  for (const nut of connections) nut.backup_priority = nut.original.backup_priority;
  delete connections[0].backup_priority;
}

$("backupPriority").onchange = () => {
  if (!targetIndex || saving) return;
  restorePriorities();
  setPriority(connections, connections[targetIndex], Number($("backupPriority").value) || undefined);
  priorityOptions($("backupPriority"), connections, connections[targetIndex]);
  showDevice(lastStatus);
  updateDirty("connection");
};

let previousSelection;
function openConnection(adding = false) {
  editorRequest++;
  previousSelection = targetIndex;
  modal = "connection";
  $("connectionTitle").textContent = adding ? tr("Add UPS") : tr("Connection") + " · " + connections[targetIndex].ups;
  $("connectionsave").textContent = adding ? tr("Add UPS") : tr("Save changes");
  $("connectionProblem").textContent = "";
  if (adding) {
    const {host, port} = connections[targetIndex];
    const original = {host, port, ups: "", authenticate: false, secondary: false};
    connections.push({...original, original});
    editTarget(connections.length - 1);
    updateDirty("connection");
  }
  $("connection").showModal();
  $(adding ? "ups" : "host").focus();
}
$("deviceConnection").onclick = () => openConnection();
$("addUps").onclick = () => {
  if (saving) return;
  if (connections.length >= 16) {
    $("notice").textContent = tr("You can monitor up to 16 UPS devices.");
    return;
  }
  openConnection(true);
};
$("removeUps").onclick = async () => {
  if (!targetIndex || saving) return;
  const {revision, config} = structuredClone(edit);
  const [removed] = config.additional.splice(targetIndex - 1, 1);
  const warning = dirty ? " " + tr("Unsaved changes will be discarded.") : "";
  if (await confirmAction(tr("Remove {{source}}? Its history will be kept.", {source:sourceName(removed)}) + warning, tr("Remove UPS")))
    await save("connection", {revision, config}, 0);
};

// Probe only the visible draft. An incomplete or duplicate name in another
// draft should never redirect discovery or a connection test.
function probeDraft() {
  const { revision, config } = structuredClone(edit);
  updateAuthentication();
  config.nut = readTarget();
  // A probe temporarily treats this device as main. Its poll interval
  // need not satisfy shutdown rules for a different UPS.
  delete config.nut.poll_seconds;
  config.poll_seconds = edit.config.nut.poll_seconds ?? config.poll_seconds;
  delete config.nut.backup_priority;
  config.additional = [];
  return connectionRequest(revision, config, targetIndex !== 0);
}

function connectionRequest(revision, config, monitorOnly = false) {
  const passwords = {};
  function strip({ pendingPassword, original, ...nut }, index) {
    // Keep disabled logins in the draft for undo, but never send them
    // with a different server or UPS, even on a connection probe.
    if (!nut.authenticate && nut.credential && (nut.host.toLowerCase() !== original.host.toLowerCase() ||
        nut.port !== original.port || nut.ups !== original.ups)) {
      delete nut.credential;
      delete nut.username;
    }
    if (pendingPassword) passwords[index] = pendingPassword;
    return nut;
  }
  config.nut = strip(config.nut, 0);
  config.additional = config.additional.map((nut, i) => strip(nut, i + 1));
  const request = { revision, config };
  if (monitorOnly) request.monitor_only = true;
  if (Object.keys(passwords).length) request.passwords = passwords;
  return request;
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
  $("result").textContent = tr("Searching…");
  try {
    const body = probeDraft();
    body.config.nut.secondary = false;
    const devices = await api("discover", body);
    if (request !== probeRequest) return;
    const entries = Object.entries(devices);
    const list = $("devices");
    list.replaceChildren();
    list.add(new Option(tr("Select a UPS"), ""));
    for (const [name, description] of entries)
      list.add(new Option(description ? name + " · " + description : name, name));
    list.hidden = !entries.length;
    $("result").textContent = entries.length ? "" : tr("No devices found. Enter the UPS name manually.");
    if (entries.length) $("devicesButton")?.focus();
  } catch (error) {
    if (request === probeRequest) $("result").textContent = error.message;
  } finally {
    if (request === probeRequest) $("discover").disabled = false;
  }
};
$("devices").onchange = () => {
  if (!$("devices").value) return;
  $("ups").value = $("devices").value;
  updateAuthentication();
  if (lastStatus) showDevice(lastStatus);
  updateDirty("connection");
  resetProbe();
  $("ups").focus();
};
$("test").onclick = async () => {
  if (!$("connectionForm").reportValidity()) return;
  resetProbe();
  const request = probeRequest;
  $("test").disabled = true;
  $("result").className = "";
  $("result").textContent = tr("Testing…");
  try {
    await api("test-connection", probeDraft());
    if (request === probeRequest) {
      $("result").className = "success";
      $("result").textContent = tr("Connection successful");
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
    [config.nut, ...config.additional] = ruleDevices.map(({original, ...nut}) => nut);
    if ("action" in config.shutdown) config.shutdown.action = $("powerAction").value;
    if ("reason" in config.shutdown) config.shutdown.reason = $("reason").value || null;
    config.shutdown.dry_run = $("dry_run").checked;
    config.shutdown.force = $("force").value === "force";
    for (const key of criteria) {
      const scale = $(key + "Unit").value === "min" ? 60 : 1;
      config.shutdown[key] = $(key).disabled ? null : $(key).valueAsNumber * scale;
    }
  } else if (kind === "shared") {
    config.poll_seconds = $("sharedPoll").valueAsNumber;
  } else if (kind === "retention") {
    config.history_days = $("history_days").valueAsNumber || 0;
  } else if (kind === "prefs") {
    if (config.updates) {
      config.updates.enabled = $("autoUpdate").checked;
      config.updates.day = Number($("weekday").value);
      config.updates.time = $("updateTime").value || config.updates.time;
    }
    if (edit.desktop) config.notifications = $("notifications").checked;
    config.power_api_enabled = $("power_api_enabled").checked;
  } else {
    const devices = connections.with(targetIndex, readTarget());
    config.nut = devices[0];
    config.additional = devices.slice(1);
    return connectionRequest(revision, config);
  }
  return { revision, config };
}
// Compare effective values, not input events. The selected row, search,
// connection probes and display units have no effect on saved settings.
function deviceValues(nut) {
  return [nut.host, nut.port, nut.ups, !!nut.authenticate, nut.username, nut.credential,
    nut.pendingPassword, nut.poll_seconds, nut.backup_priority, !!nut.secondary];
}
function untouchedAddition(nut) {
  // Only the last additional row can be dismissed without validation.
  // A newly added device may since have become the main UPS.
  return targetIndex > 0 && targetIndex === connections.length - 1 &&
    !nut.original.ups && !$("port").validity?.badInput &&
    JSON.stringify(deviceValues(nut)) === JSON.stringify(deviceValues(nut.original));
}
function formValues(kind) {
  if (kind === "connection") {
    const devices = connections.with(targetIndex, readTarget());
    // Opening Add UPS alone does not change the saved configuration.
    if (untouchedAddition(devices[targetIndex])) devices.pop();
    return JSON.stringify(devices.map(deviceValues));
  }
  if (kind === "shared") return $("sharedPoll").valueAsNumber;
  if (kind === "raw") return $("yaml").value;
  if (kind === "prefs") return JSON.stringify([draft(kind).config, $("prefZone").value, $("language").value]);
  if (kind === "retention") return $("history_days").valueAsNumber || 0;
  // An enabled but empty numeric field serializes to null like a disabled
  // rule. Keep the switch state so Save can show the required-field error.
  return JSON.stringify([draft(kind).config.shutdown, ruleDevices.map(deviceValues),
    criteria.map(key => $(key).disabled)]);
}

function trackChanges(kind) {
  $(kind + "Form").initial = formValues(kind);
  updateDirty(kind);
}

function updateDirty(kind) {
  const changed = formValues(kind) !== $(kind + "Form").initial;
  $(kind + "save").disabled = saving || !changed;
  if (kind === "connection" || kind === "prefs") dirty = changed;
  return changed;
}

function dismiss() {
  if (saving) return;
  hideHelp();
  $(modal).close();
  modal = undefined;
}
for (const kind of ["connection", "prefs", "editor", "raw", "shared", "retention"]) {
  $(kind + "Form").onsubmit = (event) => {
    event.preventDefault();
    if (saving || !updateDirty(kind)) return;
    return kind === "retention" ? saveRetention() : save(kind);
  };
  $(kind + "Form").onchange = () => updateDirty(kind);
  if (kind === "connection") {
    $(kind + "Form").oninput = (event) => {
      if (event?.target === $("devices")) return;
      if (event?.target === $("host") || event?.target === $("port")) {
        discardReplacement(connections[targetIndex], true);
        updateAuthentication();
      }
      if (event?.target === $("nutPassword") ||
          (event?.target === $("nutUsername") && !$("nutUsername").value)) {
        delete connections[targetIndex].pendingPassword;
      }
      if ([$("ups"), $("nutPassword"), $("nutUsername")].includes(event?.target)) updateAuthentication();
      if (lastStatus) showDevice(lastStatus);
      updateDirty(kind);
      resetProbe();
    };
  } else {
    $(kind + "Form").oninput = () => updateDirty(kind);
  }
  const cancel = () => {
    if (saving) return;
    if (kind !== "prefs") dismiss();
    if (kind === "connection") fillPage(edit, previousSelection);
    if (kind === "prefs") fillPage(edit, savedSelection());
  };
  $(kind + "cancel").onclick = cancel;
  if (kind !== "prefs") {
    $(kind + "Close").onclick = cancel;
    $(kind).oncancel = (event) => {
      event.preventDefault();
      cancel();
    };
  }
}
async function save(kind, body = draft(kind), selection = kind === "connection" ? targetIndex : savedSelection()) {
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
    // Disconnect may have cleared a replacement password during the request.
    if (!saved && kind === "connection") updateDirty(kind);
  }
  if (kind === "prefs") {
    if ($("language").value !== locale) {
      // Calendar listeners format weekdays during the language change.
      formatters.clear();
      setLanguage($("language").value);
      labels = statusLabels();
      fillWeekdays();
      loginMode(false);
      for (const option of localOptions) option.text = tr("Local ({{zone}})", {zone:localZone});
      for (const id of ["identity", "electrical", "deviceMetrics", "health", "devicePicker"]) $(id).replaceChildren();
      variableRows = undefined;
      if (!$("updateToast").hidden) updateToastLabel();
    }
    zone.value = $("prefZone").value;
    zone.onchange();
  }
  if (modal) dismiss();
  if (kind === "connection") $("deviceSearch").value = "";
  fillPage(saved ?? edit, selection);
  $("notice").textContent = tr("Changes saved");
  // A status request can disconnect while the save is committing.
  // Retire the saved draft even if the next sign-in is still pending.
  if (!lastStatus || !saved) return;
  show(saved.status, requestedAt);
  await refresh();
}

async function saveRetention() {
  const days = $("history_days").valueAsNumber;
  if (days && !await confirmAction(days === 1
    ? tr("Permanently delete readings older than 1 day for all UPS sources?")
    : tr("Permanently delete readings older than {{days}} days for all UPS sources?", {days}), tr("Delete readings"))) return;
  await save("retention");
  if (!modal && page === "archive" && lastStatus) await reloadArchive?.();
}

function facts(id, fields) {
  const list = $(id);
  fields.forEach(([name, value, hidden = false, main], index) => {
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
    if (main) {
      if (reading.textContent === text + " " + tr("Main UPS")) return;
      const role = document.createElement("span");
      roleBadge(role, main, 0);
      reading.textContent = text + " ";
      reading.append(role);
    } else if (reading.textContent !== text) reading.textContent = text;
  });
}

function registrationStatus(data) {
  if (!data.secondary) return tr("Off");
  return data.dry_run ? tr("Inactive in dry run") : monitorMessage(data.registration) || tr("Connecting…");
}

let selectedDevice = "";
$("deviceHistory").onclick = () => openView("archive", selectedDevice || sourceName(lastStatus));
$("deviceSearch").oninput = () => {
  const query = $("deviceSearch").value.trim().toLowerCase();
  let matches = 0;
  for (const button of $("devicePicker").children) {
    button.hidden = !button.title.toLowerCase().includes(query);
    if (!button.hidden) matches++;
  }
  $("noDevice").hidden = !!matches;
};

function showDirectory(drafts, readings, selectedIndex) {
  const picker = $("devicePicker");
  $("deviceSearch").hidden = drafts.length < 2;
  if ($("deviceSearch").hidden) $("deviceSearch").value = "";
  if (picker.children.length !== drafts.length) {
    picker.replaceChildren();
    drafts.forEach((nut, i) => {
      const button = upsButton(nut, roleName(nut, i), () => {
        if (saving || i === targetIndex) return;
        const current = readTarget();
        if (untouchedAddition(current)) {
          connections.pop();
        } else {
          if (!$("connectionForm").reportValidity()) return;
          connections[targetIndex] = current;
        }
        editTarget(i);
        updateDirty("connection");
        if (!$("deviceHistory").disabled) return refresh();
      });
      const title = document.createElement("span");
      title.className = "row";
      title.append(document.createElement("b"), document.createElement("span"));
      const address = document.createElement("span");
      address.className = "source";
      const status = document.createElement("span");
      status.className = "row";
      status.append(document.createElement("span"), document.createElement("b"));
      const charge = document.createElement("meter");
      charge.max = 100;
      charge.setAttribute("aria-label", tr("Battery charge"));
      button.append(title, address, status, charge);
      picker.append(button);
    });
  }
  drafts.forEach((nut, i) => {
    const button = picker.children[i];
    button.setAttribute("aria-pressed", i === selectedIndex);
    button.title = (nut.ups || tr("New UPS")) + " · " + endpoint(nut);
    button.setAttribute("aria-label", roleName(nut, i) + " " + button.title);
    const [title, address, status, charge] = button.children;
    title.children[0].textContent = nut.ups || tr("New UPS");
    roleBadge(title.children[1], nut, i);
    address.textContent = endpoint(nut);
    const live = readings[i];
    if (live) showPower(status.children[0], live);
    else {
      status.children[0].className = "draftState";
      status.children[0].textContent = live === null ? tr("Unsaved") : tr("No data");
    }
    status.children[1].textContent = live ? metrics(live.state)[0] : "";
    charge.hidden = live?.state.battery_percent == null;
    charge.value = live?.state.battery_percent ?? 0;
  });
  $("deviceSearch").oninput();
}

// Another dashboard can change the configuration between status polls.
// Only replace a clean editor, checking again after the network request.
async function refreshDevices(request) {
  const previous = edit;
  const active = () => request === statusRequest && page === "device" && edit === previous;
  const editing = () => dirty || saving || modal || $("warningDialog").open || !connections[targetIndex].original.ups;
  const warn = () => {
    if (!$("notice").textContent || $("notice").textContent === tr("Changes saved"))
      setText("notice", tr("Settings changed elsewhere. Reopen Devices to load the latest configuration."));
  };
  if (editing()) return warn();
  try {
    const doc = await api("config");
    if (!active()) return;
    if (editing()) return warn();
    fillPage(doc, savedSelection());
  } catch {
    if (active()) warn();
  }
}

function showDevice(primary) {
  // Keep the saved devices live behind Add UPS, even if the new UPS
  // takes over a backup position or becomes the main UPS in the draft.
  const adding = !connections[targetIndex].original.ups;
  const index = adding ? previousSelection : targetIndex;
  const drafts = adding ? [edit.config.nut, ...(edit.config.additional ?? [])]
    : connections.with(targetIndex, readTarget());
  const live = [primary, ...(primary.additional ?? [])];
  // Never pair a draft with a reading from another endpoint or login.
  const readings = drafts.map((nut, i) => {
    const original = nut.original ?? nut;
    if (!original.ups || (i === 0) !== (original === edit.config.nut) ||
        JSON.stringify(deviceValues(nut)) !== JSON.stringify(deviceValues(original))) return null;
    return live.find((device, j) => (i === 0) === (j === 0) && sourceName(device) === sourceName(nut) &&
      (device.backup_priority ?? null) === (nut.backup_priority ?? null));
  });
  showDirectory(drafts, readings, index);
  const nut = drafts[index];
  const selected = index !== 0;
  const source = sourceName(nut);
  const data = readings[index];
  // Keep polling the device behind the dialog, even while adding a new
  // UPS or promoting an unsaved draft. Cancel can then restore its details.
  if (modal !== "connection") selectedDevice = selected ? savedSelection() : "";
  $("deviceHistory").disabled = !data;
  setText("deviceName", nut.ups || tr("New UPS"));
  roleBadge($("deviceRole"), nut, selected);
  setText("deviceSource", endpoint(nut));
  setText("connectionStats", !adding && data?.state.sampled_at && !data.nut_error ? summary(data.state) : "");
  const [battery, duration, percent] = metrics(data?.state ?? {});
  facts("deviceMetrics", [[tr("Battery charge"), battery], [tr("Runtime"), duration], [tr("UPS load"), percent]]);
  for (const id of ["devicePower", "infoPanel", "electricalPanel", "variablePanel"]) $(id).hidden = !data;
  if (!data) {
    clearDeviceReading();
    renderVariables({});
    for (const id of ["identity", "electrical"]) $(id).replaceChildren();
    $("deviceState").textContent = data === null ? tr("Unsaved connection") : tr("No current UPS data");
    return;
  }
  if (source !== variableSource || !data.state.sampled_at) {
    variableSource = source;
    clearDeviceReading();
  }
  // Save and countdown replies are summaries. Keep the last detailed
  // reading and its own timestamp until the immediate refresh arrives.
  if (data.variables || !deviceReading) deviceReading = data;
  const v = deviceReading.variables ?? {};
  renderVariables(deviceReading);
  showPower($("devicePower"), data);
  $("deviceState").textContent = monitorMessage(deviceReading.nut_error) || (deviceReading.state.sampled_at
    ? tr("Updated {{time}}", {time:formatDate(deviceReading.state.sampled_at)}) : tr("No current UPS data"));
  facts("identity", [
    [tr("Manufacturer"), v["device.mfr"] || v["ups.mfr"]],
    [tr("Model"), v["device.model"] || v["ups.model"]],
    [tr("Serial number"), v["device.serial"] || v["ups.serial"]],
    [tr("Firmware"), v["ups.firmware"]], [tr("Driver"), v["driver.name"]],
    [tr("Status"), v["ups.status"]],
    [tr("Secondary"), registrationStatus(data), !!selected],
  ]);
  function measurement(key, unit) {
    const raw = v[key]?.trim();
    const n = Number(raw);
    if (!raw || !Number.isFinite(n) || (unit !== "°C" && n < 0)) return;
    return measurementNumber.format(n) + " " + unit;
  }
  const watts = measurement("ups.realpower", "W") ?? measurement("output.realpower", "W");
  const rated = Number(v["ups.realpower.nominal"]);
  const load = deviceReading.state.load_percent;
  const estimate = rated > 0 && load != null ? rated * load / 100 : NaN;
  facts("electrical", [
    [tr("Input voltage"), measurement("input.voltage", "V")],
    [tr("Output voltage"), measurement("output.voltage", "V")],
    [tr("Battery voltage"), measurement("battery.voltage", "V")],
    [tr("Input frequency"), measurement("input.frequency", "Hz")],
    [tr("Output frequency"), measurement("output.frequency", "Hz")],
    [tr("Electrical power"), watts ?? (Number.isFinite(estimate) ? tr("{{watts}} W (estimated)", {watts:measurementNumber.format(Math.round(estimate))}) : null)],
    [tr("UPS temperature"), measurement("ups.temperature", "°C")],
    [tr("Battery temperature"), measurement("battery.temperature", "°C")],
    [tr("Apparent power"), measurement("ups.power", "VA")],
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
  $("variableCount").textContent = data.variables_truncated ? tr("{{total}} (partial)", {total:entries.length}) : String(entries.length);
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
      button.title = tr("Read description");
      button.onclick = async () => {
        const request = ++descriptionRequest, current = session;
        const target = $("variableDescription");
        target.textContent = key + " · " + tr("Loading…");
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
// Space belongs to the search field, not the enclosing disclosure.
$("variableFilter").onkeyup = event => {
  if (event.key === " ") event.preventDefault();
};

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
  // Some upsd versions append the project URL to the VER reply.
  facts("health", [
    [tr("NUT server"), server?.replace(/\s*(?:-\s*)?https?:\/\/\S+$/i, "")],
    [tr("Protocol"), protocol], [tr("Secondary"), registrationStatus(data)],
    [tr("UPS"), data.additional?.length ? sourceName(data) : data.ups + " @ " + data.host, false, data],
    [tr("Variables"), String(data.variable_count ?? 0)],
    [tr("Last reading"), data.state.sampled_at && formatDate(data.state.sampled_at)],
    [tr("Connection error"), monitorMessage(data.nut_error)], [tr("Power action error"), monitorMessage(data.shutdown_error)],
  ]);
}
function filterLog() {
  if (!diagnostics) return;
  const filter = $("logFilter").value.toLowerCase();
  const entries = diagnostics.lines?.filter(line => line.toLowerCase().includes(filter));
  $("logCount").textContent = entries ? tr("{{shown}} of {{total}}", {shown:entries.length, total:diagnostics.lines.length}) : "";
  $("logLines").textContent = entries ? entries.join("\n") || tr("No matching entries") : tr("Log unavailable");
}
async function loadDiagnostics() {
  clearDiagnostics();
  if (!lastStatus || !$("diagnosticDialog").open) return;
  const log = !$("monitorLog").hidden;
  if (!log) showHealth(lastStatus);
  const request = diagnosticRequest;
  $("diagnosticStatus").textContent = log ? tr("Reading log…") : tr("Reading diagnostics…");
  try {
    const result = await api("diagnostics");
    if (request !== diagnosticRequest || !$("diagnosticDialog").open) return;
    diagnostics = result;
    $("diagnosticStatus").textContent = tr("Snapshot") + " · " + formatDate(result.report.generated_at);
    if (log) filterLog();
    else {
      $("exportReport").disabled = false;
      showHealth(lastStatus);
    }
  } catch (error) {
    if (request === diagnosticRequest) $("diagnosticStatus").textContent = error.message;
  }
}
function openDiagnostics(log) {
  editorRequest++;
  $("diagnosticTitle").textContent = log ? tr("Monitor Log") : tr("Main UPS Diagnostics");
  $("monitorLog").hidden = !log;
  $("health").hidden = $("exportReport").hidden = log;
  $("logFilter").value = "";
  $("diagnosticDialog").showModal();
  if (log) $("logFilter").focus();
  return loadDiagnostics();
}
$("openDiagnostics").onclick = () => openDiagnostics(false);
$("openLog").onclick = () => openDiagnostics(true);
$("diagnosticClose").onclick = () => $("diagnosticDialog").close();
$("diagnosticDialog").onclose = () => {
  if (!$("diagnosticDialog").open) clearDiagnostics();
};
$("refreshDiagnostics").onclick = loadDiagnostics;
$("logFilter").oninput = filterLog;
$("exportReport").onclick = () => {
  if ($("exportReport").disabled) return;
  const link = document.createElement("a");
  const file = new Blob([JSON.stringify(diagnostics.report, null, 2)], { type: "application/json" });
  link.href = URL.createObjectURL(file);
  link.download = "wnc-diagnostics.json";
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
};

// Hook commands require a separate short-lived proof of local file access.
let hookDoc, hookBusy = false;
function closeHooks() {
  hookDoc = undefined;
  $("hookCode").value = $("hookYaml").value = $("hooksProblem").textContent = "";
  $("hookList").replaceChildren();
  $("hooks").close();
}
$("openHooks").onclick = () => {
  if (saving || modal || hookBusy) return;
  closeHooks();
  editorRequest++;
  $("hookEditor").hidden = true;
  $("unlockHooks").hidden = false;
  $("hooksSubmit").textContent = tr("Open hooks");
  $("hooks").showModal();
  $("hookCode").focus();
};
$("hooksClose").onclick = $("hooksCancel").onclick = closeHooks;
$("hooks").oncancel = event => {
  event.preventDefault();
  if (!hookBusy) closeHooks();
};

function hookCount() {
  const count = $("hookList").children.length;
  $("noHooks").hidden = count > 0 || !$("hookYaml").hidden;
  $("addHook").disabled = count >= 64;
}
function addHook(entry) {
  const row = $("hookTemplate").content.firstElementChild.cloneNode(true);
  const { event, program, delay } = row.elements;
  event.value = entry.event;
  program.value = entry.program;
  const args = row.querySelector(".hookArgs");
  function addArgument(value) {
    const item = $("hookArgument").content.firstElementChild.cloneNode(true);
    const field = item.querySelector("textarea");
    field.value = value;
    // Textareas normalize CRLF. Keep the literal argv value on unrelated edits.
    field.defaultValue = value;
    item.querySelector("button").onclick = () => item.remove();
    args.append(item);
    return field;
  }
  entry.args.forEach(addArgument);
  row.querySelector(".addArg").onclick = () => addArgument("").focus();
  delay.value = entry.after_seconds;
  event.onchange = () => {
    delay.readOnly = event.value === "before_shutdown";
    if (delay.readOnly) delay.value = 0;
  };
  event.onchange();
  row.querySelector(".removeHook").onclick = () => {
    row.remove();
    hookCount();
  };
  $("hookList").append(row);
  hookCount();
  return row;
}
$("addHook").onclick = () => {
  addHook({ event:"on_battery", program:"", args:[], after_seconds:0 }).elements.event.focus();
};

const hookKeys = ["event", "program", "args", "after_seconds"];
function hookDraft() {
  if (!$("hookYaml").hidden) return { yaml: $("hookYaml").value };
  const entries = Array.from($("hookList").children, row => {
    const { event, program, delay } = row.elements;
    const args = Array.from(row.querySelectorAll(".hookArgs textarea"), field => {
      const original = field.defaultValue;
      return field.value === original.replace(/\r\n?/g, "\n") ? original : field.value;
    });
    return { event:event.value, program:program.value, args, after_seconds:delay.valueAsNumber };
  });
  // Preserve comments and formatting when no registration changed.
  return JSON.stringify(entries, hookKeys) === JSON.stringify(hookDoc.entries, hookKeys) ? { yaml:hookDoc.yaml } : { entries };
}
function showHooks(doc, raw) {
  hookDoc = doc;
  $("unlockHooks").hidden = true;
  $("hookEditor").hidden = false;
  $("hooksSubmit").textContent = tr("Save hooks");
  $("toggleHooks").textContent = raw ? tr("Show registrations") : tr("Edit hooks.yaml");
  $("addHook").hidden = $("hookList").hidden = raw;
  $("hookYaml").hidden = !raw;
  $("hookYaml").value = doc.yaml;
  $("hookList").replaceChildren();
  if (!raw) doc.entries.forEach(addHook);
  hookCount();
}

async function updateHooks(toggle) {
  if (hookBusy || !$("hooksForm").reportValidity()) return;
  const current = session;
  const savingHooks = !!hookDoc && !toggle;
  const problem = $("hooksProblem");
  problem.textContent = "";
  const controls = Array.from($("hooksForm").elements).filter(control => !control.disabled);
  try {
    const draft = hookDoc ? hookDraft() : {};
    hookBusy = true;
    for (const control of controls) control.disabled = true;
    const doc = await api("hooks", {
      code: $("hookCode").value.trim(), revision: hookDoc?.revision, save: savingHooks, ...draft
    });
    if (current !== session) return;
    if (savingHooks) {
      closeHooks();
      $("notice").textContent = tr("Hooks saved");
    } else {
      const large = doc.entries?.reduce((count, hook) => count + hook.args.length, 0) > 512;
      showHooks(doc, !doc.entries || large || (toggle && $("hookYaml").hidden));
      if (large) problem.textContent = tr("Edit lists with more than 512 arguments in YAML.");
      if (!doc.entries) problem.textContent = monitorMessage(doc.problem) || tr("Correct the invalid hooks.yaml before saving.");
    }
  } catch (error) {
    if (current !== session) return;
    problem.textContent = savingHooks && error.cause?.name === "TimeoutError"
      ? tr("Save timed out. Check hooks.yaml before retrying.") : error.message;
    if (typeof error.cause === "string" && error.cause.includes("--edit-hooks")) {
      $("unlockHooks").hidden = false;
      $("hookCode").value = "";
    }
  } finally {
    for (const control of controls) control.disabled = false;
    hookBusy = false;
    hookCount();
    if (current === session && $("hooks").open && document.activeElement === document.body) {
      if (!$("unlockHooks").hidden) $("hookCode").focus();
      else ($("hookYaml").hidden ? $("toggleHooks") : $("hookYaml")).focus();
    }
  }
}
$("toggleHooks").onclick = () => updateHooks(true);
$("hooksForm").onsubmit = event => {
  event.preventDefault();
  return updateHooks(false);
};
