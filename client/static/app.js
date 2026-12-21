const $ = (id) => document.getElementById(id);
let token, timer, edit, machine, lastRows, lastStatus;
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
  lastRows = undefined;
  show(lastStatus);
  try {
    localStorage.setItem("wnc.timeZone", zone.value);
  } catch {
    // Keep the selection for this page only.
  }
};
function formatDate(timestamp, timeStyle = "medium") {
  return new Date(timestamp).toLocaleString(undefined, {
    timeZone: zone.value || undefined,
    dateStyle: "short",
    timeStyle,
  });
}
const labels = {
  online: "Online",
  on_battery: "On battery",
  low_battery: "Low battery",
  forced_shutdown: "Forced shutdown",
  unknown: "Unknown",
  idle: "Idle",
  pending: "Pending",
  waiting: "Waiting for remote machines",
  shutdown: "Shutdown requested",
  dry_run: "Would shut down",
  sent: "Sent",
  ssh_error: "SSH failed",
  local_error: "Shutdown failed",
};
async function api(path, body) {
  const response = await fetch("/api/" + path, {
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
  const rows = JSON.stringify(data.machines);
  if (rows === lastRows) return;
  lastRows = rows;
  $("count").textContent = Object.keys(data.machines).length;
  $("machines").replaceChildren();
  for (const [name, m] of Object.entries(data.machines)) {
    const row = $("row").content.cloneNode(true);
    row.querySelector("b").textContent = name;
    row.querySelector("small").title = m.last_seen
      ? formatDate(m.last_seen, "long")
      : "";
    row.querySelector("small").textContent =
      m.method === "ssh"
        ? "SSH"
        : m.method === "local"
          ? "This PC"
          : "PowerShell · " +
            (m.last_seen
              ? "Last seen " + formatDate(m.last_seen)
              : "Awaiting agent");
    row.querySelector(".mode").textContent = m.dry_run ? "Dry run" : "Live";
    row.querySelector(".mode").classList.toggle("live", !m.dry_run);
    row.querySelector(".action").textContent =
      labels[m.action] +
      (m.action === "pending"
        ? " · " + Math.ceil(m.remaining_seconds) + "s"
        : "");
    row.querySelector("button").onclick = () => openEditor(name);
    $("machines").append(row);
  }
}
async function refresh() {
  try {
    show(await api("status"));
    $("notice").textContent = "";
  } catch {
    $("notice").textContent = "Disconnected · data may be stale";
  }
}
$("login").onsubmit = async (event) => {
  event.preventDefault();
  token = $("token").value;
  try {
    show(await api("status"));
    $("login").hidden = true;
    $("token").value = "";
    $("overview").hidden = $("logout").hidden = false;
    clearInterval(timer);
    timer = setInterval(refresh, 3000);
  } catch (error) {
    $("error").textContent = error.message;
  }
};
$("logout").onclick = () => location.reload();
$("settings").onclick = () => openEditor(null);
$("cancel").onclick = $("close").onclick = () => $("editor").close();
async function openEditor(name) {
  try {
    edit = await api("config");
  } catch (error) {
    $("notice").textContent = error.message;
    return;
  }
  machine = name;
  $("problem").textContent = "";
  $("title").textContent = name ? "Shutdown rules · " + name : "Configuration";
  const fields = $("fields");
  fields.replaceChildren();
  if (!name) {
    const area = document.createElement("textarea");
    area.setAttribute("aria-label", "Configuration YAML");
    area.spellcheck = false;
    area.value = edit.yaml;
    fields.append(area);
  } else {
    const rules = edit.config.machines[name];
    if (!rules) return refresh();
    for (const [key, label] of [
      ["battery_below", "Battery at or below (%)"],
      ["runtime_below_seconds", "Runtime at or below (s)"],
      ["on_battery_seconds", "Time on battery (s)"],
      ["delay_seconds", "Shutdown delay (s)"],
      ["dry_run", "Dry run"],
    ]) {
      const field = document.createElement("label"),
        input = document.createElement("input");
      input.name = key;
      field.textContent = label;
      if (key === "dry_run") {
        input.type = "checkbox";
        input.checked = rules[key];
        field.className = "check wide";
        field.prepend(input);
      } else {
        input.type = "number";
        input.min = 0;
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
  if (machine) {
    body.config = edit.config;
    for (const input of $("fields").querySelectorAll("input")) {
      body.config.machines[machine][input.name] =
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
    $("editor").close();
    await refresh();
  } catch (error) {
    $("problem").textContent = error.message;
  } finally {
    $("save").disabled = false;
  }
};
