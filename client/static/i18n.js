// English source strings are the fallback keys. Rust embeds the JSON catalogs
// before this script so the dashboard starts offline, before the login probe.
let locale = "en-US";
try {
  const saved = localStorage.getItem("wnc.language");
  if (Object.hasOwn(catalogs, saved)) locale = saved;
} catch {
  // Storage can be disabled.
}
i18next.init({
  lng: locale,
  fallbackLng: "en-US",
  load: "currentOnly",
  resources: Object.fromEntries(Object.entries(catalogs).map(([key, translation]) => [key, {translation}])),
  initAsync: false,
  keySeparator: false,
  nsSeparator: false,
  // Runtime values go to textContent. The theme editor escapes its own HTML.
  interpolation: {escapeValue:false},
});
function tr(key, values) {
  return i18next.t(key, values);
}

// Record only the original HTML, including hook templates. Never scan again:
// live text can contain UPS names, user input, YAML or server data.
const staticText = [];
function collectText(root) {
  for (const node of root.childNodes) {
    if (node.nodeType === Node.TEXT_NODE) {
      const original = node.data;
      const key = original.trim();
      if (/[a-z]/i.test(key)) staticText.push(() => {
        node.data = original.replace(key, () => tr(key));
      });
    } else if (node.nodeType === Node.ELEMENT_NODE) {
      for (const attr of ["aria-label", "placeholder", "title"]) {
        const key = node.getAttribute(attr);
        if (key) staticText.push(() => node.setAttribute(attr, tr(key)));
      }
      if (node.getAttribute("translate") === "no" || node.tagName === "CODE") continue;
      // Translate the whole instruction while keeping the literal command in its code element.
      const command = node.firstElementChild;
      if (node.tagName === "P" && node.childElementCount === 1 && command.tagName === "CODE") {
        const key = node.textContent.replace(command.textContent, "{{command}}");
        staticText.push(() => {
          const [before, after] = tr(key).split("{{command}}");
          node.replaceChildren(before, command, after);
        });
      } else collectText(node.content ?? node);
    }
  }
}
collectText(document.body);
let measurementNumber, percentUnit;
function localizePage() {
  document.documentElement.lang = locale;
  measurementNumber = new Intl.NumberFormat(locale, {maximumSignificantDigits: 15});
  percentUnit = new Intl.NumberFormat(locale, {style:"percent"}).formatToParts(1)
    .filter(part => part.type !== "integer").map(part => part.value).join("");
  for (const render of staticText) render();
}
localizePage();
i18next.on("languageChanged", localizePage);
function setLanguage(language) {
  locale = language;
  i18next.changeLanguage(locale);
  try {
    localStorage.setItem("wnc.language", locale);
  } catch {
    // Keep the selection for this page only, just like the time zone.
  }
}
function formatPercent(value) {
  return value == null ? "—" : measurementNumber.format(value) + percentUnit;
}

function formatDuration(seconds) {
  if (seconds == null) return "—";
  if (seconds < 60) return measurementNumber.format(seconds) + " " + tr("sec");
  return measurementNumber.format(Math.floor(seconds / 60)) + " min";
}

// Only translate recognized monitor messages. Pass arbitrary diagnostic text
// through verbatim, without treating it as an interpolation template.
function monitorMessage(message) {
  if (!message || locale === "en-US") return message;
  let advice = "";
  for (const prefix of ["Installs and history cleanup paused.", "Manual recovery required.", "Update incomplete ·"]) {
    if (message.startsWith(prefix + " ")) {
      advice += tr(prefix) + " ";
      message = message.slice(prefix.length + 1);
    }
  }
  const version = /^Version ([\d.]+) available$/.exec(message);
  if (version) return advice + tr("Version {{version}} available", {version:version[1]});
  const duplicate = /^Duplicate UPS: (.+)$/.exec(message);
  if (duplicate) return advice + tr("Duplicate UPS: {{source}}", {source:duplicate[1]});
  const invalid = /^Invalid NUT host, port or UPS name for device (\d+)$/.exec(message);
  if (invalid) return advice + tr("Invalid NUT host, port or UPS name for device {{device}}", {device:invalid[1]});
  const credentials = /^Enter a username and password for device (\d+)$/.exec(message);
  if (credentials) return advice + tr("Enter a username and password for device {{device}}", {device:credentials[1]});
  const program = /^Hook (\d+) needs an absolute single-line program path and arguments without NUL characters$/.exec(message);
  if (program) return advice + tr("Hook {{number}} needs an absolute single-line program path and arguments without NUL characters", {number:program[1]});
  const delay = /^Hook (\d+) needs a delay of 0–3600 seconds, or 0 for before_shutdown$/.exec(message);
  if (delay) return advice + tr("Hook {{number}} needs a delay of 0–3600 seconds, or 0 for before_shutdown", {number:delay[1]});
  return advice + (Object.hasOwn(catalogs[locale], message) ? catalogs[locale][message] : message);
}
