// <wnc-calendar>: one month of days. Set .max and .mark, then listen for "pick".
(() => {
  const MIN = 60000,
    DAY = 1440 * MIN;
  const modified = (event) => event.altKey || event.ctrlKey || event.metaKey;
  const fmt = (options) => (at) => formatter({...options, timeZone:"UTC"}).format(at);
  const month = fmt({ month: "long", year: "numeric" });
  const full = fmt({ weekday: "long", day: "numeric", month: "long", year: "numeric" });
  const dayOf = (at) => Math.floor(at / DAY) * DAY;
  const shiftMonth = (at, n) => {
    const d = new Date(at),
      last = new Date(Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + n + 1, 0));
    return Date.UTC(last.getUTCFullYear(), last.getUTCMonth(), Math.min(d.getUTCDate(), last.getUTCDate()));
  };
  const chevron = (name) => `<svg aria-hidden="true"><use href="/icons.svg#${name}"/></svg>`;
  customElements.define(
    "wnc-calendar",
    class extends HTMLElement {
      connectedCallback() {
        if (this.grid) return;
        this.innerHTML = `<div class="calHead"><button type="button" class="pointer">${chevron("chevron-left")}</button>
      <b aria-live="polite"></b><button type="button" class="pointer">${chevron("chevron-right")}</button></div>
      <div class="calWeek" aria-hidden="true"></div>
      <div class="calGrid" role="group"></div>`;
        [this.prev, this.next] = this.querySelectorAll("button");
        this.caption = this.querySelector("b");
        this.grid = this.querySelector(".calGrid");
        const localize = () => {
          this.prev.setAttribute("aria-label", tr("Previous month"));
          this.next.setAttribute("aria-label", tr("Next month"));
          this.grid.setAttribute("aria-label", tr("Date"));
          const weekday = fmt({weekday:"short"});
          this.querySelector(".calWeek").innerHTML = Array.from({length:7}, (_, i) =>
            `<span>${weekday(Date.UTC(2023, 0, 2 + i)).slice(0, 2)}</span>`).join("");
        };
        localize();
        i18next.on("languageChanged", localize);
        this.prev.onclick = () => this.draw(shiftMonth(this.cursor, -1));
        this.next.onclick = () => this.draw(Math.min(shiftMonth(this.cursor, 1), dayOf(this.max)));
        this.grid.onclick = (event) => {
          const day = event.target.closest("button");
          if (day) this.dispatchEvent(new CustomEvent("pick", { detail: +day.dataset.at }));
        };
        this.grid.onkeydown = (event) => {
          if (modified(event)) return;
          const at = this.cursor,
            weekday = (new Date(at).getUTCDay() + 6) % 7;
          const to = {
            ArrowLeft: at - DAY,
            ArrowRight: at + DAY,
            ArrowUp: at - 7 * DAY,
            ArrowDown: at + 7 * DAY,
            Home: at - weekday * DAY,
            End: at + (6 - weekday) * DAY,
            PageUp: shiftMonth(at, -1),
            PageDown: shiftMonth(at, 1),
          }[event.key];
          if (to == null) return;
          event.preventDefault();
          this.draw(Math.min(to, dayOf(this.max)));
          this.focusDay();
        };
      }
      show(value) {
        this.value = dayOf(value);
        this.draw(this.value);
      }
      focusDay() {
        this.grid.querySelector("[tabindex='0']").focus({ preventScroll: true });
      }
      draw(cursor) {
        this.cursor = cursor = Math.max(0, cursor);
        const d = new Date(cursor),
          y = d.getUTCFullYear(),
          m = d.getUTCMonth();
        const first = Date.UTC(y, m, 1),
          today = dayOf(this.max);
        const count = new Date(Date.UTC(y, m + 1, 0)).getUTCDate();
        this.caption.textContent = month(cursor);
        this.prev.disabled = first <= 0;
        this.next.disabled = Date.UTC(y, m + 1, 1) > today;
        const hadFocus = this.grid.contains(document.activeElement);
        this.grid.innerHTML = Array.from({ length: count }, (_, i) => {
          const at = first + i * DAY;
          return `<button type="button" class="pointer" data-at="${at}" tabindex="${at === cursor ? 0 : -1}"
        aria-pressed="${at === this.value}" ${at === today ? 'aria-current="date"' : ""} ${at > today ? "disabled" : ""}
        aria-label="${full(at)}">${i + 1}<span class="strip" aria-hidden="true"></span></button>`;
        }).join("");
        this.grid.firstElementChild.style.gridColumn = ((new Date(first).getUTCDay() + 6) % 7) + 1;
        this.mark(first, first + count * DAY);
        if (hadFocus) this.focusDay();
      }
    },
  );
  // <wnc-reel>: a looping number column. Scroll, drag, click, type or use the arrow keys.
  customElements.define(
    "wnc-reel",
    class extends HTMLElement {
      connectedCallback() {
        if (this.size) return;
        this.size = +this.dataset.size;
        this.tabIndex = 0;
        this.setAttribute("role", "spinbutton");
        this.setAttribute("aria-valuemin", 0);
        this.setAttribute("aria-valuemax", this.size - 1);
        this.onkeydown = (event) => {
          if (modified(event)) return;
          const by = { ArrowUp: 1, ArrowDown: -1, PageUp: 5, PageDown: -5 }[event.key];
          if (by) {
            event.preventDefault();
            return this.move(by);
          }
          if (event.key === "Home" || event.key === "End") {
            event.preventDefault();
            return this.move((event.key === "Home" ? 0 : this.size - 1) - this.value);
          }
          if (!/^\d$/.test(event.key)) return;
          const fresh = Date.now() - (this.typedAt ?? 0) > 1200,
            both = (this.value % 10) * 10 + +event.key;
          const next = fresh || both >= this.size ? +event.key : both;
          this.typedAt = fresh ? Date.now() : 0;
          this.move(next - this.value);
        };
        this.addEventListener(
          "wheel",
          (event) => {
            event.preventDefault();
            if (event.deltaMode) return this.move(Math.sign(event.deltaY));
            const pixels = (this.scrollPixels ?? 0) + event.deltaY;
            const rows = Math.trunc(pixels / 40);
            this.scrollPixels = pixels % 40;
            if (rows) this.move(rows);
          },
          { passive: false },
        );
        this.onpointerdown = (event) => {
          if (event.button || !event.isPrimary) return;
          let from = event.clientY,
            moved = false;
          const row = event.target.closest("span");
          this.setPointerCapture(event.pointerId);
          this.onpointermove = (e) => {
            const rows = Math.trunc((from - e.clientY) / 30);
            if (rows) {
              moved = true;
              from -= rows * 30;
              this.move(rows);
            }
          };
          this.onpointerup = this.onpointercancel = (e) => {
            if (e.type === "pointerup" && !moved && row) this.move(+row.dataset.by);
            this.onpointermove = this.onpointerup = this.onpointercancel = null;
          };
        };
      }
      move(by) {
        this.set((this.value + (by % this.size) + this.size) % this.size);
        this.dispatchEvent(new Event("input"));
      }
      set(value) {
        this.value = value;
        this.setAttribute("aria-valuenow", value);
        this.innerHTML = [-2, -1, 0, 1, 2]
          .map(
            (by) =>
              `<span data-by="${by}" class="${by ? (Math.abs(by) === 2 ? "far" : "") : "mid"}">${String((value + by + this.size) % this.size).padStart(2, "0")}</span>`,
          )
          .join("");
      }
    },
  );

  const root = $("traversal");
  const pop = $("dayPop"),
    trigger = $("dayOpen"),
    calendar = pop.querySelector("wnc-calendar");
  const [hours, minutes] = pop.querySelectorAll("wnc-reel");
  const HOUR = 60 * MIN;
  const shortDay = fmt({ weekday: "short", day: "numeric", month: "short" });
  const fullDay = fmt({ weekday: "short", day: "numeric", month: "short", year: "numeric" });
  const dayMonth = fmt({ day: "numeric", month: "short" });
  const clamp = (v, lo, hi) => Math.max(lo, Math.min(v, hi));
  let state, time;
  const plain = (at) => fullDay(time.day(at)).replace(",", "");
  const clock = (at) => time.clock(at);
  const stamp = (at) => state.range < 6 ? time.seconds(at) : clock(at);
  const zoned = (at) => state.range < 6 ? time.zonedSeconds(at) : time.zoned(at);
  const endClock = (at) => {
    if (clock(at) !== "00:00" || at !== time.midnight(time.day(state.start) + DAY)) return stamp(at);
    return state.range < 6 ? "24:00:00" : "24:00";
  };

  // Align ticks to local midnight, but step in elapsed time across clock changes.
  function* ticks(from, to, step, major) {
    for (let key = time.day(from); time.midnight(key) <= to; key += DAY) {
      const start = time.midnight(key),
        end = time.midnight(key + DAY);
      const first = Math.max(0, Math.ceil((from - start) / (step * MIN))) * step;
      for (let m = first; start + m * MIN < end && start + m * MIN <= to; m += step) {
        yield { at: start + m * MIN, day: m === 0, big: m % major === 0 };
      }
    }
  }

  // Use exact daily transitions for the rulers. Only an open calendar
  // needs the rest of the month, in compact, week-long summaries.
  const cache = new Map();
  const previewError = () => tr("Some timeline previews could not load.");
  let needed = new Set();
  let queue = [],
    requestedFrom, requestedTo, requestedAt, dragRefresh,
    running = 0,
    paint = 0;
  const cacheKey = (name, day) => day + ":" + name;

  function previewBounds() {
    // The enlarged ruler can reach past the three days on a narrow phone.
    const overview = days(), detail = busy?.el === ruler ? fine.t : near();
    return {
      from: dayOf(Math.min(overview.from, detail.from)),
      to: Math.ceil(Math.max(overview.to, detail.to) / DAY) * DAY,
    };
  }

  function requestBands() {
    if (!state || page !== "archive") return;
    const { from, to } = previewBounds();
    needed = new Set();
    requestedFrom = from;
    requestedTo = to;
    requestedAt = state.now;
    queue = [];
    function add(first, last, summary) {
      for (const name of state.sources) {
        let job;
        for (let day = dayOf(Math.min(last - 1, state.now)); day >= dayOf(first); day -= DAY) {
          const key = cacheKey(name, day);
          if (needed.has(key)) continue;
          needed.add(key);
          const item = cache.get(key);
          const until = Math.min(day + DAY, state.now);
          if (item && (summary || !item.summary)) {
            if (item.until >= until || (state.now - item.until < 30000 && state.end <= item.until)) continue;
            // Coalesce newer cutoffs while a fetch for this day is in flight.
            if (item.loading) {
              item.refresh = true;
              continue;
            }
          }
          if (summary && job && job.first === day + DAY && job.days.length < 7) {
            job.first = day;
          } else {
            job = { name, first: day, until, summary, days: [] };
            queue.push(job);
          }
          job.days.push({ day, key });
        }
      }
    }
    add(from, to, false);
    if (pop.matches(":popover-open")) add(calendar.from, calendar.to, true);
    if (cache.size > 40 * state.sources.length) {
      for (const key of cache.keys()) if (!needed.has(key)) cache.delete(key);
    }
    queue.sort((a, b) => Number(a.summary) - Number(b.summary) || b.until - a.until);
    pump();
  }

  function calendarSegments(data) {
    const segments = [];
    data.cells.forEach((power, index) => {
      if (!power) return;
      const start = data.start + index * data.cell_ms;
      const last = segments.at(-1);
      if (last?.power === power && last.end === start) last.end += data.cell_ms;
      else segments.push({ start, end: start + data.cell_ms, power });
    });
    return segments;
  }

  function pump() {
    while (running < 2 && queue.length) {
      const job = queue.shift();
      const { name, first, until, summary, days } = job;
      const next = cache.get(cacheKey(name, days[0].day + DAY));
      if (next && !next.loading && !next.hasEarlier) {
        for (const { key } of days) cache.set(key, { until, segments: [], hasEarlier: false });
        continue;
      }
      for (const entry of days) {
        const old = cache.get(entry.key);
        entry.item = { loading: true, until, summary, segments: old?.summary && !summary ? [] : old?.segments ?? [] };
        cache.set(entry.key, entry.item);
      }
      running++;
      const span = Math.max(1, Math.ceil((until - first) / MIN));
      const param = summary ? "calendar" : "timeline";
      api("history?" + param + "=" + span + "&end=" + until + "&source=" + encodeURIComponent(name))
        .then((data) => {
          const segments = summary
            ? calendarSegments(data)
            : powerSegments(data.history, first, true, data.continues ? data.end : undefined);
          const earlier = summary ? data.earlier : data.older != null || data.history[0]?.at < first;
          for (const { day, key, item } of days) {
            if (cache.get(key) !== item) continue;
            const slice = summary
              ? segments
                  .filter((s) => s.start < day + DAY && s.end > day)
                  .map((s) => ({ ...s, start: Math.max(s.start, day), end: Math.min(day + DAY, s.end) }))
              : segments;
            cache.set(key, { until, summary, segments: slice, hasEarlier: earlier || segments[0]?.start < day });
          }
          if (!summary) overviewKey = null;
          cancelAnimationFrame(paint);
          paint = requestAnimationFrame(() => {
            if (!state || page !== "archive") return;
            drawRuler();
            if (pop.matches(":popover-open")) marks();
          });
        })
        .catch(() => {
          for (const { key, item } of days) {
            if (cache.get(key) !== item) continue;
            cache.delete(key);
            if (needed.has(key) && !$("notice").textContent) $("notice").textContent = previewError();
          }
        })
        .finally(() => {
          running--;
          if (days.some(({ item }) => item.refresh)) requestBands();
          else pump();
        });
    }
    if (!running && $("notice").textContent === previewError() && [...needed].every(key => cache.has(key))) {
      $("notice").textContent = "";
    }
  }

  function* intervals(name, from, to, combined = false) {
    for (let day = dayOf(from); day < to; day += DAY) {
      const item = cache.get(cacheKey(name, day));
      if (item?.summary && !combined) continue;
      for (const seg of item?.segments ?? []) {
        if (seg.start >= to) break;
        if (seg.end > from) yield seg;
      }
    }
  }
  function laneGap(height, count) {
    return Math.min(height === 26 ? 2 : 5, height / count / 3);
  }

  // Draw online first so even a short incident remains visible at day scale.
  // No green baseline through missing data. Calendar strips combine all UPSes.
  const markerWidth = 3;
  function bands(from, to, width, top, height, combined = false) {
    const count = combined ? 1 : state.sources.length;
    const gap = laneGap(height, count);
    const h = (height + gap) / count - gap;
    const x = (at) => clamp(((at - from) / (to - from)) * width, 0, width);
    const paths = new Map();
    state.sources.forEach((name, index) => {
      const y = top + (combined ? 0 : index * (h + gap));
      const online = !combined && name === state.source ? "lane mine" : "lane";
      for (const seg of intervals(name, from, to, combined)) {
        const power = seg.power;
        const kind =
          power === "online" ? online : power === "calibrating" ? "calibration" : power === "unknown" ? "fault" : "out";
        const minimum = power === "online" ? 0 : Math.min(markerWidth, width);
        const a = Math.min(x(seg.start), width - minimum),
          b = Math.max(a + minimum, x(seg.end));
        const path = paths.get(kind) ?? [];
        path.push(`M${a.toFixed(2)} ${y.toFixed(2)}H${b.toFixed(2)}v${h.toFixed(2)}H${a.toFixed(2)}Z`);
        paths.set(kind, path);
      }
    });
    return ["lane", "lane mine", "calibration", "fault", "out"]
      .map((kind) => (paths.has(kind) ? `<path class="${kind}" d="${paths.get(kind).join("")}"/>` : ""))
      .join("");
  }

  let changed = false,
    wheelEnd,
    wheelPosition;
  function preview(start, range) {
    const before = state.start, length = state.range;
    state.set(start, range);
    if (state.start !== before || state.range !== length) changed = true;
  }
  function commit() {
    clearTimeout(wheelEnd);
    wheelPosition = null;
    if (!changed) return;
    changed = false;
    return state.commit();
  }
  const duration = (r) => [r >= 60 && Math.floor(r / 60) + " h", r % 60 && (r % 60) + " min"].filter(Boolean).join(" ");
  const isLatest = () => state.end >= state.now;
  const still = matchMedia("(prefers-reduced-motion: reduce)"),
    phone = matchMedia("(max-width: 760px)");

  // One edge moves. The other edge stays where it is.
  function moveEdge(edge, at, from = state.start, to = state.end) {
    const { start, end } = state;
    state.resize(edge, at, from, to);
    if (state.start !== start || state.end !== end) changed = true;
  }
  let busy = null; // the gesture in progress on any track
  function releaseGesture(g) {
    busy = null;
    root.gesture = null;
    g.release();
    clearTimeout(g.timer);
    cancelAnimationFrame(g.frame);
    g.el.classList.remove("dragging");
    delete g.el.dataset.drag;
  }

  // A strip of time. Its view follows the selection, except during a gesture.
  function makeTrack(el, { home, draw, tap = () => {}, snap = 1, stepped = false, inset = () => 0 }) {
    const t = { ...home(), s: state.start, e: state.end };
    let goal = { ...t },
      frame = 0;
    const width = () => Math.max(1, el.clientWidth),
      span = () => t.to - t.from;
    const x = (at) => ((at - t.from) / span()) * width();
    const at = (clientX) => t.from + ((clientX - el.getBoundingClientRect().left) / width()) * span();
    const live = () => {
      t.s = state.start;
      t.e = state.end;
    };
    const stop = () => {
      cancelAnimationFrame(frame);
      frame = 0;
    };

    function glide(to, all) {
      stop();
      goal = to;
      const a = { ...t },
        size = to.to - to.from;
      const far = Math.abs(to.from - a.from) > 3 * size;
      const same =
        Math.abs(to.from - a.from) +
          Math.abs(to.to - a.to) +
          (all ? Math.abs(a.s - state.start) + Math.abs(a.e - state.end) : 0) <
        1000;
      if (still.matches || far || same) {
        Object.assign(t, to);
        live();
        return draw();
      }
      const began = performance.now();
      const tick = (time) => {
        const k = clamp((time - began) / 240, 0, 1),
          ease = 1 - (1 - k) ** 3,
          mix = (p, q) => p + (q - p) * ease;
        t.from = mix(a.from, to.from);
        t.to = mix(a.to, to.to);
        if (all) {
          t.s = mix(a.s, state.start);
          t.e = mix(a.e, state.end);
        } else live();
        frame = k < 1 ? requestAnimationFrame(tick) : 0;
        draw();
      };
      frame = requestAnimationFrame(tick);
      draw();
    }
    function sync() {
      if (busy?.el === el) {
        live();
        if (busy.free != null) {
          t.s = busy.free;
          t.e = busy.free + state.range * MIN;
        }
        return draw();
      }
      const to = home();
      if (!busy) return glide(to, true);
      if (!stepped) {
        stop();
        Object.assign(t, (goal = to));
        live();
        return draw();
      }
      if (to.from !== goal.from || to.to !== goal.to) glide(to, false);
      else if (!frame) {
        live();
        draw();
      }
    }

    function begin(event, kind, seek) {
      clearTimeout(wheelEnd);
      wheelPosition = null;
      stop();
      live();
      const g = (busy = {
        id: event.pointerId,
        el,
        kind,
        x0: event.clientX,
        y0: event.clientY,
        seek,
        x: event.clientX,
        s: state.start,
        e: state.end,
        from: t.from,
        size: span(),
        moved: false,
      });
      root.gesture = new Promise(resolve => { g.release = resolve; });
      g.off = event.clientX - el.getBoundingClientRect().left - x(seek ?? (kind === "end" ? g.e : g.s));
      el.setPointerCapture(event.pointerId);
      el.classList.add("dragging");
      el.dataset.drag = kind;
      hold(g);
      g.last = performance.now();
      g.frame = requestAnimationFrame(function loop(time) {
        if (busy !== g) return;
        step(g, time);
        g.frame = requestAnimationFrame(loop);
      });
      draw();
    }
    // How far the pointer is past the usable part of the strip.
    function outside(g) {
      const edge = g.kind === "start" || g.kind === "end",
        pad = edge ? inset() : 0;
      const px = g.x - el.getBoundingClientRect().left - (edge ? g.off : 0);
      return px < pad ? px - pad : Math.max(0, px - width() + pad);
    }
    // Hold an edge still and the strip zooms in, so one minute is easy to hit.
    function hold(g) {
      clearTimeout(g.timer);
      g.heldX = g.x;
      if (g.zoom || (g.kind !== "start" && g.kind !== "end")) return;
      g.timer = setTimeout(() => {
        if (busy !== g || width() / (span() / MIN) >= 2 || Math.abs(outside(g)) > 0.5) return;
        const size = (width() / 4) * MIN,
          f = (g.x - el.getBoundingClientRect().left - g.off) / width(),
          edge = t.from + f * span();
        g.moved = true;
        g.zoom = {
          began: performance.now(),
          a: { from: t.from, to: t.to },
          b: { from: edge - f * size, to: edge + (1 - f) * size },
        };
      }, 420);
    }
    function step(g, time) {
      const dt = Math.min(40, time - g.last);
      g.last = time;
      if (g.zoom && !g.zoom.done) {
        const { a, b, began } = g.zoom,
          k = still.matches ? 1 : clamp((time - began) / 260, 0, 1),
          ease = 1 - (1 - k) ** 3;
        t.from = a.from + (b.from - a.from) * ease;
        t.to = a.to + (b.to - a.to) * ease;
        g.zoom.done = k === 1;
        g.dirty = true;
      }
      // Past either end, the strip brings more time into reach. The other edge stays in view.
      if (g.moved && g.kind !== "pan") {
        const over = outside(g),
          way = Math.sign(over),
          grows = g.kind === "end" ? way > 0 : way < 0;
        const room =
          g.kind === "end"
            ? way > 0
              ? state.end < Math.min(state.now, g.s + DAY)
              : g.zoom && state.range > 1
            : g.kind === "start"
              ? way > 0
                ? g.zoom && state.range > 1
                : state.range < 1440
              : way < 0 || !isLatest();
        if (way && room && (g.x - g.x0) * way > 2) {
          const by = (((clamp(over, -60, 60) * span()) / width()) * dt) / 160;
          t.from += by;
          t.to += by;
          g.dirty = true;
          if (grows && !g.zoom && g.kind !== "move") {
            const f = (inset() + 4) / width();
            if (g.kind === "end") t.from = Math.min(t.from, (g.s - f * t.to) / (1 - f));
            else t.to = Math.max(t.to, (g.e - f * t.from) / (1 - f));
          }
        }
      }
      if (g.dirty) apply(g);
    }
    function apply(g) {
      g.dirty = false;
      if (!g.moved) return;
      if (g.kind === "pan") {
        const s = clamp(g.s - ((g.x - g.x0) / width()) * g.size, 0, state.now - state.range * MIN);
        g.free = s;
        t.from = g.from + s - g.s;
        t.to = t.from + g.size;
        const to = Math.min(Math.round(s / (snap * MIN)) * snap * MIN, state.now - state.range * MIN);
        to === state.start ? sync() : preview(to);
        return;
      }
      // A dragged edge stops short of the strip's end, so its time stays readable while the strip scrolls.
      let px = g.x - el.getBoundingClientRect().left - g.off;
      if (g.kind === "end" || g.zoom) px = Math.min(px, width() - inset());
      if (g.kind === "start" || g.zoom) px = Math.max(px, inset());
      const want = t.from + (px / width()) * span();
      if (g.kind === "move") {
        const to = Math.round(want / (snap * MIN)) * snap * MIN;
        if (to !== state.start) preview(to);
      } else moveEdge(g.kind, want, g.s, g.e);
      if (g.zoom) draw();
    }
    el.addEventListener("pointermove", (event) => {
      const g = busy;
      if (g?.el !== el || g.id !== event.pointerId) return;
      g.x = event.clientX;
      if (!g.moved && Math.abs(g.x - g.x0) < Math.max(3, Math.abs(event.clientY - g.y0))) return;
      g.moved = g.dirty = true;
      if (Math.abs(g.x - g.heldX) > 2) hold(g);
    });
    const finish = (event) => {
      const g = busy;
      if (g?.el !== el || g.id !== event.pointerId) return;
      if (g.dirty && event.type === "pointerup") apply(g);
      releaseGesture(g);
      sync();
      if (event.type === "pointerup") {
        if (!g.moved) tap(g, at(event.clientX));
        commit();
      } else if (changed) {
        changed = false;
        state.cancelPreview();
        requestBands();
      }
    };
    el.addEventListener("pointerup", finish);
    el.addEventListener("pointercancel", finish);
    el.addEventListener("lostpointercapture", finish);
    el.addEventListener(
      "wheel",
      (event) => {
        const by = Math.abs(event.deltaX) > Math.abs(event.deltaY) ? event.deltaX : event.shiftKey ? event.deltaY : 0;
        if (!by || busy || !state) return;
        event.preventDefault();
        wheelPosition = clamp(
          (wheelPosition ?? state.start) + (by * span()) / width(),
          0,
          state.now - state.range * MIN,
        );
        preview(Math.round(wheelPosition / (snap * MIN)) * snap * MIN);
        clearTimeout(wheelEnd);
        wheelEnd = setTimeout(commit, 160);
      },
      { passive: false },
    );
    return {
      t,
      x,
      at,
      width,
      sync,
      begin,
      stop,
      redraw() {
        if (!busy && !frame) {
          Object.assign(t, (goal = home()));
          live();
        }
        draw();
      },
    };
  }

  // Match the drawn row before looking for a nearby outage. Five pixels
  // on the three-day strip can span more than an hour on a small screen.
  function centerAt(track, at, clientY, markerOnly = false) {
    const detail = track === fine,
      height = detail ? 47 : 26,
      y = clientY - (detail ? ruler : lanes).getBoundingClientRect().top - (detail ? 36 : 0),
      count = state.sources.length,
      gap = laneGap(height, count),
      row = Math.floor(((y + gap / 2) * count) / (height + gap)),
      reach = (5 * (track.t.to - track.t.from)) / track.width();
    let middle = at, nearest = Infinity;
    if (y >= 0 && y < height) {
      for (const seg of intervals(state.sources[row], at - reach, at + reach)) {
        if (!["on_battery", "low_battery", "forced_shutdown"].includes(seg.power)) continue;
        if (markerOnly) {
          const left = Math.min(track.x(seg.start), track.width() - markerWidth);
          if (track.x(at) < left || track.x(at) > Math.max(left + markerWidth, track.x(seg.end))) continue;
        }
        const distance = Math.max(0, seg.start - at, at - seg.end);
        if (distance >= nearest) continue;
        nearest = distance;
        // A minimum-width marker can extend past the actual outage.
        const half = state.range * MIN / 2;
        middle = seg.end - seg.start <= 2 * half
          ? (seg.start + seg.end) / 2
          : clamp(at, seg.start + half, seg.end - half);
      }
    }
    if (markerOnly && nearest === Infinity) return;
    return Math.round(middle / MIN - state.range / 2) * MIN;
  }
  function commitKey(event) {
    if (!event.repeat) return commit();
    clearTimeout(wheelEnd);
    wheelEnd = setTimeout(commit, 160);
  }
  function edgeKeys(grip) {
    grip.addEventListener("keydown", (event) => {
      if (!state || busy || modified(event)) return;
      const edge = grip.dataset.grip,
        now = state[edge];
      const by =
        { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1 }[event.key] * (event.shiftKey ? 15 : 1) ||
        { PageUp: 60, PageDown: -60 }[event.key];
      const to = by ? now + by * MIN : event.key === "Home" ? now - DAY : event.key === "End" ? now + DAY : null;
      if (to == null) return;
      event.preventDefault();
      event.stopPropagation();
      moveEdge(edge, to);
      commitKey(event);
    });
  }
  function windowKeys(event) {
    if (!state || busy || modified(event)) return;
    const by = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1 }[event.key];
    if (by) {
      preview(state.start + by * (event.shiftKey ? 15 : 1) * MIN);
      commitKey(event);
    } else if (event.key === "PageUp" || event.key === "PageDown") state.step(event.key === "PageUp" ? 1 : -1);
    else if (event.key === "End") state.latest();
    else return;
    event.preventDefault();
  }
  function describe(grip) {
    const edge = grip.dataset.grip,
      at = state[edge];
    const lo = edge === "start" ? Math.max(0, state.end - DAY) : state.start + MIN,
      hi = edge === "start" ? state.end - MIN : Math.min(state.start + DAY, state.now);
    grip.setAttribute("aria-valuemin", 0);
    grip.setAttribute("aria-valuemax", (hi - lo) / MIN);
    grip.setAttribute("aria-valuenow", (at - lo) / MIN);
    grip.setAttribute("aria-valuetext", plain(at) + ", " + zoned(at) + ", " + duration(state.range));
  }
  const STEPS = [1, 5, 10, 15, 30, 60, 120, 180, 360, 720, 1440];
  const over = $("over"),
    ruler = $("ruler"),
    svg = ruler.querySelector("svg"),
    pane = ruler.querySelector(".frame"),
    total = document.querySelector(".rulerWrap .span");
  const grips = [...ruler.querySelectorAll(".grip")],
    [box, seenBox, pick, scale] = over.children,
    [heads, lanes] = box.children;
  let fine, coarse;

  // The labels widen to include seconds below six minutes. Keep room for
  // them before a drag begins, while the opposite edge is still fixed.
  const gripInset = () => parseFloat(getComputedStyle(ruler).getPropertyValue("--seconds-width")) + 4;

  // The ruler shows the selection and its neighborhood. Long selections need less of it.
  function near() {
    const k = clamp(Math.log(state.range / 60) / Math.log(24), 0, 1),
      ratio = phone.matches ? 2.4 - 0.7 * k : 3 - 1.7 * k;
    // Leave enough space for both timestamps, including a 24-hour selection on a phone.
    const width = ruler.clientWidth,
      inset = gripInset();
    const minRatio = width > 2 * inset ? width / (width - 2 * inset) : 1;
    const size = Math.max(45, state.range * Math.max(ratio, minRatio)) * MIN;
    const middle = (state.start + state.end) / 2;
    return { from: middle - size / 2, to: middle + size / 2 };
  }
  // The strip shows three whole days and never an empty day after today.
  // Near midnight it waits before it changes days, so small moves do not make it jump.
  let middleDay = null;
  function days() {
    const middle = (state.start + state.end) / 2,
      slack = (busy ? 6 : 1) * HOUR;
    if (
      middleDay == null ||
      middle < time.midnight(middleDay) - slack ||
      middle >= time.midnight(middleDay + DAY) + slack
    )
      middleDay = time.day(middle);
    const from = Math.min(middleDay - DAY, time.day(state.now) - 2 * DAY);
    return { from: time.midnight(from), to: time.midnight(from + 3 * DAY) };
  }
  function createTracks() {
    fine = makeTrack(ruler, {
      home: near,
      draw: drawRuler,
      inset: gripInset,
      tap(g, at) {
        if (g.kind === "pan") preview(centerAt(fine, at, g.y0));
      },
    });
    coarse = makeTrack(over, {
      home: days, draw: drawOver, snap: 5, stepped: true,
      tap(g, at) {
        // A stationary tap can hit an outage in the drag margin.
        const seek = g.seek ?? centerAt(coarse, at, g.y0, true);
        if (seek != null) preview(seek);
      },
    });
  }

  function drawRuler() {
    if (!fine || !ruler.clientWidth) return;
    const { t, x } = fine,
      w = fine.width(),
      h = ruler.clientHeight,
      px = w / ((t.to - t.from) / MIN),
      flag = grips[0].offsetWidth;
    const a = x(t.s),
      b = x(t.e);
    const major = STEPS.find((s) => s * px >= 62) ?? 1440,
      minor = STEPS.filter((s) => s < major && major % s === 0 && s * px >= 7)[0] ?? major;
    let out =
      state.now < t.to
        ? `<rect class="future" x="${Math.max(0, x(state.now))}" y="0" width="${Math.min(w, w - x(state.now))}" height="${h}"/>`
        : "";
    out += bands(t.from, t.to, w, 36, 47);
    // The day name sits on its midnight line, or moves beside a time label that is in the way.
    const dates = [];
    for (let key = time.day(t.from) + DAY; time.midnight(key) < t.to; key += DAY) {
      const at = time.midnight(key);
      const p = x(at),
        half = 40,
        free = (c) =>
          !dates.some((d) => Math.abs(c - d) < 82) &&
          c > half &&
          c < w - half &&
          !(c > a - flag - half && c < a + half) &&
          !(c > b - half && c < b + flag + half);
      const spot = [p, p + half + 6, p - half - 6].find(free);
      if (spot == null) continue;
      dates.push(spot);
      out += `<text class="date" x="${spot.toFixed(1)}" y="16" text-anchor="middle">${shortDay(spot < p ? key - DAY : key).replace(",", "")}</text>`;
    }
    for (const { at, day, big } of ticks(t.from, t.to, minor, major)) {
      const p = x(at);
      out += `<path class="${day ? "day" : big ? "major" : "minor"}" d="M${p.toFixed(1)} ${day || big ? 23 : 26}V${day ? h : 31}"/>`;
      if (!big || day) continue;
      const half = 24,
        under = (lo, hi) => p > lo - half && p < hi + half;
      if (
        p < half ||
        p > w - half ||
        under(a - flag, a) ||
        under(b, b + flag) ||
        dates.some((c) => Math.abs(p - c) < 64)
      )
        continue;
      out += `<text x="${p.toFixed(1)}" y="16" text-anchor="middle">${clock(at)}</text>`;
    }
    if (state.now < t.to && !isLatest()) out += `<path class="now" d="M${x(state.now).toFixed(1)} 0V${h}"/>`;
    if (svg.markup !== out) svg.innerHTML = svg.markup = out;
    pane.style.left = a + "px";
    pane.style.width = Math.max(1, b - a) + "px";
    const edge =
      busy?.el === ruler && busy.kind !== "pan"
        ? busy.kind
        : grips.find((g) => g.matches(":focus-visible"))?.dataset.grip;
    for (const grip of grips) {
      const start = grip.dataset.grip === "start",
        at = start ? a : b;
      grip.style.left = at + "px";
      grip.classList.toggle("away", at < -1 || at > w + 1);
      grip.classList.toggle("roomy", b - a > 70);
      grip.classList.toggle("held", edge === grip.dataset.grip);
      grip.firstElementChild.textContent = start ? stamp(state.start) : endClock(state.end);
      describe(grip);
    }
    const fromZone = time.zoneName(state.start), toZone = time.zoneName(state.end);
    total.textContent = fromZone === toZone ? duration(state.range) : fromZone + " → " + toZone + " · " + duration(state.range);
    // A held grip can zoom the fixed edge out of view.
    if (busy?.zoom && edge === "start" && b + flag > w) total.textContent += " · " + tr("Ends {{time}}", {time:endClock(state.end)});
    if (busy?.zoom && edge === "end" && a < flag) total.textContent += " · " + tr("Starts {{time}}", {time:stamp(state.start)});
    total.classList.toggle("lit", !!edge);
    const half = total.offsetWidth / 2;
    total.style.left = clamp((Math.max(0, a) + Math.min(w, b)) / 2, half, w - half) + "px";
    const { start, end, range } = state;
    pane.setAttribute("aria-valuemin", 0);
    pane.setAttribute("aria-valuemax", (state.now - range * MIN) / MIN);
    pane.setAttribute("aria-valuenow", start / MIN);
    pane.setAttribute(
      "aria-valuetext",
      `${plain(start)}, ${zoned(start)} to ${zoned(end)}, ${duration(range)}`,
    );
    drawOver();
  }
  // A drag usually moves only the two selection outlines and the beam.
  // Keep the day labels, ticks and power paths in place between day changes.
  let overviewKey;
  function drawOver() {
    if (!coarse || !over.clientWidth) return;
    const { t, x } = coarse,
      w = coarse.width(),
      size = t.to - t.from,
      pct = (at) => ((at - t.from) / size) * 100;
    const key = [t.from, t.to, w, time.day(state.start), time.day(state.end - 1), state.now].join("/");
    if (key !== overviewKey) {
      overviewKey = key;
      let html = bands(t.from, t.to, w, 0, 26);
      if (state.now < t.to) {
        const left = Math.max(0, x(state.now));
        html += `<rect class="future" x="${left}" width="${w - left}" height="26"/><path class="now" d="M${left} 0V26"/>`;
      }
      heads.replaceChildren();
      for (let day = time.day(t.from); time.midnight(day) < t.to; day += DAY) {
        const at = time.midnight(day),
          next = time.midnight(day + DAY);
        if (at > t.from) html += `<path class="midnight" d="M${x(at)} 0V32"/>`;
        const head = document.createElement("div");
        const width = Math.min(100, pct(next)) - Math.max(0, pct(at));
        head.style.width = width + "%";
        head.dataset.day = day;
        head.classList.toggle("on", at < state.end && next > state.start);
        if (width * w > 7400) head.textContent = shortDay(day).replace(",", "");
        heads.append(head);
      }
      lanes.innerHTML = html;
      const step = STEPS.find((s) => ((s * MIN) / size) * w >= 52) ?? 1440;
      scale.replaceChildren();
      let last = -50;
      for (const { at } of ticks(t.from, t.to, step, step)) {
        const p = x(at);
        if (p < 19 || p > w - 19 || p - last < 44) continue;
        const label = document.createElement("span");
        label.style.left = pct(at) + "%";
        label.textContent = clock(at);
        scale.append(label);
        last = p;
      }
    }
    const a = clamp(x(fine.t.from), -3, w + 3),
      b = clamp(x(fine.t.to), -3, w + 3);
    seenBox.style.left = a + "px";
    seenBox.style.width = Math.max(8, b - a) + "px";
    seenBox.classList.toggle("small", b - a < 24);
    const s = clamp(x(fine.t.s), 0, w),
      e = clamp(x(fine.t.e), 0, w);
    const wide = Math.max(5, e - s);
    pick.style.left = clamp((s + e - wide) / 2, 0, w - wide) + "px";
    pick.style.width = wide + "px";
    // The wedge opens from the part of the day that the ruler shows.
    const wedge = root.querySelector(".beam"),
      bounds = root.getBoundingClientRect(),
      top = seenBox.getBoundingClientRect(),
      to = ruler.getBoundingClientRect();
    const y = top.bottom - bounds.top - 1,
      h = Math.max(0, to.top - bounds.top - y + 1),
      c = h * 0.55,
      l = to.left - bounds.left + 9,
      r = to.right - bounds.left - 9,
      p = top.left - bounds.left + (top.width > 24 ? 5 : 1),
      q = top.right - bounds.left - (top.width > 24 ? 5 : 1);
    wedge.style.top = y + "px";
    wedge.style.height = h + "px";
    wedge
      .querySelector("path")
      .setAttribute("d", `M${p} 0C${p} ${c} ${l} ${h - c} ${l} ${h}H${r}C${r} ${h - c} ${q} ${c} ${q} 0Z`);
  }

  ruler.addEventListener("pointerdown", (event) => {
    if (event.button || busy || !state || !event.isPrimary) return;
    event.preventDefault();
    const grip = event.target.closest(".grip");
    (grip ?? pane).focus({ preventScroll: true, focusVisible: false });
    fine.begin(event, grip ? grip.dataset.grip : "pan");
  });
  // Touch browsers can retarget the first UPS row to the day above it.
  // Use the actual pointer position before the browser adjusts the click.
  let pressedHeading = false;
  heads.addEventListener("click", (event) => {
    const head = event.target.closest("[data-day]");
    if (!head || !state || busy || (!pressedHeading && event.detail)) return;
    const delta = (+head.dataset.day - time.day(state.start)) / DAY;
    if (delta) state.shift(delta);
  });
  over.addEventListener("pointerdown", (event) => {
    if (event.button || busy || !state || !event.isPrimary) return;
    pressedHeading = event.clientY < lanes.getBoundingClientRect().top;
    if (pressedHeading) return;
    event.preventDefault();
    pane.focus({ preventScroll: true, focusVisible: false });
    const x = event.clientX - over.getBoundingClientRect().left;
    const outside = x < coarse.x(state.start) - 6 || x > coarse.x(state.end) + 6;
    const seek = outside ? centerAt(coarse, coarse.at(event.clientX), event.clientY) : undefined;
    coarse.begin(event, "move", seek);
  });
  for (const grip of grips) {
    edgeKeys(grip);
    grip.onfocus = grip.onblur = () => {
      if (state && !busy) fine?.redraw();
    };
  }
  pane.addEventListener("keydown", windowKeys);

  function marks() {
    for (const button of calendar.grid.children) {
      const key = +button.dataset.at;
      if (key > calendar.max) continue;
      const from = time.midnight(key),
        to = time.midnight(key + DAY);
      const path = bands(from, to, 30, 0, 5, true);
      const strip = button.firstElementChild;
      if (strip.path === path) continue;
      strip.path = path;
      strip.innerHTML = path ? `<svg viewBox="0 0 30 5" preserveAspectRatio="none">${path}</svg>` : "";
      button.setAttribute("aria-label", full(key) + (path.includes('class="out"') ? ", " + tr("outage") : ""));
    }
  }
  calendar.mark = (first, after) => {
    calendar.from = time.midnight(first);
    calendar.to = time.midnight(after);
    marks();
    requestBands();
    place();
  };
  function place() {
    const r = trigger.getBoundingClientRect();
    pop.style.left = clamp(r.left, 8, innerWidth - pop.offsetWidth - 8) + "px";
    pop.style.top = clamp(r.bottom + 8, 8, innerHeight - pop.offsetHeight - 8) + "px";
  }
  function draft() {
    const wall = new Date(calendar.value + hours.value * HOUR + minutes.value * MIN).toISOString().slice(0, 16);
    // Preserve sub-minute precision and the later occurrence of a repeated hour.
    const start = wall === time.local(state.start) ? state.start : time.parse(wall),
      latest = state.now - state.range * MIN;
    const end = start + state.range * MIN;
    $("show").disabled = start == null || start > latest;
    const text =
      start == null
        ? tr("This time is skipped by a clock change.")
        : start > latest
          ? tr("Latest start is {{time}}", {time:plain(latest) + ", " + zoned(latest)})
          : plain(start) +
            ", " +
            (time.zoneName(start) === time.zoneName(end) ? stamp(start) : zoned(start)) +
            " – " +
            (time.day(end) !== time.day(start) ? dayMonth(time.day(end)) + " " : "") +
            zoned(end);
    setText("draft", text);
    return wall;
  }
  function apply() {
    const wall = draft();
    if ($("show").disabled) return;
    pop.hidePopover();
    trigger.focus({ preventScroll: true });
    if (wall !== time.local(state.start)) state.jump(wall);
  }
  calendar.addEventListener("pick", (event) => {
    calendar.show(event.detail);
    draft();
    place();
  });
  hours.oninput = minutes.oninput = draft;
  pop.addEventListener("focusin", (event) => {
    if (!event.target.closest(".popBody")) return;
    const r = event.target.getBoundingClientRect(),
      top = pop.getBoundingClientRect().top + 3,
      bottom = pop.querySelector(".popFoot").getBoundingClientRect().top - 3;
    pop.scrollTop += r.top < top ? r.top - top : Math.max(0, r.bottom - bottom);
  });
  pop.onkeydown = (event) => {
    if (event.key === "Enter" && !modified(event) && event.target.closest("wnc-reel")) {
      event.preventDefault();
      apply();
    }
  };
  $("show").onclick = apply;
  trigger.popoverTargetElement = pop;
  trigger.onclick = (event) => {
    event.preventDefault();
    if (pop.matches(":popover-open")) return pop.hidePopover();
    if (!state) return;
    pop.showPopover();
    calendar.max = time.day(state.now);
    calendar.show(time.day(state.start));
    const [h, m] = clock(state.start).split(":");
    hours.set(+h);
    minutes.set(+m);
    draft();
    place();
    calendar.focusDay();
  };
  pop.ontoggle = (event) => {
    const open = event.newState === "open";
    trigger.setAttribute("aria-expanded", open);
    (open ? addEventListener : removeEventListener)("scroll", place);
    (open ? addEventListener : removeEventListener)("resize", place);
    if (!open) requestBands();
  };

  function dateText() {
    const first = time.day(state.start),
      last = time.day(state.end - 1);
    if (first === last) return plain(state.start);
    return formatter({dateStyle:"medium", timeZone:"UTC"}).formatRange(first, last);
  }

  function arrange() {
    const wrap = root.querySelector(".rulerWrap");
    if (phone.matches) {
      wrap.after($("older"), $("now"));
      root.querySelector(".duo").after($("timelineRanges"));
    } else {
      wrap.before($("older"));
      root.querySelector(".rangeActions").append($("timelineRanges"), $("now"));
    }
  }
  phone.addEventListener("change", arrange);
  arrange();

  root.refreshBounds = () => {
    if (!state) return;
    $("now").disabled = isLatest();
    $("dayForward").disabled = time.day(state.start) >= time.day(state.now - state.range * MIN);
    $("dayBack").disabled = state.start <= 0;
    if (!busy && requestedAt != null &&
        (state.now - requestedAt >= 30000 || time.day(state.now) !== time.day(requestedAt))) {
      requestBands();
      coarse.sync();
      drawRuler();
    }
    if (pop.matches(":popover-open")) {
      const today = time.day(state.now);
      if (calendar.max !== today) {
        calendar.max = today;
        calendar.draw(calendar.cursor);
      }
      draft();
    }
  };
  root.preview = () => {
    if (!state) return;
    ruler.classList.toggle("seconds", state.range < 6);
    setText("dayLabel", dateText());
    trigger.title =
      plain(state.start) + ", " + zoned(state.start) + " – " + plain(state.end) + ", " + zoned(state.end);
    for (const m of [15, 60, 360, 720, 1440]) $("timeline" + m).setAttribute("aria-pressed", m === state.range);
    root.refreshBounds();
    fine.sync();
    coarse.sync();
    // While scrubbing across days, load only the previews, never the readings.
    if (busy && !dragRefresh) {
      const { from, to } = previewBounds();
      if (from !== requestedFrom || to !== requestedTo) {
        dragRefresh = setTimeout(() => {
          dragRefresh = null;
          requestBands();
        }, 150);
      }
    }
  };
  root.invalidate = () => {
    queue = [];
    needed.clear();
    cache.clear();
  };
  // A new navigation takes over the preview immediately, before its reply.
  root.selection = () => changed ? {start:undefined, end:state.end, range:state.range} : undefined;
  root.stopInput = () => {
    clearTimeout(dragRefresh);
    dragRefresh = null;
    clearTimeout(wheelEnd);
    changed = false;
    wheelPosition = null;
    if (busy) {
      const g = busy;
      releaseGesture(g);
      if (g.el.hasPointerCapture(g.id)) g.el.releasePointerCapture(g.id);
    }
  };
  root.cancel = () => {
    if (pop.matches(":popover-open")) pop.hidePopover();
    root.invalidate();
    root.stopInput();
    cancelAnimationFrame(paint);
    fine?.stop();
    coarse?.stop();
    state = null;
  };
  root.render = () => {
    root.stopInput();
    overviewKey = null;
    state = root.model;
    time = state.time;
    middleDay = null;
    if (!fine) createTracks();
    root.preview();
    requestBands();
  };
  // A previous visit can already have a model, or this deferred script
  // can arrive after the first archive response.
  root.resume = () => {
    if (!state && root.model) root.render();
  };
  if (page === "archive") root.resume();
  new ResizeObserver(() => {
    if (!state || !root.clientWidth) return;
    fine.redraw();
    coarse.redraw();
    const { from, to } = previewBounds();
    if (from !== requestedFrom || to !== requestedTo) requestBands();
  }).observe(root);
})();
