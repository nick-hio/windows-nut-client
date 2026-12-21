const $ = (id) => document.getElementById(id);
let token, timer, edit, editingRules, lastStatus;
let resumeEditor = false;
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
  show(lastStatus);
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
function show(data) {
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
  $("action").textContent =
    labels[data.action] +
    (data.action === "pending" ? " · " + Math.ceil(data.remaining_seconds) + "s" : "");
  $("failure").textContent = data.shutdown_error
    ? "Last shutdown failed · " + data.shutdown_error
    : "";
  $("warning").hidden = data.dry_run || data.force;
}
async function refresh() {
  const session = timer;
  try {
    const data = await api("status");
    if (session !== timer) return;
    show(data);
    $("notice").textContent = "";
  } catch {
    if (session !== timer) return;
    clearInterval(timer);
    timer = undefined;
    token = undefined;
    lastStatus = undefined;
    resumeEditor = $("editor").open;
    $("editor").close();
    $("overview").hidden = $("logout").hidden = true;
    $("login").hidden = false;
    $("error").textContent = "Disconnected. Check the monitor and sign in again.";
  }
}
$("login").onsubmit = async (event) => {
  event.preventDefault();
  token = $("token").value;
  try {
    show(await api("status"));
    $("error").textContent = "";
    $("login").hidden = true;
    $("token").value = "";
    $("overview").hidden = $("logout").hidden = false;
    clearInterval(timer);
    timer = setInterval(refresh, 3000);
    if (resumeEditor) {
      resumeEditor = false;
      $("editor").showModal();
    }
  } catch (error) {
    $("error").textContent = error.message;
  }
};
$("logout").onclick = () => location.reload();
$("settings").onclick = () => openEditor(false);
$("rules").onclick = () => openEditor(true);
$("cancel").onclick = $("close").onclick = () => $("editor").close();
async function openEditor(rulesOnly) {
  try {
    edit = await api("config");
  } catch (error) {
    $("notice").textContent = error.message;
    return;
  }
  editingRules = rulesOnly;
  $("problem").textContent = "";
  $("title").textContent = rulesOnly ? "Shutdown rules" : "Configuration";
  const fields = $("fields");
  fields.replaceChildren();
  if (!rulesOnly) {
    const area = document.createElement("textarea");
    area.setAttribute("aria-label", "Configuration YAML");
    area.spellcheck = false;
    area.value = edit.yaml;
    fields.append(area);
  } else {
    const rules = edit.config.shutdown;
    for (const [key, label] of [
      ["battery_below", "Battery at or below (%)"],
      ["runtime_below_seconds", "Runtime at or below (s)"],
      ["on_battery_seconds", "Time on battery (s)"],
      ["delay_seconds", "Shutdown delay (s)"],
      ["contact_loss_seconds", "Lost contact on battery (s)"],
      ["force", "Force apps to close (unsaved work may be lost)"],
      ["dry_run", "Dry run"],
    ]) {
      const field = document.createElement("label"),
        input = document.createElement("input");
      input.name = key;
      field.textContent = label;
      if (key === "dry_run" || key === "force") {
        input.type = "checkbox";
        input.checked = rules[key];
        field.className = "check wide";
        field.prepend(input);
      } else {
        input.type = "number";
        input.min = key === "contact_loss_seconds" ? 2 * edit.config.poll_seconds : 0;
        input.max = key === "battery_below" ? 100 : 604800;
        input.required = key === "delay_seconds";
        input.placeholder = "Disabled";
        input.value = rules[key] ?? "";
        field.append(input);
      }
      fields.append(field);
    }
  }
  $("editor").showModal();
}
$("edit").onsubmit = async (event) => {
  event.preventDefault();
  const body = { revision: edit.revision };
  if (editingRules) {
    body.config = edit.config;
    for (const input of $("fields").querySelectorAll("input")) {
      body.config.shutdown[input.name] =
        input.type === "checkbox"
          ? input.checked
          : input.value === ""
            ? null
            : input.valueAsNumber;
    }
  } else body.yaml = $("fields").firstChild.value;
  $("save").disabled = true;
  try {
    await api("config", body);
    resumeEditor = false;
    $("editor").close();
    if (token) await refresh();
  } catch (error) {
    $("problem").textContent = error.message;
  } finally {
    $("save").disabled = false;
  }
};
