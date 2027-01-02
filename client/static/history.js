// A gap ends the observed interval. Only a confirmed return to mains
// counts as restoration, never loss of contact or an ambiguous status.
function historyWindow(history, start, end, currentPower, sampledAt) {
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
      // A gap, lost contact or the first available sample can hide the start.
      outage = { start: point.at, partial: !previous || previous.power === "unknown" || !!point.gap };
      intervals.push(outage);
    }
    if (outage) {
      if (restored) outage.restored = true;
      if (onBattery || restored) outage.end = point.at;
      if (!onBattery) outage = undefined;
    }
    previous = point;
  }
  // A pre-window sample or a lagging archive cannot establish continuity
  // with the live reading. WNC reports its sample timestamp to the second.
  if (outage && outage.end >= start && (!sampledAt || outage.end >= Date.parse(sampledAt)) &&
      ["on_battery", "low_battery"].includes(currentPower)) {
    outage.end = end;
    outage.active = true;
  }
  return { points, events: events.reverse(), intervals: intervals.filter((i) => i.end >= start) };
}

// Keep each pixel column's entry, extremes and exit in sample order.
// Only thin the lines. Events, outage shading and tables use every reading.
function chartPoints(points, key, x, width) {
  if (points.length <= width * 4) return points;
  const result = [];
  for (let i = 0; i < points.length;) {
    const first = points[i++];
    result.push(first);
    if (first[key] == null) continue;
    const column = Math.floor(x(first.at));
    let low = first, high = first;
    while (i < points.length) {
      const point = points[i];
      if (point.gap || point[key] == null || Math.floor(x(point.at)) !== column) break;
      if (point[key] < low[key]) low = point;
      if (point[key] > high[key]) high = point;
      i++;
    }
    if (low.at > high.at) [low, high] = [high, low];
    if (low !== first) result.push(low);
    if (high !== first) result.push(high);
    if (points[i - 1] !== result.at(-1)) result.push(points[i - 1]);
  }
  return result;
}

const trendMinutes = 30;
// The longest poll interval plus the same allowance as the history writer.
const trendGap = 68000;

// Fetch the archive on first display and after a long polling gap. Live
// readings continue while the request is pending or storage is unavailable.
async function updateTrends(row, nut, data) {
  const at = Date.parse(nut.state.sampled_at);
  if (!Number.isFinite(at)) return;
  const last = row.points.at(-1);
  if (last && at < last.at) row.points = [];
  const paused = at - last?.at > trendGap;
  if (!last || paused || at < last.at) row.trend = {at};
  if (last?.at !== at) {
    row.points.push({at, battery:nut.state.battery_percent, load:nut.state.load_percent, gap:row.gap || paused});
    row.gap = false;
    drawTrends(row);
  }

  const trend = row.trend;
  if (!data.archive_available || trend.loading || trend.loaded || performance.now() < trend.retryAt) return;
  trend.loading = true;
  let response;
  try {
    response = await api("history?source=" + encodeURIComponent(sourceName(nut)) + "&minutes=" + trendMinutes);
  } catch {
    trend.retryAt = performance.now() + 30000;
    return;
  } finally {
    trend.loading = false;
  }
  if (row.trend !== trend) return;
  trend.loaded = true;
  // Replace only the part before this run of live polls. Live timestamps
  // have second precision, so an archive point in the same second overlaps.
  const prior = response.history.filter(p => p.at < trend.at);
  if (!prior.length) return;
  const live = row.points.filter(p => p.at >= trend.at);
  const match = response.history[prior.length];
  live[0].gap = live[0].at - prior.at(-1).at > trendGap || (match?.at < live[0].at + 1000 && match.gap);
  row.points = prior.concat(live);
  drawTrends(row);
}

function drawTrends(row) {
  const end = row.points.at(-1).at;
  const span = trendMinutes * 60000;
  const points = row.points = row.points.filter(p => p.at >= end - span);
  const x = at => 97 - 94 * (end - at) / span;
  for (const [i, key] of ["battery", "load"].entries()) {
    const series = chartPoints(points, key, x, 100);
    const values = series.map(p => p[key]).filter(v => v != null);
    const graph = row.children[3 + i];
    if (!values.length) {
      graph.title = graph.innerHTML = "";
      continue;
    }
    // Keep small fluctuations visible without magnifying rounding noise.
    const low = Math.min(...values), high = Math.max(...values);
    graph.title = `Last ${trendMinutes} min · ${low}% – ${high}%`;
    const y = value => (12 - 18 * (value - (high + low) / 2) / Math.max(25, high - low)).toFixed(2);
    let path = "", move = true;
    for (const point of series) {
      if (point.gap || point[key] == null) move = true;
      if (point[key] == null) continue;
      path += (move ? "M" : "L") + x(point.at).toFixed(2) + "," + y(point[key]);
      move = false;
    }
    const current = points.at(-1)[key];
    const dot = current == null ? "" : `<circle cx="97" cy="${y(current)}" r="2.5" fill="currentColor" stroke="none"/>`;
    graph.innerHTML = `<svg aria-hidden="true" viewBox="0 0 100 24" preserveAspectRatio="none"><path d="${path}" vector-effect="non-scaling-stroke"/>${dot}</svg>`;
  }
}

// Keep the position on the container so a live SVG redraw preserves the guide.
function chartHover(plot) {
  const hide = () => plot.style.removeProperty("--guide-x");
  plot.onpointerleave = plot.onpointercancel = hide;
  plot.onpointermove = event => {
    const svg = plot.firstElementChild;
    if (!svg?.viewBox) return hide();
    const rect = svg.getBoundingClientRect();
    const {width, height} = svg.viewBox.baseVal;
    const x = (event.clientX - rect.left) * width / rect.width;
    const y = (event.clientY - rect.top) * height / rect.height;
    if (x < chartLeft || x > width - chartRight || y < chartTop || y > height - chartBottom) return hide();
    plot.style.setProperty("--guide-x", x + "px");
  };
}

const chartLeft = 50, chartRight = 54, chartTop = 14, chartBottom = 28;
function chart(points, intervals, start, end, width, time, fill = "fill") {
  const w = Math.max(250, width),
    h = 230,
    left = chartLeft,
    right = w - chartRight,
    bottom = h - chartBottom;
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
      // Keep each trace against the card color even over shaded outages and battery fill.
      const dash = key === "load" ? 'stroke-dasharray="6 4"' : "";
      svg += `<path d="${path}" stroke="var(--card)" stroke-width="5" stroke-linecap="butt" stroke-linejoin="round" ${dash}/>
        <path d="${path}" stroke="${color}" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round" ${dash}/>`;
      path = "";
    }
    const series = chartPoints(points, key, x, right - left);
    for (const [i, p] of series.entries()) {
      if (p.gap || p[key] == null) finish();
      if (p[key] == null) continue;
      // A reading between two equal ones does not shape the line.
      const next = series[i + 1];
      if (path && last[key] === p[key] && next?.[key] === p[key] && !next.gap) continue;
      if (!path) first = x(p.at);
      path += (path ? "L" : "M") + x(p.at).toFixed(2) + "," + y(p[key]).toFixed(2);
      last = p;
    }
    finish();
    if (last && last === points.at(-1)) {
      const overlap = Math.abs(y(last.battery) - y(last.load)) < 16;
      const offset = overlap && key === "load" ? (last.load > last.battery ? -15 : 15) : 0;
      svg += `<circle cx="${x(last.at)}" cy="${y(last[key])}" r="5" fill="${color}" stroke="var(--card)" stroke-width="2"/>
        <text x="${right + 7}" y="${y(last[key]) + 4 + offset}" class="${key}">${Math.round(last[key])}%</text>`;
    }
  }
  return svg + `<path class="chartGuide" d="M0 ${chartTop}V${bottom}"/></svg>`;
}

// Replacing equal markup repeats layout, paint and icon requests.
const drawn = {};
function draw(id, html) {
  if (drawn[id] !== html) $(id).innerHTML = drawn[id] = html;
}

let minutes = 60, plotDevices, plotMain, plotPage, plotRequest;
async function renderHistory(data) {
  if (document.hidden) return;
  const devices = [data, ...(data.additional ?? [])];
  const select = $("plotSource");
  const key = deviceRoles(devices);
  if (key !== plotDevices) {
    plotDevices = key;
    const selected = select.value === plotMain ? "" : select.value;
    plotMain = sourceName(data);
    select.replaceChildren();
    for (const device of devices) {
      const duplicate = devices.some(d => d !== device && d.ups === device.ups);
      select.add(new Option(duplicate ? sourceName(device) : device.ups, sourceName(device)));
    }
    select.value = devices.some(d => sourceName(d) === selected) ? selected : plotMain;
    $("plotPicker").hidden = devices.length < 2;
  }
  for (const m of [15, 60, 360, 720, 1440]) $("range" + m).setAttribute("aria-pressed", m === minutes);
  const source = select.value;
  if (source === plotMain) {
    plotRequest = plotPage = undefined;
    $("plotStale").hidden = true;
    $("allEvents").disabled = false;
    drawHistory(data);
    return;
  }

  // Keep just the selected archive window. It can contain a full day of
  // one-second samples, so avoid fetching and drawing it on each status poll.
  const device = devices.find(d => sourceName(d) === source);
  const matches = item => item?.source === source && item.range === minutes && item.session === session;
  const layout = [$("plot").clientWidth, zone.value, localZone].join("|");
  const cached = matches(plotPage) ? plotPage : undefined;
  const powerChanged = cached?.data?.state.power && cached.data.state.power !== device.state.power;
  if (powerChanged) {
    // Stop claiming an outage is active as soon as the live state changes.
    cached.data = { ...cached.data, state:{} };
    setText("plotStale", "Updating history…");
    $("plotStale").hidden = false;
  }
  if (cached?.data && (powerChanged || cached.layout !== layout)) {
    drawHistory(cached.data);
    cached.layout = layout;
  }
  if (matches(plotRequest)) {
    // Track transitions while the query runs, without requiring the archive
    // to contain later samples of the same uninterrupted power state.
    if (plotRequest.state.power !== device.state.power) plotRequest.state = device.state;
    return;
  }
  if (cached && performance.now() < cached.refreshAt &&
      (cached.failed || cached.data.state.power === device.state.power)) return;
  if (!cached) {
    plotPage = undefined;
    $("plotStale").hidden = true;
    $("allEvents").disabled = true;
    draw("intervals", "");
    draw("events", "");
    setText("dates", "");
    draw("plot", '<p class="empty">Loading history…</p>');
  }
  const request = plotRequest = { source, range:minutes, session, state:device.state };
  const active = () => plotRequest === request && request.session === session && page === "overview";
  try {
    const response = await api("history?source=" + encodeURIComponent(source) + "&minutes=" + minutes);
    if (!active()) return;
    const { state } = request;
    const snapshot = { history:response.history, start:response.start, generated_at_ms:response.end, state };
    drawHistory(snapshot);
    // The archive writer can trail a power change. Retry on the next poll
    // once, then resume normal refreshes even if storage is still behind.
    const last = response.history.at(-1);
    const behind = state.sampled_at ? !last || last.at < Date.parse(state.sampled_at)
      : last?.power !== state.power; // Failed reads have no sample time.
    const retry = behind && cached?.data?.state.power !== state.power;
    plotPage = { ...request, data:snapshot, layout, refreshAt:retry ? 0 : performance.now() + 30000 };
    if (behind) setText("plotStale", state.sampled_at
      ? "History is behind the latest UPS reading." : "No current UPS reading.");
    $("plotStale").hidden = !behind;
    $("allEvents").disabled = false;
  } catch {
    if (!active()) return;
    plotPage = { ...request, ...cached, failed:true, refreshAt:performance.now() + 30000 };
    if (cached?.data) {
      setText("plotStale", "History refresh failed. Showing the last available readings.");
      $("plotStale").hidden = false;
      // A stale snapshot cannot confirm that an outage is still active.
      plotPage.data = { ...cached.data, state:{} };
      drawHistory(plotPage.data);
    } else draw("plot", '<p class="empty">History unavailable</p>');
  } finally {
    if (plotRequest === request) plotRequest = undefined;
  }
}

function drawHistory(data) {
  const end = data.generated_at_ms,
    start = end - minutes * 60000;
  // Only archived devices need a timestamp check. The main UPS can report
  // a live reading before its history is committed while backups reply.
  const sampledAt = data.start == null ? undefined : data.state.sampled_at;
  const daily = historyWindow(data.history, data.start ?? end - 86400000, end, data.state.power, sampledAt);
  const points = daily.points.filter((p) => p.at >= start);
  const events = daily.events.filter((e) => e.at >= start);
  const intervals = daily.intervals.filter((i) => i.end >= start);
  const time = formatter({ hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format;
  const day = formatter({ dateStyle: "medium" }).format;
  const multipleDays = events.length && day(events[0].at) !== day(events.at(-1).at);
  // A correction can change an earlier reading without moving the latest one.
  draw("plot", points.some((p) => p.battery != null || p.load != null || p.update != null)
    ? chart(points, intervals, start, end, $("plot").clientWidth, time)
    : '<p class="empty">No readings in this range</p>');
  const icon = (name) => `<svg aria-hidden="true"><use href="/icons.svg#${name}"/></svg>`;
  draw("intervals", intervals
    .slice(-3)
    .map((i) => {
      const seconds = Math.floor((i.end - i.start) / 1000);
      const duration = seconds >= 60 ? Math.floor(seconds / 60) + " min" : seconds + " sec";
      if (i.partial) {
        const when = i.active ? "now" : (i.restored ? "until " : "at ") + time(i.end);
        return `<span class="event">${icon("battery-medium")} On battery ${when}${seconds ? " · at least " + duration : ""}</span>`;
      }
      return `<span class="event">${icon("battery-medium")} On battery ${time(i.start)}${i.active ? " – now" : seconds ? " – " + time(i.end) : ""}${seconds ? " · " + duration : ""}</span>`;
    })
    .join(""));
  setText("dates", events.length && !multipleDays ? day(events[0].at) : "");
  draw("events", eventRows(events.slice(0, 100), daily.events.length, multipleDays));
}

function eventRows(events, count, multipleDays, names = []) {
  const escaped = names.map(name => name.replaceAll("&", "&amp;").replaceAll("<", "&lt;"));
  const day = formatter({ dateStyle: "medium" }).format;
  const clock = formatter(clockOptions).format;
  const icon = (name) => `<svg aria-hidden="true"><use href="/icons.svg#${name}"/></svg>`;
  return events.map((e, index) => {
        const battery = e.battery == null ? "" : icon(e.battery >= 75 ? "battery-full" :
          e.battery >= 35 ? "battery-medium" : e.battery > 0 ? "battery-low" : "battery-empty");
        const name = e.restored ? "Power restored" : labels[e.power];
        return `<div class="entry"><span class="square ${e.power === "online" ? "" : "alert"}">${icon(e.power === "online" ? "plug-zap" : "battery-medium")}</span>
      <div><span class="ordinal">${escaped[e.device] ?? "#" + (count-index)}</span><b>${name}</b><time>${multipleDays ? day(e.at) + " · " : ""}${clock(e.at)}</time></div>
      <span class="change">${battery}${e.battery == null ? "—" : e.battery + "%"}</span></div>`;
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

// Each segment needs two observed boundaries. Never colour downtime,
// the unobserved start of a window, or time after the last sample.
function powerSegments(history, start, preview = false, coveredUntil) {
  const segments = [];
  let previous;
  for (const point of history) {
    if (preview && point.gap) markOutage(previous);
    if (previous && !point.gap && point.at > start) {
      const last = segments.at(-1);
      if (last && last.end === previous.at && last.power === previous.power) {
        last.end = point.at;
      } else {
        // Daily previews share one preceding sample. Keep the observed
        // interval over midnight instead of cutting a gap between days.
        segments.push({ start: preview ? previous.at : Math.max(previous.at, start), end: point.at, power: previous.power });
      }
    }
    previous = point;
  }
  if (previous && previous.at < coveredUntil) {
    const last = segments.at(-1);
    if (last?.end === previous.at && last.power === previous.power) last.end = coveredUntil;
    else segments.push({start:Math.max(start, previous.at), end:coveredUntil, power:previous.power});
  } else if (preview) markOutage(previous);
  return segments;

  // A single outage reading before a gap has no observed duration.
  function markOutage(point) {
    if (!point || point.at < start || !["on_battery", "low_battery", "forced_shutdown"].includes(point.power)) return;
    if (segments.at(-1)?.power === point.power && segments.at(-1).end === point.at) return;
    segments.push({start:point.at, end:point.at + 1, power:point.power});
  }
}

function timelineBar(segments, start, end) {
  const scale = 100 / (end - start);
  // A flapping UPS can alternate at every poll. Bound the SVG node count
  // without filling gaps or hiding a brief change inside a longer state.
  if (segments.length > 1500) {
    const paths = new Map();
    for (const segment of segments) {
      const from = ((segment.start - start) * scale).toFixed(5);
      const to = ((segment.end - start) * scale).toFixed(5);
      const path = (paths.get(segment.power) ?? "") + `M${from} 0H${to}V1H${from}Z`;
      paths.set(segment.power, path);
    }
    return '<svg viewBox="0 0 100 1" preserveAspectRatio="none">' +
      Array.from(paths, ([power, path]) =>
        `<g class="band-${power}" role="img" aria-label="${labels[power]}"><path d="${path}"/></g>`).join("") + "</svg>";
  }
  const time = formatter(clockOptions).format;
  const bars = segments.map(segment => {
    const left = (segment.start - start) * scale;
    const width = (segment.end - segment.start) * scale;
    const seconds = Math.round((segment.end - segment.start) / 1000);
    const duration = seconds < 60 ? seconds + " sec" : Math.floor(seconds / 60) + " min";
    const text = segment.power === "online" || width < 12 ? "" :
      `<text x="${left + width / 2}%" y="21" text-anchor="middle">${duration}</text>`;
    return `<g class="band-${segment.power}" role="img" aria-label="${labels[segment.power]} · ${time(segment.start)} – ${time(segment.end)}">
      <rect x="${left}%" width="${width}%" height="34"/>
      <rect x="${left}%" width="${width}%" y="30" height="4"/>${text}</g>`;
  }).join("");
  return bars ? `<svg>${bars}</svg>` : "No interval recorded";
}

// Look up the actual interval, including when dense lanes share one SVG path.
function intervalAt(segments, at) {
  let low = 0, high = segments.length;
  while (low < high) {
    const mid = Math.floor((low + high) / 2);
    if (segments[mid].end <= at) low = mid + 1;
    else high = mid;
  }
  const hit = segments[low];
  return hit && hit.start <= at ? hit : undefined;
}

function timelineHover(bar, segments, start, end) {
  const tip = $("timelineTip");
  const time = formatter(clockOptions).format;
  // Touch sends pointerleave on release. Keep the interval visible until
  // the next tap, scroll or navigation.
  const hide = () => { tip.hidden = true; };
  bar.onpointercancel = hide;
  bar.onpointerleave = event => {
    if (event.pointerType !== "touch") tip.hidden = true;
  };
  bar.onpointermove = bar.onpointerdown = event => {
    const rect = bar.getBoundingClientRect();
    const at = start + (end - start) * (event.clientX - rect.left) / rect.width;
    const segment = intervalAt(segments, at);
    if (!segment) return hide();
    if (tip.segment !== segment) {
      tip.segment = segment;
      tip.textContent = labels[segment.power] + "\n" + time(segment.start) + " – " + time(segment.end);
    }
    tip.style.setProperty("--guide-x", event.clientX + "px");
    tip.style.setProperty("--bar-top", rect.top + "px");
    tip.style.setProperty("--bar-height", rect.height + "px");
    tip.hidden = false;
    const {offsetWidth: width, offsetHeight: height} = tip;
    tip.style.left = Math.max(8, Math.min(event.clientX - width / 2, innerWidth - width - 8)) + "px";
    tip.style.top = (rect.top > height + 16 ? rect.top - height - 8 : rect.bottom + 8) + "px";
  };
}

function refreshTimelineStatus(data) {
  if ($("timeline").hidden) return;
  $("traversal").updateBounds?.(data.generated_at_ms);
  const devices = [data, ...(data.additional ?? [])];
  for (const row of $("lanes").children) {
    const device = devices.find(nut => sourceName(nut) === row.source);
    if (device) showPower(row.status, device);
    else {
      row.status.textContent = "Not monitored";
      row.status.className = "";
    }
    row.badge.hidden = !device;
    if (device) roleBadge(row.badge, device, device !== data);
  }
}

function renderTimeline(pages, names, end, select, current) {
  const {start} = pages[0];
  const seconds = end - start < 360000;
  $("ticks").classList.toggle("seconds", seconds);
  const time = formatter({hour:"2-digit", minute:"2-digit", second:seconds ? "2-digit" : undefined, hourCycle:"h23"}).format;
  $("ticks").innerHTML = Array.from({length: 7}, (_, i) =>
    `<span>${time(start + (end - start) * i / 6)}</span>`).join("");
  const rows = pages.map((data, index) => {
    const row = document.createElement("div");
    row.className = "timelineRow";
    row.source = data.source;
    const button = document.createElement("button");
    button.className = "pointer";
    button.textContent = names[index];
    button.title = data.source;
    button.setAttribute("aria-pressed", data.source === current);
    button.onclick = () => select(data.source);
    row.badge = document.createElement("span");
    button.append(row.badge);
    const bar = document.createElement("div");
    bar.className = "timelineBar";
    const segments = powerSegments(data.history, start, false, data.continues ? end : undefined);
    bar.innerHTML = timelineBar(segments, start, end);
    timelineHover(bar, segments, start, end);
    row.status = document.createElement("span");
    row.append(button, bar, row.status);
    return row;
  });
  const focused = document.activeElement?.closest("#lanes button")?.title;
  $("timelineTip").hidden = true;
  $("lanes").replaceChildren();
  $("lanes").append(...rows);
  if (focused) rows.find(row => row.source === focused)?.firstElementChild.focus({preventScroll:true});
  refreshTimelineStatus(lastStatus);
}

function paginate(kind, count, drawPage) {
  const size = $(kind + "Size");
  const suffix = kind === "events" ? "Events" : "Rows";
  const previous = $("previous" + suffix), next = $("next" + suffix);
  function show(offset) {
    const limit = Number(size.value) || 100;
    const end = Math.min(offset + limit, count);
    drawPage(offset, end);
    $(kind + "Page").textContent = (count ? offset + 1 : 0) + "–" + end + " of " + count;
    previous.disabled = offset === 0;
    next.disabled = end === count;
    previous.onclick = () => show(offset - limit);
    next.onclick = () => show(end);
  }
  size.onchange = () => {
    show(0);
    try {
      localStorage.setItem("wnc." + size.id, size.value);
    } catch {
      // The selection still applies in this tab.
    }
  };
  show(0);
}

function archiveEvents(events, names, sources, initialSource) {
  const device = $("eventDevice"), type = $("eventType");
  const selected = initialSource ?? device.value, label = type.value;
  device.hidden = names.length < 2;
  device.replaceChildren();
  device.add(new Option("All devices", ""));
  names.forEach((name, index) => device.add(new Option(name, sources[index])));
  device.value = !device.hidden && sources.includes(selected) ? selected : "";
  type.replaceChildren();
  type.add(new Option("All events", ""));
  const eventName = e => e.restored ? "Power restored" : labels[e.power];
  const choices = new Set(events.map(eventName));
  if (label) choices.add(label);
  for (const choice of choices) type.add(new Option(choice, choice));
  type.value = label;
  function filter() {
    const matches = events.filter(e =>
      (!device.value || sources[e.device] === device.value) && (!type.value || eventName(e) === type.value));
    paginate("events", matches.length, (from, to) => {
      $("archiveEvents").innerHTML = eventRows(matches.slice(from, to), matches.length, true, names);
      $("archiveEvents").scrollTop = 0;
    });
  }
  device.onchange = type.onchange = filter;
  filter();
}

// A wall-clock time has no offset. Try both sides of a possible clock change
// and round-trip the input to reject a skipped time. Prefer the first match.
function zonedMinute(value, local, advanceGap = false) {
  const utc = Date.parse(value + "Z");
  if (!Number.isFinite(utc)) return;
  let afterGap;
  for (const probe of [utc - 86400000, utc + 86400000]) {
    const offset = Date.parse(local(probe) + "Z") - probe;
    const at = utc - offset;
    if (local(at) === value) return at;
    // Only advance a skipped time if neither offset matched the requested clock.
    if (advanceGap && local(at) > value) afterGap = at;
  }
  return afterGap;
}

// Calendar keys are UTC dates used only as day numbers. The actual bounds
// come from the display zone, where a day need not last 24 hours.
function historyClock() {
  const date = formatter({year:"numeric", month:"2-digit", day:"2-digit"});
  const clock = formatter({hour:"2-digit", minute:"2-digit", hourCycle:"h23"}).format;
  const zoneClock = formatter({hour:"2-digit", minute:"2-digit", hourCycle:"h23", timeZoneName:"short"});
  const zoned = zoneClock.format;
  const zoneName = at => zoneClock.formatToParts(at).find(part => part.type === "timeZoneName").value;
  const seconds = formatter({hour:"2-digit", minute:"2-digit", second:"2-digit", hourCycle:"h23"}).format;
  const zonedSeconds = formatter({hour:"2-digit", minute:"2-digit", second:"2-digit", hourCycle:"h23", timeZoneName:"short"}).format;
  const local = at => calendarDate(date, at) + "T" + clock(at);
  const day = at => Date.parse(calendarDate(date, at));
  const bounds = new Map();
  function midnight(key) {
    if (!bounds.has(key)) {
      if (bounds.size >= 96) bounds.clear();
      const previous = new Date(key - 86400000).toISOString().slice(0, 10);
      bounds.set(key, endOfDay(previous, date) + 1);
    }
    return bounds.get(key);
  }
  return {clock, zoned, zoneName, seconds, zonedSeconds, day, midnight, local, parse:(value, advanceGap) => zonedMinute(value, local, advanceGap)};
}

// Keep previews local. Only a completed gesture requests detailed readings.
// The last confirmed snapshot remains available to roll back a failed move.
function timeNavigator(data, range, navigate, sources, live, anchor) {
  const root = $("traversal"), time = historyClock();
  const state = {
    time, sources, source:data.source, range, start:data.start, end:data.end,
    now:Math.max(data.end, lastStatus.generated_at_ms),
    set(start, length = state.range) {
      length = Math.min(1440, Math.max(1, Math.round(length)));
      start = Math.max(0, Math.min(Math.round(start), state.now - length * 60000));
      if (state.start === start && state.range === length) return;
      // Ignore the old response but keep its requested UPS until commit or reset.
      if (pendingArchive) archiveRequest++;
      state.range = length;
      state.start = start;
      state.end = start + length * 60000;
      root.preview?.();
    },
    resize(edge, at, from = state.start, to = state.end) {
      // A live window can end between minutes. Snap relative to the fixed
      // edge so the archive always receives an integer number of minutes.
      const fixed = edge === "start" ? to : from;
      const limit = edge === "start" ? to : state.now - from;
      const length = Math.max(1, Math.min(1440, Math.floor(limit / 60000),
        Math.round((edge === "start" ? fixed - at : at - fixed) / 60000)));
      state.set(edge === "start" ? to - length * 60000 : from, length);
    },
    commit() {
      // Fetch the exact interval so a resize leaves the opposite edge fixed.
      // Later source and preset changes should still follow a live window.
      const follow = state.end >= state.now || (live && state.end === data.end && state.range !== range);
      return navigate({end:state.end, range:state.range, follow});
    },
    jump(value) {
      const at = time.parse(value);
      if (at == null || at < 0 || at > state.now - state.range * 60000) return;
      state.set(at);
      return navigate({start:at, range:state.range});
    },
    shift(days) {
      const key = time.day(state.start) + days * 86400000;
      const wall = new Date(key).toISOString().slice(0, 10) + "T" + time.clock(state.start);
      // If the target hour was skipped, advance by the clock change.
      state.set(time.parse(wall, true) + state.start % 60000);
      return state.commit();
    },
    step(by) {
      const button = $(by < 0 ? "older" : "newer");
      if (!button.disabled) return button.onclick();
    },
    latest:() => navigate({end:null}),
    request(next) {
      // Further gestures start from the requested window, even if its
      // readings have not arrived yet.
      state.set((next.end ?? state.now) - next.range * 60000, next.range);
      return loadArchive(next);
    },
    cancelPreview() {
      // A preview invalidates the old response. Resume the interrupted
      // request if the browser cancels the gesture, e.g. to scroll.
      if (pendingArchive) return state.request(pendingArchive);
      state.reset();
    },
    reset() {
      if (pendingArchive) finishArchive();
      Object.assign(state, {start:data.start, end:data.end, range});
      root.preview?.();
    }
  };
  root.model = state;
  root.hidden = false;
  root.updateBounds = now => {
    state.now = Math.max(data.end, now);
    root.refreshBounds?.();
  };
  updateNavigation = pending => {
    $("older").disabled = !!pending || data.older == null;
    $("newer").disabled = !!pending || data.newer == null;
  };
  $("older").onclick = () => navigate({end:data.older});
  $("newer").onclick = () => navigate({end:data.newer});
  $("now").onclick = state.latest;
  $("dayBack").onclick = () => state.shift(-1);
  $("dayForward").onclick = () => state.shift(1);
  for (const m of [15, 60, 360, 720, 1440]) {
    $("timeline" + m).setAttribute("aria-pressed", m === range);
    $("timeline" + m).onclick = () => {
      // Keep the chosen start for a calendar jump. Zoom a freely positioned
      // window around its midpoint, and keep a latest window at the present.
      const requested = root.selection?.() ?? pendingArchive ?? {start:anchor, end:live ? null : data.end, range};
      if (requested.start != null || requested.end == null || requested.end >= state.now) return navigate({range:m});
      // Use a whole-minute center so toggling an odd preset and back
      // neither introduces hidden seconds nor drifts by a minute.
      const center = Math.round(requested.end / 60000) - Math.floor(requested.range / 2);
      return navigate({range:m, end:Math.min(state.now, (center + Math.floor(m / 2)) * 60000)});
    };
  }
  root.render?.();
}

let archiveRequest = 0, pendingArchive, updateNavigation, redrawArchive, reloadArchive;
function finishArchive() {
  pendingArchive = undefined;
  updateNavigation?.();
  $("archive").removeAttribute("aria-busy");
}
function cancelArchive() {
  $("timelineTip").hidden = true;
  archiveRequest++;
  $("traversal").cancel?.();
  $("traversal").model?.reset();
  finishArchive();
}

async function loadArchive({end, source, range = 60, start, follow = false}, filterEvents = false) {
  const current = session, request = ++archiveRequest;
  $("traversal").stopInput?.();
  $("traversal").resume?.();
  $("retryArchive").hidden = true;
  pendingArchive = {end:follow ? null : end, source, range, start};
  updateNavigation?.(pendingArchive);
  const active = () => current === session && request === archiveRequest && page === "archive";
  const devices = [lastStatus, ...(lastStatus.additional ?? [])];
  $("archive").setAttribute("aria-busy", "true");
  try {
    const fetchPage = (until, name, detail) => {
      const query = [];
      if (until != null) query.push("end=" + until);
      if (name) query.push("source=" + encodeURIComponent(name));
      query.push((detail ? "minutes=" : "timeline=") + range);
      return api("history?" + query.join("&"));
    };
    // Read the selected series once, then request only power transitions
    // for the other devices, anchored to the same server timestamp.
    const data = await fetchPage(end, source, true);
    if (!active()) return;
    const sources = [...new Set([...devices.map(sourceName), data.source])];
    const pages = [];
    for (let i = 0; i < sources.length; i += 2) {
      pages.push(...await Promise.all(sources.slice(i, i + 2).map(name =>
        name === data.source ? data : fetchPage(data.end, name, false))));
      if (!active()) return;
    }
    // A reply between pointer-down and the first movement must not take
    // the ruler away from the user. Movement invalidates this request.
    if ($("traversal").gesture) {
      await $("traversal").gesture;
      if (!active()) return;
    }
    const filter = $("sourceFilter");
    filter.replaceChildren();
    for (const name of new Set([...sources, ...data.sources])) filter.add(new Option(name, name));
    filter.value = data.source;
    // Live windows advance. Pinned windows use the server's actual cutoff,
    // including when a longer range was capped at the current time.
    const shown = {end:follow || end == null ? null : data.end, source:data.source, range, start};
    // A second action should refine the pending request.
    function navigate(changes) {
      if (changes) $("notice").textContent = "";
      const next = {...(pendingArchive ?? shown), ...$("traversal").selection?.(), ...changes};
      // Only calendar jumps pin a start. Keep it even when a
      // larger window temporarily hits the server's current-time cutoff.
      if (changes && "end" in changes) next.start = undefined;
      if (next.start != null && (changes?.range || changes?.start != null)) {
        next.end = next.start + next.range * 60000;
      }
      return $("traversal").model.request(next);
    }
    reloadArchive = () => {
      $("traversal").invalidate?.();
      return navigate();
    };
    const select = name => navigate({source:name});
    filter.onchange = () => {
      const selected = filter.value;
      filter.value = data.source;
      return select(selected);
    };
    timeNavigator(data, range, navigate, sources, shown.end == null, start);
    const names = devices.map(nut => devices.some(other => other !== nut && other.ups === nut.ups)
      ? sourceName(nut) : nut.ups);
    if (sources.length > names.length) names.push(data.source);
    $("timeline").hidden = false;
    renderTimeline(pages, names, data.end, select, data.source);
    const selected = historyWindow(data.history, data.start, data.end);
    const last = selected.intervals.at(-1);
    if (data.continues && last && last.end === data.history.at(-1)?.at && !last.restored) last.end = data.end;
    const events = pages.flatMap((p, device) => {
      const window = p === data ? selected : historyWindow(p.history, p.start, p.end);
      return window.events.map(e => ({ ...e, device }));
    });
    archiveEvents(events.sort((a, b) => b.at - a.at), names, sources, filterEvents ? data.source : undefined);
    const { points, intervals } = selected;
    const time = formatter({hour:"2-digit", minute:"2-digit", second:range < 6 ? "2-digit" : undefined, hourCycle:"h23"}).format;
    redrawArchive = () => {
      $("archivePlot").innerHTML = points.length
        ? chart(points, intervals, data.start, data.end, $("archivePlot").clientWidth, time, "archiveFill")
        : '<p class="empty">No readings in this range</p>';
    };
    redrawArchive();

    const date = formatter({dateStyle:"medium",timeStyle:"medium"}).format;
    const percent = (value) => value == null ? "—" : value + "%";
    paginate("rows", points.length, (from, to) => {
      $("readings").innerHTML = points.slice(points.length - to, points.length - from).reverse().map((p) =>
        `<tr><td>${date(p.at)}</td><td>${labels[p.power]}</td><td>${percent(p.battery)}</td><td>${percent(p.load)}</td></tr>`
      ).join("");
      $("readingTable").scrollTop = 0;
    });
  } catch (error) {
    const root = $("traversal");
    if (active() && root.gesture) await root.gesture;
    if (active()) {
      if (root.model) {
        root.model.reset();
        root.render?.();
      }
      const retry = $("retryArchive");
      retry.hidden = false;
      retry.onclick = () => {
        $("notice").textContent = "";
        return loadArchive({end, source, range, start, follow}, filterEvents);
      };
      $("notice").textContent = error.message;
    }
  } finally {
    if (request === archiveRequest) finishArchive();
  }
}
