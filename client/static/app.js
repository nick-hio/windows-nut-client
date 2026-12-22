const $ = (id) => document.getElementById(id);
let token, timer, edit, editorMode, lastStatus;
let resumeEditor = false;
let session = 0, statusRequest = 0, editorRequest = 0;
let countdown, deadline;
const zone = $("timezone");
const local = Intl.DateTimeFormat().resolvedOptions().timeZone;
zone.add(new Option(`Local (${local})`, ""));
zone.add(new Option("UTC", "UTC"));
for (const name of Intl.supportedValuesOf?.("timeZone") ?? [])
  zone.add(new Option(name.replaceAll("_", " "), name));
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
function formatDate(timestamp) {
  return new Date(timestamp).toLocaleString(undefined, {
    timeZone: zone.value || undefined,
    dateStyle: "short",
    timeStyle: "medium",
  });
}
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
  $("source").textContent = data.ups + " @ " + data.host;
  $("power").textContent = labels[state.power];
  $("power").className = state.power;
  $("sample").textContent = state.sampled_at
    ? "Updated " + formatDate(state.sampled_at)
    : data.nut_error || "No current UPS data";
  $("charge").style.strokeDasharray = (state.battery_percent ?? 0) + " 100";
  for (const [id, value] of [
    ["battery", state.battery_percent],
    ["load", state.load_percent],
  ])
    $(id).textContent = value == null ? "—" : value + "%";
  const seconds = state.runtime_seconds;
  $("runtime").textContent =
    seconds == null
      ? "—"
      : seconds < 60
        ? seconds + " sec"
        : Math.floor(seconds / 60) + " min";
  $("mode").textContent = data.dry_run ? "Dry run" : "Live";
  $("mode").classList.toggle("live", !data.dry_run);
  if (data.action === "pending") updateCountdown();
  else $("action").textContent = labels[data.action];
  $("failure").textContent = data.shutdown_error
    ? "Last shutdown failed · " + data.shutdown_error
    : "";
  $("warning").hidden = data.dry_run || data.force;
}
async function refresh() {
  clearTimeout(timer);
  const request = ++statusRequest;
  const requestedAt = performance.now();
  try {
    const data = await api("status");
    if (request !== statusRequest) return;
    show(data, requestedAt);
    $("notice").textContent = "";
    timer = setTimeout(refresh, 3000);
  } catch {
    if (request !== statusRequest) return;
    session++;
    clearInterval(countdown);
    token = undefined;
    lastStatus = undefined;
    resumeEditor = $("editor").open;
    $("editor").close();
    $("overview").hidden = $("preferences").hidden = $("logout").hidden = true;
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
    show(data, requestedAt);
    $("error").textContent = "";
    $("login").hidden = true;
    $("token").value = "";
    $("overview").hidden = $("preferences").hidden = $("logout").hidden = false;
    timer = setTimeout(refresh, 3000);
    if (resumeEditor) {
      resumeEditor = false;
      $("editor").showModal();
    }
  } catch (error) {
    if (current === session) $("error").textContent = error.message;
  }
};
$("logout").onclick = () => location.reload();
$("settings").onclick = () => openEditor("yaml");
$("preferences").onclick = () => openEditor("preferences");
$("rules").onclick = () => openEditor("rules");
$("cancel").onclick = $("close").onclick = () => $("editor").close();
$("editor").oncancel = (event) => {
  if ($("save").disabled) event.preventDefault();
};
async function openEditor(mode) {
  const current = session;
  const request = ++editorRequest;
  try {
    const result = await api("config");
    if (current !== session || request !== editorRequest) return;
    edit = result;
  } catch (error) {
    if (current === session && request === editorRequest) $("notice").textContent = error.message;
    return;
  }
  editorMode = mode;
  $("problem").textContent = "";
  $("title").textContent = { rules: "Shutdown rules", yaml: "Configuration", preferences: "Preferences" }[mode];
  const fields = $("fields");
  fields.replaceChildren();
  if (mode === "yaml") {
    const area = document.createElement("textarea");
    area.setAttribute("aria-label", "Configuration YAML");
    area.spellcheck = false;
    area.value = edit.yaml;
    fields.append(area);
  } else {
    const preferences = mode === "preferences";
    const values = preferences ? edit.config : edit.config.shutdown;
    const options = preferences ? [
      ["keep_running_on_close", "Keep running when the Windows app window closes"],
      ["power_api_enabled", "Enable local power API (/api/power)"],
    ] : [
      ["battery_below", "Battery at or below (%)"],
      ["runtime_below_seconds", "Runtime at or below (s)"],
      ["on_battery_seconds", "Time on battery (s)"],
      ["delay_seconds", "Shutdown delay (s)"],
      ["contact_loss_seconds", "Lost contact on battery (s)"],
      ["force", "Force apps to close (unsaved work may be lost)"],
      ["dry_run", "Dry run"],
    ];
    for (const [key, label] of options) {
      if (key === "keep_running_on_close" && !edit.desktop) continue;
      const field = document.createElement("label"),
        input = document.createElement("input");
      input.name = key;
      field.textContent = label;
      if (preferences || key === "dry_run" || key === "force") {
        input.type = "checkbox";
        input.checked = values[key];
        field.className = "check wide pointer";
        field.prepend(input);
      } else {
        input.type = "number";
        input.min = key === "contact_loss_seconds" ? 2 * edit.config.poll_seconds : 0;
        input.max = key === "battery_below" ? 100 : 604800;
        input.required = key === "delay_seconds";
        input.placeholder = "Disabled";
        input.value = values[key] ?? "";
        field.append(input);
      }
      fields.append(field);
    }
  }
  $("editor").showModal();
}
$("edit").onsubmit = async (event) => {
  event.preventDefault();
  if ($("save").disabled) return;
  const body = { revision: edit.revision };
  const preferencesOnly = editorMode === "preferences";
  if (editorMode !== "yaml") {
    body.config = edit.config;
    const values = editorMode === "rules" ? body.config.shutdown : body.config;
    for (const input of $("fields").querySelectorAll("input")) {
      values[input.name] =
        input.type === "checkbox"
          ? input.checked
          : input.value === ""
            ? null
            : input.valueAsNumber;
    }
  } else body.yaml = $("fields").firstChild.value;
  const controls = [
    $("save"), $("cancel"), $("close"),
    ...$("fields").querySelectorAll("input, textarea"),
  ];
  for (const control of controls) control.disabled = true;
  const request = ++editorRequest;
  $("problem").textContent = "";
  try {
    const saved = await api("config", body);
    statusRequest++;
    // A status request can disconnect while this save is committing.
    // Retire only the draft that was actually saved, even across sign-in.
    if (request === editorRequest) {
      resumeEditor = false;
      $("editor").close();
    }
    // Sign-in still in progress will fetch fresh status. An already visible
    // dashboard must reflect the saved mode before the next network request.
    if (!lastStatus) return;
    if (!preferencesOnly) {
      const { nut, shutdown } = saved.config;
      show({ ...nut, ...shutdown, state: { power: "unknown" }, action: "idle" }, performance.now());
    }
  } catch (error) {
    if (request === editorRequest) $("problem").textContent = error.message;
    return;
  } finally {
    for (const control of controls) control.disabled = false;
  }
  await refresh();
};
