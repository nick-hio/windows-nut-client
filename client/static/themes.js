// Dashboard themes belong to this browser, independently of monitor settings.
(() => {
  const colorLabels = () => ({ bg: tr("Background"), card: tr("Cards"), ink: tr("Text"), accent: tr("Accent"), line: tr("Battery"), load: tr("Load") });
  let labels = colorLabels();
  const keys = Object.keys(labels);
  const presets = [
    {
      id: "prism",
      name: "Prism",
      bg: "#e2e1ff",
      card: "#ffffff",
      ink: "#152239",
      accent: "#4b47c4",
      line: "#116ad3",
      load: "#a52f75",
    },
    {
      id: "midnight",
      name: "Midnight",
      bg: "#10192c",
      card: "#1c2a43",
      ink: "#edf4ff",
      accent: "#91baff",
      line: "#58d9db",
      load: "#c59aff",
    },
    {
      id: "grove",
      name: "Grove",
      bg: "#e1eee3",
      card: "#fbfdf7",
      ink: "#183c34",
      accent: "#216957",
      line: "#16816c",
      load: "#b15b2b",
    },
    {
      id: "ember",
      name: "Ember",
      bg: "#241c27",
      card: "#392a34",
      ink: "#fff2e7",
      accent: "#ffa375",
      line: "#ffce81",
      load: "#ef8fb2",
    },
  ];
  const blueHour = {
    name: "Blue Hour",
    bg: "#191d37",
    card: "#292f50",
    ink: "#f1f1ff",
    accent: "#afb4ff",
    line: "#74d5f1",
    load: "#f6a2c7",
  };
  const q = (selector, parent = document) => parent.querySelector(selector);
  const all = (selector, parent) => [...parent.querySelectorAll(selector)];
  const trigger = q("#themes .theme-trigger"),
    pop = q("#themePicker"),
    panel = q("#themeEditor");
  const search = q("input", pop),
    area = q(".theme-scroll", pop);
  const esc = (s) =>
    s.replaceAll("&", "&amp;").replaceAll('"', "&quot;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
  const icon = (id) => `<svg aria-hidden="true"><use href="/icons.svg#${id}"/></svg>`;
  const check =
    '<span class="theme-check" aria-hidden="true"><svg viewBox="0 0 24 24"><path d="M4 12l5 5L20 6"/></svg></span>';
  const down = '<svg aria-hidden="true" viewBox="0 0 24 24"><path d="m6 9 6 6 6-6"/></svg>';
  const rgb = (h) => [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16));
  const hex = (c) =>
    "#" +
    c
      .map((v) =>
        Math.round(Math.max(0, Math.min(255, v)))
          .toString(16)
          .padStart(2, "0"),
      )
      .join("");
  const lum = (h) => {
    const [r, g, b] = rgb(h).map((v) => ((v /= 255) <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const ratio = (a, b) => {
    const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
    return (x + 0.05) / (y + 0.05);
  };
  const mix = (a, b, t) => {
    const A = rgb(a),
      B = rgb(b);
    return hex(A.map((v, i) => v + (B[i] - v) * t));
  };
  const toHsl = (h) => {
    const [r, g, b] = rgb(h).map((v) => v / 255),
      M = Math.max(r, g, b),
      m = Math.min(r, g, b),
      d = M - m,
      l = (M + m) / 2;
    const H = !d ? 0 : M === r ? ((g - b) / d + 6) % 6 : M === g ? (b - r) / d + 2 : (r - g) / d + 4;
    return [Math.round(H * 60) % 360, Math.round(d ? (d / (1 - Math.abs(2 * l - 1))) * 100 : 0), Math.round(l * 100)];
  };
  const fromHsl = ([h, s, l]) => {
    s /= 100;
    l /= 100;
    const a = s * Math.min(l, 1 - l);
    return hex(
      [0, 8, 4].map((n) => {
        const k = (n + h / 30) % 12;
        return 255 * (l - a * Math.max(-1, Math.min(k - 3, 9 - k, 1)));
      }),
    );
  };
  const cleanHex = (v) => {
    v = v.trim().replace(/^#?/, "#");
    if (/^#[0-9a-f]{3}$/i.test(v)) v = "#" + [...v.slice(1)].map((c) => c + c).join("");
    return /^#[0-9a-f]{6}$/i.test(v) ? v.toLowerCase() : null;
  };
  const foreground = (color) =>
    ratio(color, "#0c1424") >= 4.5 ? "#0c1424" : ratio(color, "#ffffff") >= 4.5 ? "#ffffff" : "#000000";
  const pairs = [
    ["ink", "card", 4.5],
    ["ink", "bg", 4.5],
    ["accent", "card", 4.5],
    ["line", "card", 3],
    ["load", "card", 3],
  ];
  const lowContrast = (theme) => pairs.some(([a, b, min]) => ratio(theme[a], theme[b]) < min);
  function contrast(theme, role) {
    const checks = pairs
      .map(([a, b, min]) => {
        const value = ratio(theme[a], theme[b]);
        return { a, b, value, score: value / min, selected: a === role || b === role };
      })
      .sort((x, y) => x.score - y.score);
    return (
      checks.find((c) => c.selected && c.score < 1) ??
      (checks[0].score < 1 ? checks[0] : checks.find((c) => c.selected))
    );
  }

  // Preserve the hue as far as possible while meeting the contrast target.
  function adjust(color, target, ok) {
    if (ok(color)) return color;
    for (let i = 1; i < 100; i++) {
      const candidate = mix(color, target, i / 100);
      if (ok(candidate)) return candidate;
    }
    return target;
  }
  const darkCard = (t) => lum(t.ink) > lum(t.card);
  const cardForeground = (t) => darkCard(t) ? "#ffffff" : "#000000";
  function repair(t) {
    const end = lum(t.bg) < 0.179 ? "#ffffff" : "#000000";
    t.ink = adjust(t.ink, end, (color) => ratio(color, t.bg) >= 4.5 && ratio(color, t.card) >= 4.5);
    // If we have to move the card, leave room for distinct status colors.
    if (ratio(t.ink, t.card) < 4.5)
      t.card = adjust(t.card, end === "#ffffff" ? "#000000" : "#ffffff", (color) => ratio(t.ink, color) >= 7);
    for (const [key, on, min] of pairs.slice(2)) {
      t[key] = adjust(t[key], cardForeground(t), (color) => ratio(color, t[on]) >= min);
    }
  }

  // Status labels also appear on the selected device's tinted row. On mid-tone
  // cards even black or white can fail against that tint, so reduce it first.
  function surfaces(t) {
    const end = cardForeground(t);
    const readable = (color, bg) => ratio(color, bg) >= 4.5;
    const tint = (color, amount, ...text) => {
      const bg = mix(t.card, color, amount);
      return text.every((value) => readable(value, bg)) ? bg : t.card;
    };
    const soft = tint(t.accent, 0.12, t.ink, t.accent, end);
    const main = tint(t.bg, 0.52, t.ink);
    const muted = adjust(mix(t.card, t.ink, 0.76), t.ink, (color) =>
      [t.card, soft, t.bg, main].every((bg) => readable(color, bg)),
    );
    const status = (light, dark) =>
      adjust(end === "#ffffff" ? dark : light, end, (color) => readable(color, t.card) && readable(color, soft));
    const success = status("#057c56", "#69e3b6");
    const warn = status("#834609", "#ffcf88");
    const danger = status("#ad3448", "#ff95a9");
    // The two background gradients can tint a pixel by up to 10% and 9%.
    // Skip decorations if even this much black or white could obscure the navigation.
    const plain = !readable(t.ink, mix(t.bg, lum(t.ink) > lum(t.bg) ? "#ffffff" : "#000000", 0.2));
    return {
      plain,
      lineLabel: adjust(t.line, end, (color) => readable(color, t.card)),
      loadLabel: adjust(t.load, end, (color) => readable(color, t.card)),
      soft,
      success,
      warn,
      danger,
      main,
      muted,
      warnbg: tint(warn, 0.12, warn),
      successbg: tint(success, 0.12, success),
    };
  }

  const storageKey = "wnc.themes";
  let themes, active;
  function read() {
    let data;
    try {
      data = JSON.parse(localStorage.getItem(storageKey));
    } catch {
      /* Storage may be disabled or damaged. */
    }
    const list = [...presets];
    if (Array.isArray(data?.saved)) {
      for (const t of data.saved) {
        if (
          typeof t?.name !== "string" ||
          !t.name.trim() ||
          t.name.length > 30 ||
          typeof t.id !== "string" ||
          !/^custom-\d+$/.test(t.id) ||
          !keys.every((k) => typeof t[k] === "string" && /^#[a-f0-9]{6}$/i.test(t[k])) ||
          list.some((other) => other.id === t.id || other.name.toLowerCase() === t.name.toLowerCase())
        )
          continue;
        if (lowContrast(t)) repair(t);
        list.push(t);
      }
    }
    return { list, current: list.find((t) => t.id === data?.active) ?? presets[0] };
  }

  function palette(t) {
    return `<span class="theme-trim">${esc(t.name)}</span><span class="theme-fan">${keys
      .map(
        (k) =>
          `<i title="${labels[k]} ${t[k].toUpperCase()}"><svg aria-hidden="true" viewBox="0 0 24 24"><circle cx="12" cy="12" r="12" fill="${t[k]}"/></svg></i>`,
      )
      .join("")}</span>`;
  }
  function apply({ list, current }) {
    themes = list;
    active = current;
    const body = document.body;
    const prism = active.id === "prism";
    body.dataset.palette = prism ? "prism" : darkCard(active) ? "dark" : "light";
    const { plain, ...derived } = surfaces(active);
    body.classList.toggle("plainBackground", !prism && plain);
    for (const key of [...keys, ...Object.keys(derived)]) {
      if (prism) body.style.removeProperty("--" + key);
      else body.style.setProperty("--" + key, derived[key] ?? active[key]);
    }
    body.style.setProperty("--na", foreground(active.accent));
    trigger.innerHTML = `<span class="theme-current">${palette(active)}${down}</span><span class="theme-dismiss">${icon("x")}</span>`;
    trigger.setAttribute("aria-label", tr("Theme, {{name}}", {name:active.name}));
  }

  function storeTheme(t, original) {
    // Merge with the latest collection, including themes saved in another tab.
    const { list } = read();
    if (
      original &&
      !list.some(
        (other) =>
          other.id === original.id && other.name === original.name && keys.every((k) => other[k] === original[k]),
      )
    )
      return tr("This theme changed in another tab. Reopen the theme picker.");
    if (!t.id) {
      let n = 1;
      while (list.some((other) => other.id === "custom-" + n)) n++;
      t = { ...t, id: "custom-" + n };
    }
    if (list.some((other) => other.id !== t.id && other.name.toLowerCase() === t.name.toLowerCase()))
      return tr("This name is already in use.");
    const i = list.findIndex((other) => other.id === t.id);
    if (i < 0) list.push(t);
    else list[i] = t;
    try {
      localStorage.setItem(storageKey, JSON.stringify({ active: t.id, saved: list.slice(presets.length) }));
    } catch {
      return tr("Could not save the theme in this browser.");
    }
    apply({ list, current: t });
    q("#themeStatus").textContent = tr("{{name}} applied", {name:t.name});
  }

  function hide(focus = true) {
    pop.hidden = true;
    trigger.setAttribute("aria-expanded", "false");
    trigger.setAttribute("aria-label", tr("Theme, {{name}}", {name:active.name}));
    if (focus) trigger.focus({ preventScroll: true });
  }

  function renderList() {
    const query = search.value.trim().toLowerCase();
    area.innerHTML =
      [presets, themes.slice(presets.length)]
        .map((group, index) => {
          const matches = group.filter((t) => t.name.toLowerCase().includes(query));
          if (!matches.length) return "";
          const rows = matches.map((t) => {
            const selected = t.id === active.id;
            const edit = index
              ? `<button type="button" class="pointer theme-edit theme-icon" title="${esc(tr("Edit {{name}}", {name:t.name}))}" data-edit="${t.id}">${icon("pencil-line")}</button>`
              : "";
            return `<div class="theme-saved">
          <button type="button" class="pointer theme-option" data-theme-id="${t.id}" title="${esc(t.name)}"
            aria-label="${esc(tr("Apply {{name}}", {name:t.name}))}" aria-pressed="${selected}">
            ${selected ? check : '<span class="theme-check theme-unselected" aria-hidden="true"></span>'}${palette(t)}
          </button>${edit}</div>`;
          });
          return `<div class="theme-head"><h3>${index ? tr("My themes") : tr("Presets")}${search.parentElement.hidden ? "" : `<span>${matches.length}</span>`}</h3></div>
        <div class="theme-list">${rows.join("")}</div>`;
        })
        .join("") || `<div class="theme-empty" role="status">${tr("No matching themes")}</div>`;
    area.scrollTop = 0;
  }
  function choose(restore) {
    apply(read());
    const large = themes.length > 8;
    if (!restore || !large) search.value = "";
    search.parentElement.hidden = !large;
    pop.classList.toggle("large", large);
    renderList();
    pop.hidden = false;
    trigger.setAttribute("aria-expanded", "true");
    trigger.setAttribute("aria-label", tr("Close theme picker"));
    const target = q(restore || "[aria-pressed=true]", pop) || q("[data-new]", pop);
    target.focus({ preventScroll: true });
    target.scrollIntoView({ block: "nearest" });
    pop.scrollIntoView({ block: "nearest" });
  }
  trigger.onclick = () => (pop.hidden ? choose() : hide());
  search.oninput = renderList;
  pop.onclick = (e) => {
    const b = e.target.closest("button");
    if (!b) return;
    if (b.dataset.themeId) {
      const theme = themes.find((t) => t.id === b.dataset.themeId);
      const error = storeTheme(theme, theme);
      hide();
      if (error) q("#notice").textContent = error;
    } else openEditor(themes.find((t) => t.id === b.dataset.edit));
  };
  const outside = (e) => {
    if (!pop.hidden && !pop.contains(e.target) && !trigger.contains(e.target)) hide(false);
  };
  document.addEventListener("pointerdown", outside);
  document.addEventListener("focusin", outside);
  q("#themes").onkeydown = (e) => {
    if (pop.hidden) return;
    if (e.key === "Escape") {
      e.preventDefault();
      hide();
      return;
    }
    const options = all("[data-theme-id]", pop);
    if (e.target === search && e.key === "Enter") {
      e.preventDefault();
      options[0]?.click();
      return;
    }
    const delta = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -1, ArrowDown: 1 }[e.key];
    const pos = options.indexOf(e.target);
    if (
      !delta ||
      !options.length ||
      (pos < 0 && e.target !== trigger && !(e.target === search && e.key === "ArrowDown"))
    )
      return;
    e.preventDefault();
    options[pos < 0 ? 0 : (pos + delta + options.length) % options.length].focus();
  };

  // Each row is one rounded bar, cut by two slanted seams. Every key keeps its own shape and size.
  function keyPath(w, h, i, pad = 0.5) {
    const lean = h * 0.11,
      seam = 1,
      outer = 13,
      inner = 6;
    const L = i ? [lean + seam, -lean + seam] : [0, 0],
      R = i < 2 ? [w + lean - seam, w - lean - seam] : [w, w];
    const pts = [
      [L[0] + pad, pad, i ? inner : outer],
      [R[0] - pad, pad, i < 2 ? inner : outer],
      [R[1] - pad, h - pad, i < 2 ? inner : outer],
      [L[1] + pad, h - pad, i ? inner : outer],
    ];
    const toward = (a, b, r) => {
      const d = Math.hypot(b[0] - a[0], b[1] - a[1]);
      return `${(a[0] + ((b[0] - a[0]) * r) / d).toFixed(2)} ${(a[1] + ((b[1] - a[1]) * r) / d).toFixed(2)}`;
    };
    return (
      pts
        .map((a, n) => {
          const r = Math.max(3, a[2] - pad);
          return `${n ? "L" : "M"}${toward(a, pts[(n + 3) % 4], r)}Q${a[0].toFixed(2)} ${a[1].toFixed(2)} ${toward(a, pts[(n + 1) % 4], r)}`;
        })
        .join("") + "Z"
    );
  }
  function drawKeys() {
    panel.querySelectorAll(".swatch-keys>div").forEach((row) =>
      Array.from(row.children).forEach((b, i) => {
        const w = b.offsetWidth,
          h = b.offsetHeight;
        if (!w) return;
        b.querySelectorAll("path").forEach((p) =>
          p.setAttribute("d", keyPath(w, h, i, p.matches(".swatch-focus") ? 5 : 0.5)),
        );
      }),
    );
  }

  // Example readings keep all six colors visible even without a connected UPS.
  function overview() {
    const battery = "M0 0H180L276 38L396 2H600";
    const load =
      "M" +
      Array.from(
        { length: 121 },
        (_, i) =>
          i * 5 +
          " " +
          (68 - Math.min(1, (120 - i) / 12) * (3.4 * Math.sin(i / 4.1) + 1.7 * Math.sin(i / 1.9))).toFixed(1),
      ).join("L");
    return `<div class="ov-side">
      <div class="ov-logo"><img src="/icon.svg" alt=""><b data-r="ink">NUT Client</b></div>
    <div class="ov-nav"><span class="on" data-r="accent">${icon("layout-dashboard")}<b>${tr("Overview")}</b></span><span data-r="ink">${icon("server")}<b>${tr("Devices")}</b></span><span data-r="ink">${icon("clock")}<b>${tr("History")}</b></span><span data-r="ink">${icon("settings")}<b>${tr("Preferences")}</b></span></div>
    <div class="ov-rules" data-r="card"><b data-r="ink">${tr("Shutdown Rules")}</b><p data-r="ink">${icon("battery-low")}${tr("Battery")}<em>25${percentUnit}</em></p><p data-r="ink">${icon("timer")}${tr("Runtime")}<em>5 min</em></p><span class="ov-btn" data-r="accent">${icon("pencil-line")}${tr("Edit Rules")}</span></div></div>
    <div class="ov-main">
      <div class="ov-title"><span data-r="ink">${tr("Overview")}</span></div>
    <div class="ov-card ov-status" data-r="card">
      <div class="ov-id"><b data-r="ink">office</b><em data-r="accent">${tr("Main UPS")}</em></div>
    <div class="ov-nums">
      <div class="ov-state">${icon("circle-check")}${tr("Online")}</div>
    <div data-r="line"><small><i class="ov-key"></i>${tr("Battery")}</small><strong>98<u>${percentUnit}</u><span class="ov-cell"><i></i></span></strong></div>
    <div data-r="ink"><small>${tr("Runtime")}</small><strong>41<u>&nbsp;min</u></strong></div>
    <div data-r="load"><small><i class="ov-key ld"></i>${tr("Load")}</small><strong>32<u>${percentUnit}</u></strong></div></div></div>
    <div class="ov-card ov-hist" data-r="card">
      <div class="ov-id"><b data-r="ink">${tr("Power History")}</b><span class="ov-tab" data-r="accent">${tr("1 hour")}</span></div>
    <div class="ov-plot"><svg viewBox="0 0 600 100" preserveAspectRatio="none" aria-hidden="true">
      <path class="g" d="M0 0H600M0 50H600M0 100H600"/>
      <path class="area" d="${battery}V100H0Z"/>
      <path class="trace-edge" d="${battery}"/>
      <path class="bat" data-r="line" d="${battery}"/>
      <path class="trace-edge" d="${load}" stroke-dasharray="6 4"/>
      <path class="ld" data-r="load" d="${load}"/>
      <path class="tap" data-r="line" d="${battery}"/>
      <path class="tap" data-r="load" d="${load}"/></svg>${[100, 50, 0].map((v) => `<span class="ov-y" data-r="ink">${formatPercent(v)}</span>`).join("")}</div>
    <div class="ov-x">${["13:30", "13:45", "14:00", "14:15", "14:30"].map((time) => `<span data-r="ink">${time}</span>`).join("")}</div></div></div>`;
  }

  const sliders = () =>
    [
      [tr("Hue"), 359],
      [tr("Saturation"), 100],
      [tr("Lightness"), 100],
    ]
      .map(
        ([n, max], i) =>
          `<label class="theme-slide"><span>${n}</span><input type="range" class="pointer" min="0" max="${max}" data-hsl="${i}"><output></output></label>`,
      )
      .join("");

  function openEditor(original) {
    hide(false);
    const draft = { ...(original ?? blueHour) };
    if (!original) {
      let n = 1;
      while (themes.some((t) => t.name.toLowerCase() === draft.name.toLowerCase()))
        draft.name = blueHour.name + " " + ++n;
    }
    const sources = [{ ...draft }, ...themes.filter((t) => t.id !== draft.id)];
    const sourceList = `<div class="theme-input theme-seed"><span id="theme-start">${tr("Start from")}</span>
  <button data-start class="pointer" type="button" aria-labelledby="theme-start theme-seed-label" aria-expanded="false" aria-controls="theme-bases">
    <span id="theme-seed-label">${palette(draft)}</span>${down}</button>
  <div id="theme-bases" role="group" aria-label="${tr("Starting palettes")}" hidden>
    ${sources.map((t, i) => `<button type="button" class="pointer" title="${esc(t.name)}" data-source="${i}" aria-pressed="${!i}">${check}${palette(t)}</button>`).join("")}
  </div>
 </div>`;
    const roles = Object.entries(labels).map(
      ([key, name]) =>
        `<button type="button" data-role="${key}" aria-label="${name}" class="pointer"><svg class="swatch-base" aria-hidden="true"><path/></svg><span class="swatch-cap"><svg aria-hidden="true"><path/><path class="swatch-focus"/></svg><b>${name}</b></span></button>`,
    );
    const swatches = `<div class="swatch-keys" role="group" aria-label="${tr("Theme colors")}"><div>${roles.slice(0, 3).join("")}</div><div>${roles.slice(3).join("")}</div></div>`;
    const sample = `<div class="ov pointer" data-r="bg" tabindex="0" role="group" aria-label="${tr("Overview preview")}">${overview()}</div>`;
    panel.innerHTML = `<form>
 <div class="theme-row theme-split"><h2 class="theme-title" id="themeHeading" tabindex="-1" autofocus>${original ? tr("Edit theme") : tr("New theme")}</h2><button type="button" class="pointer theme-icon" aria-label="${tr("Close")}" data-close>${icon("x")}</button></div>
 <div class="theme-meta"><label class="theme-input">${tr("Theme name")}<input data-name maxlength="30" name="themeName" value="${esc(draft.name)}" required title="${tr("Enter a name for your theme")}" autocomplete="off"></label>${sourceList}</div>
 <div class="theme-work">${sample}
 <div class="theme-controls">
 ${swatches}
 <div class="theme-tune">
 <div class="theme-read">
 <label class="theme-hex"><span>Hex</span><i class="theme-dot" aria-hidden="true"></i><input data-hex maxlength="7" autocomplete="off" spellcheck="false" required pattern="#?([A-Fa-f0-9]{3}|[A-Fa-f0-9]{6})" title="${tr("Use a three or six digit hex color")}"></label>
 <div class="theme-rating"><i class="theme-aa" aria-hidden="true">Aa</i><b class="theme-ratio"></b><div role="status" data-verdict></div></div>
 </div>
 <div class="theme-sliders">${sliders()}</div></div></div></div>
 <div role="alert" id="themeError"></div><div class="theme-row theme-footer"><button class="pointer" type="button" data-cancel>${tr("Cancel")}</button><button class="pointer primary" type="submit" data-save>${tr("Save and apply")}</button></div></form>`;
    const form = q("form", panel);
    const start = q("[data-start]"),
      list = q("#theme-bases"),
      group = q(".theme-seed");
    const items = Array.from(list.children);
    const toggle = (open, focus = true) => {
      list.hidden = !open;
      start.setAttribute("aria-expanded", open);
      if (focus) (open ? q("[aria-pressed=true]", list) || items[0] : start).focus();
    };
    start.onclick = () => toggle(list.hidden);

    list.onclick = (e) => {
      const choice = e.target.closest("button");
      if (!choice || !input.reportValidity()) return;
      const source = sources[choice.dataset.source];
      for (const key of keys) draft[key] = source[key];
      for (const item of items) item.setAttribute("aria-pressed", item === choice);
      q("#theme-seed-label").innerHTML = palette(source);
      toggle(false);
      pick(role);
    };
    form.onpointerdown = (e) => {
      if (!list.hidden && !group.contains(e.target)) toggle(false, false);
    };
    form.addEventListener("focusin", (e) => {
      if (!list.hidden && !group.contains(e.target)) toggle(false, false);
    });
    form.onkeydown = (e) => {
      if (e.key === "Escape" && !list.hidden) {
        e.preventDefault();
        toggle(false);
        return;
      }
      if (!group.contains(e.target) || !["ArrowUp", "ArrowDown", "Home", "End"].includes(e.key)) return;
      e.preventDefault();
      if (list.hidden) return toggle(true);
      const i = items.indexOf(e.target);
      items[
        e.key === "Home"
          ? 0
          : e.key === "End"
            ? items.length - 1
            : (i + (e.key === "ArrowDown" ? 1 : -1) + items.length) % items.length
      ].focus();
    };

    const preview = q(".ov", panel),
      buttons = all("[data-role]", panel),
      ranges = all("[data-hsl]", panel);
    const input = q("[data-hex]", panel),
      name = q("[data-name]", panel),
      verdict = q("[data-verdict]", panel);
    name.oninput = () => {
      q("#themeError").textContent = "";
    };
    let role, hsl;
    function show(typing = false) {
      for (const k of keys) preview.style.setProperty("--t-" + k, draft[k]);
      preview.style.setProperty("--t-na", foreground(draft.accent));
      const colors = surfaces(draft);
      preview.classList.toggle("plainBackground", colors.plain);
      preview.style.setProperty("--t-ok", colors.success);
      preview.style.setProperty("--t-main", colors.main);
      preview.style.setProperty("--dim", colors.muted);
      preview.style.setProperty("--t-soft", colors.soft);
      for (const b of buttons) {
        const k = b.dataset.role,
          color = draft[k];
        b.setAttribute("aria-pressed", k === role);
        b.title = labels[k] + " " + color.toUpperCase();
        b.style.setProperty("--sw", color);
        b.style.setProperty("--sw-on", foreground(color));
        b.style.setProperty("--side", mix(color, lum(color) < 0.06 ? "#ffffff" : "#000000", 0.3));
      }
      if (!typing) {
        input.value = draft[role];
        input.removeAttribute("aria-invalid");
      }
      input.setAttribute("aria-label", labels[role] + " hex");
      q(".theme-dot", panel).style.background = draft[role];
      const [h, s, l] = hsl;
      const tracks = [
        `linear-gradient(90deg,${[0, 60, 120, 180, 240, 300, 359].map((x) => `hsl(${x} ${Math.max(s, 35)}% ${Math.min(Math.max(l, 42), 72)}%)`)})`,
        `linear-gradient(90deg,hsl(${h} 0% ${l}%),hsl(${h} 100% ${l}%))`,
        `linear-gradient(90deg,#000,hsl(${h} ${s}% 50%),#fff)`,
      ];
      ranges.forEach((range, i) => {
        range.value = hsl[i];
        range.style.setProperty("--track", tracks[i]);
        range.style.setProperty("--now", draft[role]);
        const component = [tr("Hue"), tr("Saturation"), tr("Lightness")][i];
        range.setAttribute("aria-label", labels[role] + " · " + component);
        range.nextElementSibling.textContent = i ? formatPercent(hsl[i]) : hsl[i] + "°";
      });
      q("#themeError").textContent = "";
      const { a, b, value, score, selected } = contrast(draft, role);
      q(".theme-rating", panel).title = tr("{{foreground}} on {{background}}", {foreground:labels[a], background:labels[b]});
      q(".theme-ratio", panel).textContent = (Math.floor(value * 10) / 10).toLocaleString(locale, {minimumFractionDigits:1}) + ":1";
      q(".theme-aa", panel).style.cssText = `background:${draft[b]};color:${draft[a]}`;
      const message = score >= 1 ? tr("Good contrast") : selected ? tr("Low contrast") : tr("{{color}} contrast", {color:labels[a]});
      if (verdict.dataset.message !== message) {
        verdict.dataset.message = message;
        verdict.innerHTML =
          score >= 1
            ? `<span class="theme-note">${icon("circle-check")}${message}</span>`
            : `<span class="theme-note bad">${icon("triangle-exclamation-point")}${message}</span>
       <button type="button" class="pointer theme-fix" aria-label="${tr("Fix contrast")}">${tr("Fix")}</button>`;
      }
    }
    function pick(key) {
      if (role && !input.reportValidity()) return false;
      role = key;
      hsl = toHsl(draft[role]);
      show();
      return true;
    }
    input.oninput = () => {
      const v = cleanHex(input.value);
      input.setAttribute("aria-invalid", !v);
      for (const range of ranges) range.disabled = !v;
      if (v) {
        draft[role] = v;
        hsl = toHsl(v);
        show(true);
      }
    };
    input.onblur = () => {
      if (cleanHex(input.value)) input.value = draft[role];
    };
    ranges.forEach(
      (range, i) =>
        (range.oninput = () => {
          hsl[i] = +range.value;
          draft[role] = fromHsl(hsl);
          show();
        }),
    );
    verdict.tabIndex = -1;
    verdict.onclick = (e) => {
      if (!e.target.closest(".theme-fix") || !input.reportValidity()) return;
      repair(draft);
      pick(role);
      verdict.focus();
    };

    // Highlight every preview region that shares the hovered color.
    const parts = all("[data-r]", panel);
    function highlight(key, at) {
      for (const el of parts) {
        el.classList.toggle("hit", el.dataset.r === key);
        el.classList.toggle("at", el === at);
      }
    }
    for (const button of buttons) {
      button.onclick = () => pick(button.dataset.role);
      button.onmouseenter = () => highlight(button.dataset.role);
      button.onfocus = () => {
        if (button.matches(":focus-visible")) highlight(button.dataset.role);
      };
      button.onmouseleave = button.onblur = () => highlight();
    }
    preview.onclick = (e) => pick(e.target.closest("[data-r]").dataset.r);
    preview.onmouseover = (e) => {
      const part = e.target.closest("[data-r]");
      highlight(part.dataset.r, part);
    };
    preview.onmouseleave = preview.onblur = () => highlight();
    preview.onfocus = () => {
      if (preview.matches(":focus-visible")) highlight(role);
    };
    q(".theme-work", panel).onkeydown = (e) => {
      const onPreview = e.target === preview;
      if (!onPreview && !e.target.matches("[data-role]")) return;
      const step = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: onPreview ? -1 : -3, ArrowDown: onPreview ? 1 : 3 }[
        e.key
      ];
      if (!step) return;
      e.preventDefault();
      const i = (keys.indexOf(onPreview ? role : e.target.dataset.role) + step + keys.length) % keys.length;
      if (!pick(keys[i])) return;
      if (onPreview) highlight(role);
      else buttons[i].focus();
    };

    form.onsubmit = (e) => {
      e.preventDefault();
      if (lowContrast(draft)) {
        q("#themeError").textContent = tr("Improve contrast or select Fix before applying this theme.");
        q(".theme-fix", panel).focus();
        return;
      }
      draft.name = name.value.trim();
      const error = !draft.name ? tr("Enter a name.") : storeTheme(draft, original);
      if (error) {
        q("#themeError").textContent = error;
        name.focus();
      } else panel.close("saved");
    };
    q("[data-close]", panel).onclick = q("[data-cancel]", panel).onclick = () => panel.close("cancel");
    panel.oncancel = (e) => {
      e.preventDefault();
      panel.close("cancel");
    };
    const sizes = new ResizeObserver(drawKeys);
    sizes.observe(q(".swatch-keys", panel));
    panel.onclose = () => {
      if (panel.returnValue === "paused") return;
      panel.onclose = null;
      sizes.disconnect();
      panel.replaceChildren();
      if (panel.returnValue === "cancel") choose(original ? `[data-edit="${original.id}"]` : "[data-new]");
      else if (panel.returnValue === "saved") hide();
    };
    panel.returnValue = "";
    pick("accent");
    panel.showModal();
    drawKeys();
    panel.scrollTop = 0;
  }
  apply(read());
  i18next.on("languageChanged", () => {
    labels = colorLabels();
    apply({list:themes, current:active});
  });
})();
