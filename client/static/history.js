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
      // Keep the last state to label a transition across downtime, but
      // never infer how long an outage continued during the gap.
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

function chart(points, intervals, start, end, width, time, fill = "fill") {
  const w = Math.max(250, width),
    h = 230,
    left = 50,
    right = w - 54,
    bottom = h - 28;
  const max = points.reduce((max, p) => Math.max(max, Math.ceil(p.load / 100) * 100), 100);
  const x = (at) => left + ((right - left) * (at - start)) / (end - start);
  const y = (value) => bottom - ((bottom - 20) * value) / max;
  let svg = `<svg class="chart" viewBox="0 0 ${w} ${h}" role="img" aria-label="Battery charge and UPS load from ${time(start)} to ${time(end)}">
    <defs><linearGradient id="${fill}" x2="0" y2="1"><stop stop-color="var(--line)" stop-opacity=".15"/><stop offset="1" stop-color="var(--line)" stop-opacity="0"/></linearGradient></defs>`;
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
  for (const p of points) {
    if (p.update == null) continue;
    const from = x(Math.max(start, p.update));
    svg += `<rect x="${from}" y="14" width="${Math.max(4,x(p.at)-from)}" height="${bottom-14}" fill="#7164cf" fill-opacity=".35"><title>Update · ${time(p.update)} – ${time(p.at)}</title></rect>`;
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
      if (key === "battery") svg += `<path d="${path}V${bottom}H${first}Z" fill="url(#${fill})"/>`;
      svg += `<path d="${path}" stroke="${color}" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round" ${key === "load" ? 'stroke-dasharray="6 4"' : ""}/>`;
      path = "";
    }
    for (const [i, p] of points.entries()) {
      if (p.gap || p[key] == null) finish();
      if (p[key] == null) continue;
      // A reading between two equal ones does not shape the line.
      const next = points[i + 1];
      if (path && last[key] === p[key] && next?.[key] === p[key] && !next.gap) continue;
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

// Replacing equal markup repeats layout, paint and icon requests.
const drawn = {};
function draw(id, html) {
  if (drawn[id] !== html) $(id).innerHTML = drawn[id] = html;
}

let minutes = 60,
  plotted = [],
  plottedEnd = 0;
function renderHistory(data) {
  if (document.hidden) return; // Drawn when the page is visible again.
  const end = data.generated_at_ms,
    start = end - minutes * 60000;
  const daily = historyWindow(data.history, end - 86400000, end, data.state.power);
  const points = daily.points.filter((p) => p.at >= start);
  const events = daily.events.filter((e) => e.at >= start);
  const intervals = daily.intervals.filter((i) => i.end >= start);
  for (const m of [15, 60, 360, 720, 1440]) $("range" + m).setAttribute("aria-pressed", m === minutes);
  const time = formatter({ hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format;
  const day = formatter({ dateStyle: "medium" }).format;
  const multipleDays = events.length && day(events[0].at) !== day(events.at(-1).at);
  // Without a new reading the chart only slides. Let it wait for up to two pixels.
  const width = $("plot").clientWidth;
  const view = [minutes, width, time, points.length, points.at(-1)?.at, data.state.power];
  if (Math.abs(end - plottedEnd) * width > 2 * (end - start) || view.some((value, i) => value !== plotted[i])) {
    plotted = view;
    plottedEnd = end;
    draw("plot", points.some((p) => p.battery != null || p.load != null || p.update != null)
      ? chart(points, intervals, start, end, width, time)
      : '<p class="empty">No readings in this range</p>');
  }
  const icon = (name) => `<svg aria-hidden="true"><use href="/icons.svg#${name}"/></svg>`;
  draw("intervals", intervals
    .slice(-3)
    .map((i) => {
      const seconds = Math.round((i.end - i.start) / 1000);
      const duration = seconds >= 60 ? Math.floor(seconds / 60) + " min" : seconds + " sec";
      return `<span class="event">${icon("battery-medium")} On battery ${time(i.start)}${i.active ? " – now" : seconds ? " – " + time(i.end) : ""}${seconds ? " · " + duration : ""}</span>`;
    })
    .join(""));
  setText("dates", events.length && !multipleDays ? day(events[0].at) : "");
  $("allEvents").archiveEnd = events[0] && end - events[0].at > 21600000 ? events[0].at : undefined;
  draw("events", eventRows(events.slice(0, 100), daily.events.length, multipleDays));
}

function eventRows(events, count, multipleDays) {
  const day = formatter({ dateStyle: "medium" }).format;
  const clock = formatter(clockOptions).format;
  const icon = (name) => `<svg aria-hidden="true"><use href="/icons.svg#${name}"/></svg>`;
  return events.map((e, index) => {
        const name = e.restored ? "Power restored" : labels[e.power];
        return `<div class="entry"><span class="square ${e.power === "online" ? "" : "alert"}">${icon(e.power === "online" ? "plug-zap" : "battery-medium")}</span>
      <div><span class="ordinal">#${count-index}</span><b>${name}</b><time>${multipleDays ? day(e.at) + " · " : ""}${clock(e.at)}</time></div>
      <span class="change">${icon("battery-full")}${e.battery == null ? "—" : e.battery + "%"}</span></div>`;
      })
      .join("") || '<p class="empty">No power events in this range</p>';
}

function calendarDate(format, timestamp) {
  const parts = Object.fromEntries(format.formatToParts(timestamp).map(p => [p.type, p.value]));
  return [parts.year.padStart(4, "0"), parts.month, parts.day].join("-");
}

// Find the last millisecond in the selected calendar day. Its UTC offset
// may change during the day, including at midnight.
function endOfDay(date, format) {
  const utc = Date.parse(date);
  let low = utc, high = utc + 2 * 86400000;
  while (high - low > 1) {
    const mid = Math.floor((low + high) / 2);
    if (calendarDate(format, mid) <= date) low = mid;
    else high = mid;
  }
  return low;
}

let archiveRequest = 0;
async function loadArchive(end, source) {
  const current = session, request = ++archiveRequest;
  let query = end == null ? "" : "end=" + end;
  if (source) query += (query ? "&" : "") + "source=" + encodeURIComponent(source);
  const active = () => current === session && request === archiveRequest && page === "archive";
  try {
    const data = await api("history" + (query ? "?" + query : ""));
    if (!active()) return;
    $("notice").textContent = "";
    const filter = $("sourceFilter");
    filter.replaceChildren();
    for (const name of new Set([data.source, ...data.sources])) filter.add(new Option(name, name));
    filter.value = data.source;
    filter.onchange = () => {
      // Keep the label paired with the displayed readings until the
      // replacement data arrives, including during failed requests.
      const selected = filter.value;
      filter.value = data.source;
      return loadArchive(null, selected);
    };
    for (const key of ["older", "newer", "latest"]) {
      $(key).disabled = key !== "latest" && data[key] == null;
      $(key).onclick = () => loadArchive(data[key], data.source);
    }
    const dateFormat = formatter({ year: "numeric", month: "2-digit", day: "2-digit" });
    const jump = $("jump");
    jump.value = calendarDate(dateFormat, data.end);
    jump.onchange = () => {
      const date = jump.value;
      jump.value = calendarDate(dateFormat, data.end);
      if (date) return loadArchive(endOfDay(date, dateFormat), data.source);
    };
    const { points, events, intervals } = historyWindow(data.history, data.start, data.end);
    const time = formatter({ hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format;
    $("period").textContent = formatDate(data.start) + " – " + formatDate(data.end);
    $("archivePlot").innerHTML = points.length
      ? chart(points, intervals, data.start, data.end, $("archivePlot").clientWidth, time, "archiveFill")
      : '<p class="empty">No readings in this range</p>';
    $("eventCount").textContent = events.length + " in this range";
    $("archiveEvents").innerHTML = eventRows(events, events.length, true);
    points.reverse();
    const date = formatter({dateStyle:"medium",timeStyle:"medium"}).format;
    const percent = (value) => value == null ? "—" : value + "%";
    function rows(offset) {
      $("readings").innerHTML = points.slice(offset, offset+100).map((p) =>
        `<tr><td>${date(p.at)}</td><td>${labels[p.power]}</td><td>${percent(p.battery)}</td><td>${percent(p.load)}</td></tr>`
      ).join("");
      $("rowCount").textContent = (points.length ? offset + 1 : 0) + "–" + Math.min(offset+100,points.length) + " of " + points.length;
      $("previousRows").disabled = offset === 0;
      $("nextRows").disabled = offset + 100 >= points.length;
      $("previousRows").onclick = () => rows(offset - 100);
      $("nextRows").onclick = () => rows(offset + 100);
    }
    rows(0);
  } catch (error) {
    if (active()) $("notice").textContent = error.message;
  }
}
