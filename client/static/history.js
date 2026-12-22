// A gap ends the observed interval. Only a confirmed return to mains
// counts as restoration, never loss of contact or an ambiguous status.
function historyWindow(history, start, end, currentPower) {
  const points = [],
    events = [],
    intervals = [];
  let previous, outage;
  for (const point of history) {
    if (point.at > end) break;
    if (point.at >= start) points.push(point);
    if (point.gap) {
      previous = undefined;
      outage = undefined;
    }
    const onBattery = ["on_battery", "low_battery"].includes(point.power);
    const restored = point.power === "online" && !!outage;
    if (point.at >= start && point.power !== previous?.power && (previous || point.power !== "online")) {
      events.push({ ...point, restored });
    }
    if (onBattery && !outage) {
      outage = { start: point.at };
      intervals.push(outage);
    }
    if (outage) {
      if (onBattery || restored) outage.end = point.at;
      if (!onBattery) outage = undefined;
    }
    previous = point;
  }
  if (outage && ["on_battery", "low_battery"].includes(currentPower)) {
    outage.end = end;
    outage.active = true;
  }
  return { points, events: events.reverse(), intervals: intervals.filter((i) => i.end >= start) };
}

function chart(points, intervals, start, end, width, time) {
  const w = Math.max(250, width),
    h = 230,
    left = 50,
    right = w - 54,
    bottom = h - 28;
  const max = Math.max(100, ...points.map((p) => Math.ceil(p.load / 100) * 100));
  const x = (at) => left + ((right - left) * (at - start)) / (end - start);
  const y = (value) => bottom - ((bottom - 20) * value) / max;
  let svg = `<svg class="chart" viewBox="0 0 ${w} ${h}" role="img" aria-label="Battery charge and UPS load from ${time(start)} to ${time(end)}">
    <defs><linearGradient id="fill" x2="0" y2="1"><stop stop-color="var(--line)" stop-opacity=".15"/><stop offset="1" stop-color="var(--line)" stop-opacity="0"/></linearGradient></defs>`;
  for (let i = 0; i <= 4; i++) {
    const value = (max * i) / 4;
    svg += `<path d="M${left} ${y(value)}H${right}" stroke="var(--border)" stroke-dasharray="4 4"/>
      <text text-anchor="end" x="42" y="${y(value) + 4}">${value}%</text>`;
  }
  const ticks = w < 450 ? 2 : 6;
  for (let i = 0; i <= ticks; i++) {
    const at = start + ((end - start) * i) / ticks;
    svg += `<text text-anchor="middle" x="${x(at)}" y="${h - 4}">${time(at)}</text>`;
  }
  for (const interval of intervals) {
    const from = x(Math.max(start, interval.start));
    svg += `<rect x="${from}" y="14" width="${Math.max(1, x(interval.end) - from)}" height="${bottom - 14}" fill="#ffb53b" fill-opacity=".19" stroke="#e6a137" stroke-dasharray="4 3"/>`;
  }
  for (const key of ["battery", "load"]) {
    const color = key === "battery" ? "var(--line)" : "var(--load)";
    let path = "",
      first,
      last;
    function finish() {
      if (!path) return;
      if (!path.includes("L")) path += "l0.01,0";
      if (key === "battery") svg += `<path d="${path}V${bottom}H${first}Z" fill="url(#fill)"/>`;
      svg += `<path d="${path}" stroke="${color}" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round" ${key === "load" ? 'stroke-dasharray="6 4"' : ""}/>`;
      path = "";
    }
    for (const p of points) {
      if (p.gap || p[key] == null) finish();
      if (p[key] == null) continue;
      if (!path) first = x(p.at);
      path += (path ? "L" : "M") + x(p.at).toFixed(2) + "," + y(p[key]).toFixed(2);
      last = p;
    }
    finish();
    if (last && last === points.at(-1)) {
      const overlap = Math.abs(y(last.battery) - y(last.load)) < 16;
      const offset = overlap && key === "load" ? (last.load > last.battery ? -15 : 15) : 0;
      svg += `<circle cx="${x(last.at)}" cy="${y(last[key])}" r="5" fill="${color}" stroke="white" stroke-width="2"/>
        <text x="${right + 7}" y="${y(last[key]) + 4 + offset}" class="${key}">${Math.round(last[key])}%</text>`;
    }
  }
  return svg + "</svg>";
}

let minutes = 60;
function renderHistory(data) {
  const end = data.generated_at_ms,
    start = end - minutes * 60000;
  const { points, events, intervals } = historyWindow(data.history, start, end, data.state.power);
  for (const m of [15, 60, 360, 1440]) $("range" + m).setAttribute("aria-pressed", m === minutes);
  const time = formatter({ hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format;
  const day = formatter({ dateStyle: "medium" }).format;
  const clock = formatter(clockOptions).format;
  const multipleDays = events.length && day(events[0].at) !== day(events.at(-1).at);
  $("plot").innerHTML = points.some((p) => p.battery != null || p.load != null)
    ? chart(points, intervals, start, end, $("plot").clientWidth, time)
    : '<p class="empty">No readings in this range</p>';
  const icon = (name) => `<svg aria-hidden="true"><use href="/icons.svg#${name}"/></svg>`;
  $("intervals").innerHTML = intervals
    .slice(-3)
    .map((i) => {
      const seconds = Math.round((i.end - i.start) / 1000);
      const duration = seconds >= 60 ? Math.floor(seconds / 60) + " min" : seconds + " sec";
      return `<span class="event">${icon("battery-medium")} On battery ${time(i.start)}${i.active ? " – now" : seconds ? " – " + time(i.end) : ""}${seconds ? " · " + duration : ""}</span>`;
    })
    .join("");
  $("dates").textContent = events.length && !multipleDays ? day(events[0].at) : "";
  $("events").innerHTML =
    events
      .slice(0, 100)
      .map((e) => {
        const name = e.restored ? "Power restored" : labels[e.power];
        return `<div class="entry"><span class="square ${e.power === "online" ? "" : "alert"}">${icon(e.power === "online" ? "plug-zap" : "battery-medium")}</span>
      <div><b>${name}</b><time>${multipleDays ? day(e.at) + " · " : ""}${clock(e.at)}</time></div>
      <span class="change">${icon("battery-full")}${e.battery == null ? "—" : e.battery + "%"}</span></div>`;
      })
      .join("") || '<p class="empty">No power events in this range</p>';
}
