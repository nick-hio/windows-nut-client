// Exercise the embedded dashboard with controlled network responses and time.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const read = (file) => readFileSync(new URL("../client/static/" + file, import.meta.url), "utf8");
const languages = [...read("index.html").matchAll(/<option lang="([^"]+)"/g)].map(m => m[1]);
const catalogs = Object.fromEntries(languages.map(language => [
  language, language === "en-US" ? {} : JSON.parse(read("locales/" + language + ".json")),
]));
const localization = read("i18next.min.js") + "\n" + read("i18n.js") + "\n";
const submit = { preventDefault() {} };
const main = { ups: "A", host: "office", port: 3493, authenticate: false };
const dry = { ...main, rules: {}, history: [], generated_at_ms: 0, dry_run: true, action: "idle", state: { power: "online" } };
const config = {
  revision: "a", yaml: "original", config: { nut: main, shutdown: { dry_run: false } },
  status: { ...dry, dry_run: false, action: "idle", state: { power: "unknown" } },
};

function dashboard(passwordless = false, confirm, hostname = "localhost", local = new Map()) {
  const ui = {};
  for (const [tag, id] of read("index.html").matchAll(/<[^>]*\bid="([^"]+)"[^>]*>/g)) {
    ui[id] = {
      style: { setProperty(key, value) { this[key] = value; }, removeProperty(key) { delete this[key]; } },
      focus() {}, classList: { toggle() {} }, add(option) { this.firstOption ??= option; }, open: false, value: "",
      setAttribute(key,value) { this[key] = value; },
      removeAttribute(key) { delete this[key]; },
      required: tag.includes("required"), disabled: false, hidden: tag.includes("hidden"),
      showModal() { this.open = true; },
      close() { this.open = false; },
      get rows() { return this.children; },
      children: [], replaceChildren() { this.children = []; }, append(...nodes) { this.children.push(...nodes); }, reportValidity() { return true; },
      get valueAsNumber() { return Number(this.value); },
    };
  }
  ui.warningDialog.showModal = () => {
    ui.warningDialog.open = true;
    if (confirm) (confirm(ui.warningText.textContent) ? ui.warningAccept : ui.warningCancel).onclick();
  };
  ui.warningDialog.close = value => {
    ui.warningDialog.open = false;
    ui.warningDialog.returnValue = value;
    ui.warningDialog.onclose?.();
  };
  for (const [,id,body] of read("index.html").matchAll(/<form[^>]*id="([^"]+)"[^>]*>([\s\S]*?)<\/form>/g)) {
    ui[id].elements = Array.from(body.matchAll(/id="([^"]+)"/g), m => ui[m[1]]);
  }
  const info = {
    top: 80,
    getBoundingClientRect() { return { left: 200, top: this.top, bottom: this.top + 20, width: 20 }; },
    getAttribute() { return "Help"; },
    matches() { return this.focused; },
  };
  Object.assign(ui.help, {
    matches() { return this.open; },
    offsetWidth: 200, offsetHeight: 60,
    showPopover() { this.open = true; },
    hidePopover() { this.open = false; },
  });
  let poll, tick, now = 0;
  const restart = { marker: "", reloads: 0, logins: 0, logouts: 0 };
  const storage = new Map();
  const replies = [], writes = [], reads = [], document = {};
  const history = runInNewContext(localization + read("history.js") + "\n" + read("app.js") + "\n;() => lastStatus.history", {
    catalogs, localStorage: {getItem:k => local.get(k), setItem:(k,v) => local.set(k,v)},
    location: {hostname, reload() { restart.reloads++; }},
    sessionStorage: {getItem: k => storage.get(k), setItem: (k,v) => storage.set(k,v), removeItem: k => storage.delete(k)},
    window: { scrollTo() {} }, innerHeight: 400, innerWidth: 900, structuredClone,
    document: Object.assign(document, {
      documentElement: {}, body: {childNodes: []},
      querySelectorAll(selector) {
        return [info];
      },
      querySelector() { return this.hovered; },
      getElementById: (id) => ui[id],
      createElement: () => ({
        add(option) { (this.options ??= []).push(option); }, replaceChildren() { this.options = []; },
        setAttribute(key, value) { this[key] = value; }, focus() {},
        get children() { return this.cells; },
        append(...nodes) { this.input = nodes[0]; this.lastElementChild = nodes.at(-1); this.cells = nodes; },
        prepend(input) { this.input = input; },
        get valueAsNumber() { return Number(this.value); },
      }),
    }),
    Option: function (text) { this.text = text; },
    AbortSignal,
    performance: { now: () => now },
    Date: class extends Date { static now() { return now; } },
    setTimeout(fn, delay) { poll = fn; restart.delay = delay; },
    clearTimeout() { poll = undefined; },
    setInterval(fn) { tick = fn; },
    clearInterval() { tick = undefined; },
    async fetch(path, options) {
      if (path === "/api/logout") {
        assert.equal(options.headers.Authorization, "Bearer test");
        restart.logouts++;
        now += restart.logoutDelay ?? 0;
        return {ok:true, json: () => ({})};
      }
      if (path === "/api/login" || path === "/api/login?state") {
        if (options.body) restart.logins++;
        if (restart.offline) throw Error("Offline");
        if (options.body) return {ok:true, json: () => ({token:"test"})};
        assert.equal(path, "/api/login?state");
        assert.equal(options.headers?.Authorization, undefined);
        return {ok:true, json: () => restart.marker === null ? passwordless : {passwordless, marker:restart.marker, updated_to:restart.updatedTo}};
      }
      if (options.body) writes.push(JSON.parse(options.body));
      else reads.push(path);
      const data = await replies.shift();
      if (!data) throw Error("Disconnected");
      if (data instanceof Error) return {ok:false, text:() => data.message};
      return { ok: true, json: () => data };
    },
  });
  return {
    ui, replies, writes, reads, document, history, info, restart, storage,
    async openYaml() {
      await ui.editPrimary.onclick();
      ui.connectioncancel.onclick();
      await ui.editYaml.onclick();
      ui.yaml.value += "\n# change";
      ui.rawForm.oninput();
    },
    login(data = dry) {
      ui.token.value = "test";
      replies.push(data);
      return ui.login.onsubmit(submit);
    },
    poll: () => poll(),
    advance(ms) { now += ms; tick?.(); },
  };
}

test("install waits for login readiness, reloads once and never replays credentials", async () => {
  const app = dashboard(false, () => true);
  const updates = {current:"0.2.1", supported:true, latest:"0.2.2", time_zone:"Eastern Daylight Time (UTC-04:00)"};
  await app.login({...dry, updates});
  assert.equal(app.ui.token.value, "");
  assert.equal(app.ui.monitorClock.textContent, "Eastern Daylight Time (UTC-04:00)");
  const running = {...updates, busy:true, installing:true};
  app.replies.push(running, {...dry, updates:running});
  await app.ui.installUpdate.onclick();
  assert.deepEqual(app.writes, [{install:true}]);
  assert.equal(app.ui.updateToast.hidden, false);
  app.restart.offline = true;
  await app.poll();
  assert.equal(app.ui.updateToast.hidden, true);
  assert.equal(app.ui.login.hidden, true);
  assert.match(app.ui.restartMessage.textContent, /restart/);
  app.restart.offline = false;
  app.restart.marker = "installing";
  await app.poll();
  assert.equal(app.restart.reloads, 0);
  app.restart.marker = "123";
  await app.poll();
  assert.equal(app.restart.reloads, 1);
  assert.equal(JSON.parse(app.storage.get("wnc.restarted")).until, 90000);
  assert.equal(app.restart.logins, 1);
});

test("a fast scheduled restart reloads, an expired session on the same monitor does not", async () => {
  for (const marker of ["123", "456"]) {
    const app = dashboard();
    await app.login({...dry, updates:{current:"0.2.1", update_id:"123"}});
    app.restart.marker = marker;
    await app.poll();
    assert.equal(app.restart.reloads, marker === "456" ? 1 : 0);
    assert.equal(app.ui.login.hidden, marker !== "123");
  }
});

test("scheduled handoff between polls keeps probing through multiple offline attempts", async () => {
  const app = dashboard();
  await app.login({...dry, updates:{current:"0.2.1", supported:true}});
  app.restart.offline = true;
  for (let i = 0; i < 5; i++) {
    await app.poll();
    assert.equal(app.ui.login.hidden, true);
    app.advance(1500);
  }
  app.restart.offline = false;
  app.restart.marker = "new";
  await app.poll();
  assert.equal(app.restart.reloads, 1);
});

test("a dropped poll while preparing cannot be mistaken for a completed restart", async () => {
  for (const marker of ["", "previous"]) {
    const app = dashboard();
    await app.login({...dry, updates:{installing:true, update_id:marker || null}});
    app.restart.marker = marker;
    await app.poll();
    assert.equal(app.restart.reloads, 0);
    assert.equal(app.ui.login.hidden, false);
    assert.equal(app.storage.size, 0);
  }
});

test("a sign-in screen sees a later handoff even after a dropped preparation poll", async () => {
  const app = dashboard();
  await app.login({...dry, updates:{installing:true}});
  await app.poll();
  assert.equal(app.ui.login.hidden, false);
  assert.equal(app.restart.reloads, 0);
  app.restart.marker = "replacement";
  await app.poll();
  assert.equal(app.restart.reloads, 1);
});

test("a scheduled update while signed out refreshes old assets, including a sign-in race", async () => {
  for (const signIn of [false, true]) {
    const app = dashboard();
    app.restart.marker = "old";
    await new Promise(resolve => setImmediate(resolve));
    app.restart.marker = "new";
    if (signIn) await app.login({...dry, updates:{update_id:"new"}});
    else await app.poll();
    assert.equal(app.restart.reloads, 1);
    assert.equal(app.restart.logouts, signIn ? 1 : 0);
    assert.equal(app.ui.dashboard.hidden, true);
  }
});

test("a reachable passwordless dashboard automatically recovers from one dropped status", async () => {
  const app = dashboard(true);
  const data = {...dry, updates:{current:"0.2.1", installing:true}};
  app.replies.push(data);
  await new Promise(resolve => setImmediate(resolve));
  app.replies.push(null, data);
  await app.poll();
  assert.equal(app.ui.dashboard.hidden, false);
  assert.equal(app.ui.reconnect.hidden, true);
  assert.equal(app.restart.logins, 2);
  assert.equal(app.ui.updateToast.hidden, false);
  app.restart.marker = "new";
  await app.poll();
  assert.equal(app.restart.reloads, 1);
});

test("legacy boolean login responses cannot cause repeated reloads on sign-in", async () => {
  for (const passwordless of [true, false]) {
    for (const returning of [true, false]) {
      const app = dashboard(passwordless);
      app.restart.marker = null;
      if (returning) app.storage.set("wnc.restarted", JSON.stringify({until:90000, marker:"same"}));
      const data = {...dry, updates:{supported:true, update_id:"same"}};
      if (passwordless) app.replies.push(data);
      await new Promise(resolve => setImmediate(resolve));
      if (!passwordless) await app.login(data);
      assert.equal(app.restart.reloads, 0);
      assert.equal(app.ui.dashboard.hidden, false);
      assert.equal(app.storage.size, 0);
      app.replies.push(null);
      const next = {...dry, updates:{supported:true, update_id:"next"}};
      if (passwordless) app.replies.push(next);
      await app.poll();
      if (!passwordless) await app.login(next);
      assert.equal(app.restart.reloads, 1);
    }
  }
});

test("passwordless sign-in detects an update between the login probe and first status", async () => {
  const app = dashboard(true);
  app.restart.marker = "old";
  app.replies.push({...dry, updates:{supported:true, update_id:"old"}});
  await new Promise(resolve => setImmediate(resolve));
  app.replies.push(null, {...dry, updates:{update_id:"new"}});
  await app.poll();
  assert.equal(app.restart.logouts, 2);
  assert.equal(app.restart.reloads, 1);
  assert.equal(app.ui.dashboard.hidden, true);
});

test("failed first statuses release sessions instead of consuming all 16 slots", async () => {
  const app = dashboard(true);
  app.replies.push({...dry, updates:{supported:true}});
  await new Promise(resolve => setImmediate(resolve));
  for (let i = 0; i < 18; i++) {
    app.advance(1500);
    await app.poll();
  }
  assert.equal(app.restart.logins, 19);
  assert.equal(app.restart.logouts, app.restart.logins);
  app.replies.push(dry);
  await app.poll();
  assert.equal(app.ui.dashboard.hidden, false);
  assert.equal(app.restart.logins - app.restart.logouts, 1);
});

test("a delayed logout cannot renew a handoff deadline during sign-in", async () => {
  const app = dashboard();
  await app.login({...dry, updates:{installing:true, update_id:"old"}});
  app.restart.marker = "old";
  await app.poll();
  app.advance(89000);
  app.restart.logoutDelay = 2000;
  await app.login({...dry, updates:{update_id:"replacement"}});
  assert.equal(JSON.parse(app.storage.get("wnc.restarted")).until, 90000);
});

test("a failed passwordless sign-in resumes probing within the original restart deadline", async () => {
  for (const timedOut of [false, true]) {
    const app = dashboard(true);
    app.replies.push({...dry, updates:{supported:true}});
    await new Promise(resolve => setImmediate(resolve));
    app.replies.push(null, null);
    await app.poll();
    assert.equal(app.ui.retry.hidden, true);
    app.advance(timedOut ? 91000 : 1500);
    if (!timedOut) app.restart.marker = "replacement";
    await app.poll();
    assert.equal(app.restart.reloads, timedOut ? 0 : 1);
    if (timedOut) assert.equal(app.ui.retry.hidden, false);
  }
});

test("a tab opened at sign-in can identify a new build after the update process exits", async () => {
  for (const next of ["original", "replacement", "original:restore"]) {
    const app = dashboard();
    app.restart.marker = "original:install";
    await new Promise(resolve => setImmediate(resolve));
    app.restart.marker = next;
    await app.poll();
    assert.equal(app.restart.reloads, next === "original" ? 0 : 1);
  }
});

test("returning to sign-in during a handoff preserves the original retry deadline", async () => {
  const app = dashboard();
  await app.login({...dry, updates:{installing:true}});
  app.restart.offline = true;
  await app.poll();
  app.advance(60000);
  app.restart.offline = false;
  await app.poll();
  app.advance(1500);
  app.restart.marker = "replacement";
  await app.poll();
  assert.equal(JSON.parse(app.storage.get("wnc.restarted")).until, 90000);
});

test("install confirmation asks for a new sign-in only when a password is set", async () => {
  for (const passwordless of [true, false]) {
    let prompt;
    const app = dashboard(passwordless, text => { prompt = text; return false; });
    if (passwordless) {
      app.replies.push(dry);
      await new Promise(resolve => setImmediate(resolve));
    } else await app.login();
    await app.ui.installUpdate.onclick();
    assert.equal(prompt.includes("sign in again"), !passwordless);
  }
});

test("a different monitor responding after a reload gap refreshes the assets again", async () => {
  const app = dashboard(true);
  app.storage.set("wnc.restarted", JSON.stringify({until:90000, marker:"candidate:install"}));
  app.replies.push(null);
  app.restart.marker = "candidate:install";
  await new Promise(resolve => setImmediate(resolve));
  app.advance(1500);
  app.restart.marker = "original:restore";
  await app.poll();
  assert.equal(app.restart.reloads, 1);
  assert.deepEqual(JSON.parse(app.storage.get("wnc.restarted")), {until:90000, marker:"original:restore"});
  assert.equal(app.ui.dashboard.hidden, true);
});

test("a post-reload failure retains the notice and the remaining retry window", async () => {
  for (const timeout of [false, true]) {
    const app = dashboard(true);
    app.storage.set("wnc.restarted", JSON.stringify({until:3000, marker:""}));
    app.replies.push(null);
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(app.restart.delay, 1500);
    assert.equal(JSON.parse(app.storage.get("wnc.restarted")).until, 3000);
    if (timeout) {
      app.advance(3100);
      app.restart.offline = true;
      await app.poll();
      assert.equal(app.ui.retry.hidden, false);
      app.restart.offline = false;
    }
    app.replies.push({...dry, updates:{current:"0.2.2"}});
    if (timeout) await app.ui.retry.onclick();
    else await app.poll();
    assert.equal(app.ui.dashboard.hidden, false);
    assert.equal(app.storage.size, 0);
    assert.match(app.ui.updateToast.textContent, /reconnected/);
  }
});

test("opening during handoff waits for the new monitor before automatic sign-in", async () => {
  const app = dashboard(true);
  app.restart.marker = "installing";
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(app.restart.logins, 0);
  assert.equal(app.restart.delay, 1500);
  app.restart.marker = "new";
  await app.poll();
  assert.equal(app.restart.reloads, 1);
});

test("a signed-out tab returns to normal polling after the restart window", async () => {
  const app = dashboard();
  await app.login({...dry, updates:{installing:true}});
  await app.poll();
  assert.equal(app.restart.delay, 1500);
  app.advance(120000);
  app.restart.offline = true;
  await app.poll();
  assert.equal(app.restart.delay, 30000);
});

test("a changed version triggers reload even after a reboot clears the update marker", async () => {
  const app = dashboard();
  await app.login({...dry, updates:{current:"0.2.1", supported:true}});
  await app.poll();
  await app.login({...dry, updates:{current:"0.2.2", supported:true}});
  assert.equal(app.restart.reloads, 1);
});

test("passwordless dashboards get a notice after automatic reconnect", async () => {
  const app = dashboard(true);
  app.storage.set("wnc.restarted", JSON.stringify({until:90000, marker:""}));
  app.replies.push({...dry, updates:{current:"0.2.2"}});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(app.ui.updateToast.hidden, false);
  assert.match(app.ui.updateToast.textContent, /reconnected/);
  app.replies.push({...dry, updates:{current:"0.2.2"}});
  await app.poll();
  assert.equal(app.ui.updateToast.hidden, false);
});

test("an update timeout offers retry and unsaved rules can survive a restart", async () => {
  const app = dashboard(false, () => false);
  await app.login({...dry, updates:{current:"0.2.1", installing:true}});
  app.replies.push(config);
  await app.ui.rules.onclick();
  app.ui.force.value = "force";
  app.ui.editorForm.onchange();
  app.restart.offline = true;
  await app.poll();
  app.advance(91000);
  await app.poll();
  assert.equal(app.ui.retry.hidden, false);
  app.restart.offline = false;
  app.restart.marker = "123";
  await app.ui.retry.onclick();
  assert.equal(app.restart.reloads, 0);
  await app.ui.retry.onclick();
  await app.login();
  assert.equal(app.ui.editor.open, true);
  assert.equal(app.ui.force.value, "force");
});

test("the restart notice is separate from login errors and clears after sign-in", async () => {
  const app = dashboard();
  app.restart.updatedTo = "0.2.321";
  app.storage.set("wnc.restarted", JSON.stringify({until:90000, marker:""}));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(app.ui.loginUpdate.textContent, "WNC has updated to 0.2.321.");
  assert.equal(app.ui.loginUpdate.hidden, false);
  assert.equal(app.storage.size, 0);
  await app.login();
  assert.equal(app.ui.loginUpdate.hidden, true);
});

test("a rollback does not announce a successful update", async () => {
  const app = dashboard();
  app.storage.set("wnc.restarted", JSON.stringify({until:90000, marker:""}));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(app.ui.loginUpdate.textContent, "WNC restarted. Please sign in again.");
});

test("app closure is an explicit choice and preserves the force setting", async () => {
  for (const force of [true, false]) {
    const app = dashboard();
    await app.login();
    app.replies.push({...config, config:{nut:main, shutdown:{force, dry_run:true}}}, config, dry);
    await app.ui.rules.onclick();
    assert.equal(app.ui.force.value, force ? "force" : "normal");
    app.ui.force.value = force ? "normal" : "force";
    app.ui.force.onchange();
    assert.match(app.ui.forceHint.textContent, force ? /block shutdown/ : /Unsaved work/);
    await app.ui.editorForm.onsubmit(submit);
    assert.equal(app.writes[0].config.shutdown.force, !force);
  }
});

test("the update status follows checks and shows the latest detected version", async () => {
  const app = dashboard();
  const updates = {current:"0.2.300", supported:true, message:"Up to date"};
  await app.login({...dry, updates});
  assert.equal(app.ui.updateMessage.textContent, "Up to date");
  for (const message of ["Version 0.2.301 available", "Checking for updates…"]) {
    app.replies.push({...dry, updates:{...updates, latest:"0.2.301", message}});
    await app.poll();
    assert.equal(app.ui.version.textContent, "Version 0.2.300");
    assert.equal(app.ui.updateMessage.textContent, message);
  }
});

test("recovery stays visible through update checks and prevents installs", async () => {
  const { ui, login, replies, poll } = dashboard();
  const updates = { current: "0.2.3", supported: true, install_paused: true, busy: true, message: "Installs and history cleanup paused. Manual recovery required." };
  await login({ ...dry, updates });
  assert.equal(ui.available.hidden, false);
  assert.match(ui.available.textContent, /paused/);
  assert.match(ui.updateMessage.textContent, /history cleanup paused/);
  assert.match(ui.updateMessage.textContent, /Manual recovery/);
  assert.equal(ui.keepVersion.hidden, true);
  assert.equal(ui.recoveryGuide.hidden, false);
  const latest = { ...updates, busy: false, latest: "0.2.4", message: "Version 0.2.4 available" };
  replies.push({ ...dry, updates: latest });
  await poll();
  assert.equal(ui.checkUpdates.disabled, false);
  assert.equal(ui.installUpdate.hidden, true);
  assert.match(ui.updateMessage.textContent, /0.2.4/);
  replies.push({ ...dry, updates: { ...latest, install_paused: false } });
  await poll();
  assert.equal(ui.installUpdate.hidden, false);
  assert.doesNotMatch(ui.available.textContent, /paused/);
});

test("keeping a recovered version requires confirmation of cleanup and automatic installs", async () => {
  let accept = false;
  const app = dashboard(false, () => accept);
  const updates = { current: "0.2.3", supported: true, install_paused: true, can_resume: true,
    message: "Installs and history cleanup paused. Reload to show recovery controls.",
    recovery_message: "Installs and history cleanup paused." };
  await app.login({ ...dry, updates });
  app.replies.push({ ...config, config: { ...config.config, history_days: 10, updates: {enabled:true} } });
  await app.ui.available.onclick();
  assert.equal(app.ui.keepVersion.hidden, false);
  assert.equal(app.ui.updateMessage.textContent, updates.recovery_message);
  await app.ui.keepVersion.onclick();
  assert.equal(app.writes.length, 0);
  assert.match(app.ui.warningText.textContent, /10 days/);
  assert.match(app.ui.warningText.textContent, /automatic installs/i);
  accept = true;
  app.replies.push({ ...updates, install_paused: false });
  await app.ui.keepVersion.onclick();
  assert.deepEqual(app.writes, [{ version: "0.2.3", revision: "a" }]);
  assert.equal(app.ui.keepVersion.hidden, true);
});

test("a delayed update cannot restore dry run after a live save", async () => {
  const app = dashboard();
  await app.login();
  let release;
  app.replies.push(new Promise((resolve) => { release = resolve; }));
  const old = app.poll();
  app.replies.push(config, config, { ...dry, dry_run: false });
  await app.openYaml();
  await app.ui.rawForm.onsubmit(submit);
  release(dry);
  await old;
  assert.equal(app.ui.mode.textContent, "Live");
});

test("disconnect ignores delayed editor loads and preserves an open draft", async () => {
  const app = dashboard();
  await app.login();
  let release;
  app.replies.push(new Promise((resolve) => { release = resolve; }));
  const load = app.ui.editPrimary.onclick();
  await app.poll();
  release(config);
  await load;
  assert.equal(app.ui.device.hidden, true);
  await app.login();
  app.replies.push(config);
  await app.openYaml();
  app.ui.yaml.value = "draft";
  await app.poll();
  assert.equal(app.ui.raw.open, false);
  await app.login();
  assert.equal(app.ui.raw.open, true);
  assert.equal(app.ui.yaml.value, "draft");
});

test("the countdown advances between polls and waits for confirmation", async () => {
  const app = dashboard();
  await app.login({ ...dry, action: "pending", remaining_seconds: 8 });
  app.advance(7500);
  assert.equal(app.ui.action.textContent, "Pending · 1s");
  app.ui.timezone.onchange();
  app.advance(500);
  assert.equal(app.ui.action.textContent, "Awaiting next poll");
});

test("countdown excludes server processing but includes time in transit", async () => {
  const app = dashboard();
  let reply;
  const login = app.login(new Promise((resolve) => { reply = resolve; }));
  await new Promise((resolve) => setImmediate(resolve)); // Password exchange precedes the status request.
  app.advance(6000);
  reply({ ...dry, action: "pending", remaining_seconds: 8, generated_at_ms: 5000 });
  await login;
  assert.equal(app.ui.action.textContent, "Pending · 7s");
  app.advance(7000);
  assert.equal(app.ui.action.textContent, "Awaiting next poll");
});

test("a save completed during disconnect retires the saved draft", async () => {
  for (const reconnectFirst of [false, true]) {
    const app = dashboard();
    await app.login();
    app.replies.push(config);
    await app.openYaml();
    let release;
    app.replies.push(new Promise((resolve) => { release = resolve; }));
    const save = app.ui.rawForm.onsubmit(submit);
    await app.poll();
    const live = { ...dry, dry_run: false };
    if (reconnectFirst) {
      await app.login();
      app.replies.push(live);
    }
    release(config);
    await save;
    if (!reconnectFirst) await app.login(live);
    assert.equal(app.ui.raw.open, false);
    assert.equal(app.ui.mode.textContent, "Live");
  }
});

test("rule editing keeps disabled limits null and enforces the contact-loss minimum", async () => {
  const app = dashboard();
  await app.login();
  const settings = { ...config, config: { nut: main, poll_seconds: 5, shutdown: {
    dry_run: true, force: false, battery_below: 20, delay_seconds: 30,
  } } };
  app.replies.push(settings, config, dry);
  await app.ui.rules.onclick();
  const inputs = app.ui;
  assert.equal(inputs.contact_loss_seconds.min, 10);
  assert.equal(inputs.delay_seconds.required, true);
  inputs.battery_below.value = "24";
  await app.ui.editorForm.onsubmit(submit);
  assert.equal(app.writes[0].config.shutdown.battery_below, 24);
  assert.equal(app.writes[0].config.shutdown.contact_loss_seconds, null);
  assert.equal(app.writes[0].config.shutdown.force, false);
});

test("a save during reauthentication invalidates the pre-save login status", async () => {
  const app = dashboard();
  await app.login();
  app.replies.push(config);
  await app.openYaml();
  let completeSave, completeLogin;
  app.replies.push(new Promise((resolve) => { completeSave = resolve; }));
  const save = app.ui.rawForm.onsubmit(submit);
  await app.poll();
  const login = app.login(new Promise((resolve) => { completeLogin = resolve; }));
  app.replies.push({ ...dry, dry_run: false });
  completeSave(config);
  await save;
  assert.equal(app.ui.dashboard.hidden, true);
  completeLogin(dry);
  await login;
  assert.equal(app.ui.dashboard.hidden, false);
  assert.equal(app.ui.raw.open, false);
  assert.equal(app.ui.mode.textContent, "Live");
});

test("missing telemetry distinguishes a retained countdown from contact loss", async () => {
  const app = dashboard();
  const missing = { ...dry, state: { power: "unknown" } };
  await app.login({ ...missing, action: "awaiting_metric" });
  assert.equal(app.ui.action.textContent, "Awaiting UPS reading");
  app.replies.push({ ...missing, action: "pending", remaining_seconds: 15 });
  await app.poll();
  assert.equal(app.ui.action.textContent, "Contact loss · 15s");
});

test("a confirmed save replaces stale mode before the reconnect refresh returns", async () => {
  const app = dashboard();
  await app.login();
  app.replies.push(config);
  await app.openYaml();
  let commit, respond;
  app.replies.push(new Promise((resolve) => { commit = resolve; }));
  const save = app.ui.rawForm.onsubmit(submit);
  await app.poll();
  await app.login();
  app.replies.push(new Promise((resolve) => { respond = resolve; }));
  commit(config);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(app.ui.raw.open, false);
  assert.equal(app.ui.mode.textContent, "Live");
  assert.equal(app.ui.power.textContent, "Unknown");
  respond({ ...dry, dry_run: false });
  await save;
  assert.equal(app.ui.power.textContent, "Online");
});

test("a failed save stays visible on its draft across sign-in", async () => {
  for (const reconnectFirst of [true, false]) {
    const app = dashboard();
    await app.login();
    app.replies.push(config);
    await app.openYaml();
    app.ui.yaml.value = "draft";
    let fail;
    app.replies.push(new Promise((_, reject) => { fail = reject; }));
    const save = app.ui.rawForm.onsubmit(submit);
    await app.poll();
    if (reconnectFirst) await app.login();
    fail(new Error("Save failed"));
    await save;
    if (!reconnectFirst) await app.login();
    assert.equal(app.ui.raw.open, true);
    assert.equal(app.ui.yaml.value, "draft");
    assert.equal(app.ui.rawProblem.textContent, "Save failed");
    assert.equal(app.ui.rawsave.disabled, false);
  }
});

test("saving blocks dismissal and duplicate submissions until the request settles", async () => {
  for (const success of [true, false]) {
    const app = dashboard();
    const { raw: editor, rawForm: edit, rawsave: save, rawcancel: cancel, rawClose: close, rawProblem: problem } = app.ui;
    await app.login();
    app.replies.push(config);
    await app.openYaml();
    let finish;
    app.replies.push(new Promise((resolve) => { finish = resolve; }));
    const pending = edit.onsubmit(submit);
    for (const button of [save, cancel, close]) assert.equal(button.disabled, true);
    const escape = new Event("cancel", { cancelable: true });
    editor.oncancel(escape);
    assert.equal(escape.defaultPrevented, true);
    await edit.onsubmit(submit);
    assert.equal(app.writes.length, 1);
    assert.equal(editor.open, true);

    if (success) app.replies.push(dry);
    finish(success ? config : null);
    await pending;
    for (const button of [save, cancel, close]) assert.equal(button.disabled, false);
    assert.equal(editor.open, !success);
    if (!success) {
      assert.equal(problem.textContent, "Disconnected");
      const retryEscape = new Event("cancel", { cancelable: true });
      editor.oncancel(retryEscape);
      assert.equal(retryEscape.defaultPrevented, true);
      assert.equal(editor.open, false);
    }
  }
});

test("preferences preserve shutdown rules and reopen with the saved values", async () => {
  const app = dashboard();
  await app.login();
  const doc = { ...structuredClone(config), desktop: true };
  Object.assign(doc.config, { keep_running_on_close: true, power_api_enabled: true });
  app.replies.push(doc, doc, dry);
  await app.ui.preferences.onclick();
  assert.equal(app.ui.keep_running_on_closeRow, undefined);
  for (const input of [app.ui.power_api_enabled]) {
    assert.equal(input.checked, true);
    input.checked = false;
  }
  await app.ui.prefsForm.onsubmit(submit);
  assert.deepEqual(app.writes[0], { revision: "a", config: {
    ...config.config, keep_running_on_close: true, power_api_enabled: false,
  } });
  app.replies.push({ ...app.writes[0], desktop: true });
  await app.ui.preferences.onclick();
  for (const input of [app.ui.power_api_enabled]) assert.equal(input.checked, false);
});

test("a service only offers preferences that apply without a desktop", async () => {
  const app = dashboard();
  await app.login();
  app.replies.push({ ...config, desktop: false });
  await app.ui.preferences.onclick();
  assert.equal(app.ui.keep_running_on_closeRow, undefined);
  assert.equal(app.ui.power_api_enabledRow.hidden, false);
});

test("a YAML preference save shows the continuing countdown before the next poll", async () => {
  const app = dashboard();
  const status = { ...dry, action: "pending", remaining_seconds: 12, state: { power: "on_battery" } };
  await app.login(status);
  let finish;
  app.replies.push(config, { ...config, status: { ...status, remaining_seconds: 9 } },
    new Promise((resolve) => { finish = resolve; }));
  await app.openYaml();
  app.ui.yaml.value = "power_api_enabled: false";
  const save = app.ui.rawForm.onsubmit(submit);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(app.ui.power.textContent, "On battery");
  assert.equal(app.ui.action.textContent, "Pending · 9s");
  app.advance(1000);
  assert.equal(app.ui.action.textContent, "Pending · 8s");
  finish(dry);
  await save;
});

test("connection test uses the draft, ignores obsolete results and cancel restores saved fields", async () => {
  const app = dashboard();
  const { ui } = app;
  const nut = { host: "saved", port: 3493, ups: "ups", authenticate: false };
  await app.login({...dry, ...nut});
  app.replies.push({ ...config, config: { ...config.config, nut, poll_seconds: 5 } });
  await ui.editPrimary.onclick();
  ui.host.value = "candidate";
  ui.port.value = "3494";
  assert.equal(ui.secondary.disabled, true);
  ui.authenticate.checked = true;
  ui.authenticate.onchange();
  assert.equal(ui.secondary.disabled, false);
  let complete;
  app.replies.push(new Promise(resolve => { complete = resolve; }));
  const test = ui.test.onclick();
  assert.deepEqual(app.writes[0].config.nut, { ...nut, host: "candidate", port: 3494, authenticate: true, secondary: false });
  ui.host.value = "other";
  ui.connectionForm.oninput();
  complete({ connected: true });
  await test;
  assert.equal(ui.result.textContent, "");
  ui.secondary.checked = true;
  ui.authenticate.checked = false;
  ui.authenticate.onchange();
  assert.equal(ui.secondary.disabled, true);
  assert.equal(ui.secondary.checked, false);
  ui.connectioncancel.onclick();
  assert.equal(ui.host.value, "saved");
  assert.equal(ui.authenticate.checked, false);
});

test("rule units preserve exact seconds and convert whole minutes", async () => {
  const app = dashboard();
  await app.login();
  const shutdown = { runtime_below_seconds: 301, on_battery_seconds: 120, delay_seconds: 7 };
  app.replies.push({ ...config, config: { nut: main, poll_seconds: 5, shutdown } }, config, dry);
  await app.ui.rules.onclick();
  assert.equal(app.ui.runtime_below_secondsUnit.value, "sec");
  assert.equal(app.ui.on_battery_seconds.value, 2);
  app.ui.on_battery_seconds.value = "3";
  await app.ui.editorForm.onsubmit(submit);
  assert.equal(app.writes[0].config.shutdown.runtime_below_seconds, 301);
  assert.equal(app.writes[0].config.shutdown.on_battery_seconds, 180);
});

test("history marks confirmed intervals without inferring restoration from gaps or missing data", () => {
  const window = runInNewContext(read("history.js") + "\nhistoryWindow");
  const samples = ["online","on_battery","low_battery","online","on_battery","unknown","online",
    "on_battery","online","on_battery"].map((power,at) => ({power,at,gap:at === 8}));
  const { events, intervals, points } = window(samples, 2, 11, "on_battery");
  assert.equal(events.filter(e => e.restored).length, 1);
  const afterGap = events.find(e => e.at === 8);
  assert.equal(afterGap.power, "online");
  assert.equal(afterGap.restored, false);
  assert.equal(events.find(e => e.restored).at, 3);
  assert.equal(points[0].at, 2);
  assert.equal(intervals[0].start, 1);
  assert.equal(intervals[0].end, 3);
  assert.equal(intervals.at(-1).active, true);
  assert.equal(intervals.at(-1).end, 11);
  const afterLoss = window([{at:1, power:"unknown"}, {at:2, power:"on_battery"}], 0, 3, "on_battery");
  assert.equal(afterLoss.intervals[0].partial, true);
});

test("catalogs cover the dashboard and preserve interpolation variables", () => {
  const keys = new Set();
  const html = read("index.html").split("<body>")[1]
    .replace(/<p>([^<]+)<code>[^<]+<\/code>([^<]+)<\/p>/g, "<p>$1{{command}}$2</p>")
    .replace(/<option lang=.*?<\/option>|<code>.*?<\/code>/g, "<skip>");
  const fixed = new Set(["Windows NUT Client", "Windows", "i", "config.yaml", "hooks.yaml", "YAML", "C:\\Tools\\notify.exe"]);
  for (const [, attr, text] of html.matchAll(/(?:aria-label|title|placeholder)="([^"]+)"|>([^<]+)</g)) {
    const key = (attr || text).trim();
    if (!fixed.has(key) && /[a-z]/i.test(key) && !/^(\d+ )?(min|h)$/.test(key)) keys.add(key);
  }
  for (const file of ["app.js", "history.js", "themes.js", "traversal.js", "i18n.js"]) {
    for (const [, key] of read(file).matchAll(/\btr\("([^"]+)"/g)) keys.add(key);
  }
  const translated = languages.filter(l => l !== "en-US");
  // A fixed server message must still match its Rust source exactly.
  const server = ["main", "monitor", "secondary", "nut", "updates", "auth", "hooks", "config", "diagnostics"]
    .map(name => readFileSync(new URL("../src/" + name + ".rs", import.meta.url), "utf8")).join("\n");
  for (const key of Object.keys(catalogs[translated[0]])) {
    if (!keys.has(key)) assert.ok(server.includes(key), "Stale monitor message: " + key);
  }
  for (const [, key] of read("i18n.js").matchAll(/\btr\("([^"]+\{\{\w+\}\}[^"]*)"/g)) {
    const source = key.replace("{{version}}", "{version}").replace(/{{\w+}}/, "{}");
    assert.ok(server.includes(source), "Stale monitor template: " + key);
  }
  const slots = text => (text.match(/{{\w+}}|--[a-z-]+/g) ?? []).sort();
  for (const language of translated) {
    const catalog = catalogs[language];
    for (const key of keys) assert.ok(catalog[key], language + ": " + key);
    assert.deepEqual(Object.keys(catalog).sort(), Object.keys(catalogs[translated[0]]).sort());
    for (const [key, value] of Object.entries(catalog)) {
      assert.deepEqual(slots(value), slots(key), language + ": " + key);
      // Some labels are embedded in generated chart and theme markup.
      assert.doesNotMatch(value, /[<>&"]/);
    }
  }
});

test("language follows Save and Cancel, survives reopening and stays out of monitor settings", async () => {
  const local = new Map([["wnc.language", "unsupported"]]);
  const app = dashboard(false, undefined, "localhost", local);
  const {ui, document} = app;
  const status = {...dry, ups:"Online", state:{power:"online", battery_percent:86.5, sampled_at:1000}};
  await app.login(status);
  assert.equal(document.documentElement.lang, "en-US");
  app.replies.push(config);
  await ui.preferences.onclick();
  assert.equal(ui.language.value, "en-US");
  ui.language.value = "es-ES";
  ui.prefsForm.oninput();
  assert.equal(ui.prefssave.disabled, false);
  ui.prefscancel.onclick();
  assert.equal(ui.language.value, "en-US");
  assert.equal(ui.prefssave.disabled, true);
  for (const language of ["de-DE", "fr-FR", "es-ES", "en-US"]) {
    ui.language.value = language;
    await ui.prefsForm.onsubmit(submit);
    assert.equal(local.get("wnc.language"), language);
    assert.equal(document.documentElement.lang, language);
    assert.equal(ui.primaryName.textContent, "Online");
    assert.equal(ui.power.textContent, catalogs[language].Online ?? "Online");
    assert.equal(ui.battery.textContent, (86.5).toLocaleString(language));
    assert.equal(ui.prefssave.disabled, true);
    assert.equal(app.writes.length, 0);
    const reopened = dashboard(false, undefined, "localhost", local);
    assert.equal(reopened.ui.loginTitle.textContent, catalogs[language]["Sign in"] ?? "Sign in");
  }
});

test("secondary registration states follow the dashboard language", async () => {
  for (const language of languages.filter(l => l !== "en-US")) {
    const app = dashboard(false, undefined, "localhost", new Map([["wnc.language",language]]));
    const data = {...dry, secondary:true, dry_run:false, registration:"Registered"};
    await app.login(data);
    app.replies.push(config, {...data, variables:{}});
    await app.ui.deviceNav.onclick();
    const secondary = () => app.ui.identity.children[6].lastElementChild.textContent;
    assert.equal(secondary(), catalogs[language].Registered);
    app.replies.push({...data, registration:"Released"});
    await app.poll();
    assert.equal(secondary(), catalogs[language].Released);
  }
});

test("switching languages refreshes an active update notice", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  await app.login({...dry, updates:{current:"0.2.1", supported:true, installing:true, busy:true}});
  assert.equal(ui.updateToast.hidden, false);
  replies.push(config);
  await ui.preferences.onclick();
  ui.language.value = "fr-FR";
  await ui.prefsForm.onsubmit(submit);
  assert.equal(ui.updateToast.hidden, false);
  assert.equal(ui.updateToast.textContent, catalogs["fr-FR"]["Preparing update. WNC will reconnect after restart."]);
});

test("an interrupted update does not claim Windows restored a backup", async () => {
  const app = dashboard();
  await app.login({...dry, updates:{current:"0.2.3", rollback:"0.2.4", message:"Checking for updates…"}});
  assert.equal(app.ui.updateMessage.textContent, "The update to version 0.2.4 did not complete. Checking for updates…");
});

test("localized recovery advice includes the translated version announcement", async () => {
  const app = dashboard(false, undefined, "localhost", new Map([["wnc.language","es-ES"]]));
  const updates = {current:"0.2.3", supported:true, install_paused:true, can_resume:true,
    recovery_message:"Installs and history cleanup paused. Version 0.2.4 available"};
  await app.login({...dry, updates});
  assert.equal(app.ui.updateMessage.textContent,
    "Instalaciones y limpieza del historial en pausa. Versión 0.2.4 disponible");
  for (const [detail, expected] of [["Configuration changed", "La configuración ha cambiado"], ["raw {{x}} $t(Idle)", "raw {{x}} $t(Idle)"]]) {
    const recovery_message = "Installs and history cleanup paused. Update incomplete · " + detail;
    app.replies.push({...dry, updates:{...updates, recovery_message}});
    await app.poll();
    assert.equal(app.ui.updateMessage.textContent,
      "Instalaciones y limpieza del historial en pausa. Actualización incompleta · " + expected);
  }
});

test("localized countdown preserves the action and remaining time", async () => {
  for (const [action, label] of [["shutdown","Apagado"], ["hibernate","Hibernación"], ["sleep","Suspensión"]]) {
    const app = dashboard(false, undefined, "localhost", new Map([["wnc.language","es-ES"]]));
    await app.login({...dry, action:"pending", remaining_seconds:8, controls:{id:1},
      rules:{action, delay_seconds:60}, state:{power:"on_battery"}});
    app.advance(1000);
    assert.equal(app.ui.countdownLabel.textContent, `Simulación · ${label} en 7 s`);
    if (action === "hibernate") assert.equal(app.ui.rulesTitle.textContent, "Reglas de hibernación");
    assert.equal(app.ui.power.textContent, "Con batería");
    assert.equal(app.ui.remaining.value, 7);
    app.advance(7000);
    assert.equal(app.ui.countdownLabel.textContent, `Simulación · ${label} · ${catalogs["es-ES"]["Awaiting next poll"]}`);
  }
});

test("time zone preview can be saved without rewriting server config", async () => {
  const app = dashboard();
  await app.login();
  app.replies.push({ ...config, config: { ...config.config, power_api_enabled: true,
    updates: {day:0, enabled:false, time:"03:00"} } });
  await app.ui.preferences.onclick();
  app.ui.prefZone.value = "America/New_York";
  app.ui.prefZone.onchange();
  assert.match(app.ui.timePreview.textContent,/Dec 31, 1969/);
  await app.ui.prefsForm.onsubmit(submit);
  assert.equal(app.writes.length,0);
  assert.equal(app.ui.timezone.value,"America/New_York");
});

test("the dashboard stays usable when the PC reports an unknown zone", async (t) => {
  const original = process.env.TZ;
  t.after(() => { if (original === undefined) delete process.env.TZ; else process.env.TZ = original; });
  process.env.TZ = "Etc/Unknown";
  const app = dashboard();
  await app.login({ ...dry, state: { power: "online", sampled_at: "2025-07-01T12:00:00Z" } });
  assert.match(app.ui.sample.textContent, /^Updated /);
  assert.equal(app.ui.dashboard.hidden, false);
});

test("dates follow a PC time zone change that keeps today's offset", async (t) => {
  const original = new Intl.DateTimeFormat().resolvedOptions().timeZone;
  t.after(() => { process.env.TZ = original; });
  const summer = { ...dry, state: { power: "online", sampled_at: "2025-07-01T12:00:00Z" } };
  const app = dashboard();
  // Both zones are at UTC-7 in winter. Only Denver changes its clocks.
  process.env.TZ = "America/Denver";
  await app.login(summer);
  assert.match(app.ui.sample.textContent, /06:00:00 MDT/);
  process.env.TZ = "America/Phoenix";
  app.advance(3000);
  app.replies.push(summer);
  await app.poll();
  assert.match(app.ui.sample.textContent, /05:00:00 MST/);
  for (const field of [app.ui.timezone, app.ui.prefZone]) {
    assert.equal(field.firstOption.text, "Local (America/Phoenix)");
  }
});

test("changing the local time zone keeps explicit time zones accurate", async (t) => {
  const original = process.env.TZ;
  t.after(() => { if (original === undefined) delete process.env.TZ; else process.env.TZ = original; });
  process.env.TZ = "America/Denver";
  const app = dashboard();
  app.ui.timezone.value = "UTC";
  await app.login();
  process.env.TZ = "America/Phoenix";
  app.ui.timezone.value = "";
  app.replies.push({ ...dry, state: { power: "online", sampled_at: "2025-07-01T06:30:00Z" } });
  await app.poll();
  app.ui.timezone.value = "America/Denver";
  app.ui.timezone.onchange();
  assert.match(app.ui.sample.textContent, /Jul 1, 2025/);
});

test("range and time zone apply to real events and metrics", async () => {
  const app = dashboard();
  await app.login({ ...dry, generated_at_ms: 3600000,
    state: { power: "online", sampled_at: "1970-01-01T01:00:00Z" },
    history: [{ at: 600000, power: "on_battery", battery: 70, load: 15 },
      { at: 3400000, power: "online", battery: 44, load: 24 }] });
  app.ui.timezone.value = "UTC";
  app.ui.timezone.onchange();
  assert.match(app.ui.sample.textContent,/Jan 1, 1970/);
  assert.match(app.ui.events.innerHTML,/On battery/);
  app.ui.range15.onclick();
  assert.doesNotMatch(app.ui.events.innerHTML,/On battery/);
  assert.match(app.ui.events.innerHTML,/Power restored/);
  assert.match(app.ui.plot.innerHTML,/44%/);
  assert.match(app.ui.plot.innerHTML,/24%/);
});

test("12 hours numbers visible events against the full day and highlights an update", async () => {
  const app = dashboard();
  const hour = 3600000;
  await app.login({...dry, generated_at_ms: 24*hour, history: [
    {at:hour, power:"on_battery", battery:90},
    {at:2*hour, power:"online", battery:90},
    {at:15*hour, power:"online", battery:96, gap:true, update:15*hour-1500},
    {at:16*hour, power:"on_battery", battery:95},
  ]});
  app.ui.range720.onclick();
  assert.match(app.ui.events.innerHTML, /#3/);
  assert.doesNotMatch(app.ui.events.innerHTML, /#2/);
  assert.match(app.ui.plot.innerHTML, /<title>Update/);
});

test("a recovered update marker redraws the chart without a new reading", async () => {
  const app = dashboard();
  app.ui.plot.clientWidth = 900;
  const point = { at: 10000, power: "online", battery: 81, load: 10, gap: true, update: null };
  await app.login({ ...dry, generated_at_ms: 11000, history: [point] });
  assert.doesNotMatch(app.ui.plot.innerHTML, /Update ·/);
  app.replies.push({ ...dry, generated_at_ms: 14000, history: [{ ...point, update: 6000 }] });
  await app.poll();
  assert.match(app.ui.plot.innerHTML, /Update ·/);
});

test("both Power History guides track scaled plots and clear outside the axes", () => {
  const {ui} = dashboard();
  for (const plot of [ui.plot, ui.archivePlot]) {
    plot.firstElementChild = {
      viewBox: {baseVal: {width: 900, height: 230}},
      getBoundingClientRect: () => ({left: 40, top: 10, width: 450, height: 115}),
    };
    plot.onpointermove({clientX: 240, clientY: 60});
    assert.equal(plot.style["--guide-x"], "400px");
    plot.onpointermove({clientX: 50, clientY: 60});
    assert.equal(plot.style["--guide-x"], undefined);
    plot.onpointermove({clientX: 240, clientY: 60});
    plot.onpointerleave();
    assert.equal(plot.style["--guide-x"], undefined);
  }
});

test("the chart keeps the ends of level stretches and every gap", () => {
  const draw = runInNewContext(localization + read("history.js") + "\nchart", {
    catalogs, document:{documentElement:{}, body:{childNodes:[]}},
  });
  const points = [5, 5, 5, 7, 7, 7, 7, null, 7].map((battery, at) => ({ at, battery, load: null, gap: at === 5 }));
  const svg = draw(points, [], 0, 8, 904, String);
  const lines = [...svg.matchAll(/<path d="([^"]+)" stroke="var\(--line\)"/g)].map((m) => m[1].replaceAll(/,[\d.]+/g, ""));
  assert.deepEqual(lines, ["M50.00L250.00L350.00L450.00", "M550.00L650.00", "M850.00l0.01"]);
});

test("a refresh rewrites only what changed", async () => {
  const app = dashboard();
  const history = [{ at: 1000, power: "on_battery", battery: 90, load: 20 }, { at: 9000, power: "online", battery: 91, load: 20 }];
  const status = { ...dry, generated_at_ms: 10000, history };
  await app.login(status);
  app.ui.plot.clientWidth = 900;
  app.ui.range15.onclick();
  const writes = [];
  for (const [id, key] of [["power", "textContent"], ["events", "innerHTML"], ["plot", "innerHTML"]]) {
    let value = app.ui[id][key];
    Object.defineProperty(app.ui[id], key, { get: () => value, set(next) { writes.push(id); value = next; } });
  }
  app.replies.push(status);
  await app.poll();
  assert.deepEqual(writes, []);
  app.replies.push({ ...status, generated_at_ms: 14000 });
  await app.poll();
  assert.deepEqual(writes, ["plot"]);
  app.replies.push({ ...status, generated_at_ms: 14500, state: { power: "on_battery" },
    history: [...history, { at: 14400, power: "on_battery", battery: 91, load: 20 }] });
  await app.poll();
  assert.deepEqual(writes, ["plot", "power", "plot", "events"]);
});

test("a hidden page keeps its readings and draws the chart when it is visible again", async () => {
  const app = dashboard();
  await app.login();
  app.document.hidden = true;
  app.replies.push({ ...dry, generated_at_ms: 2000, state: { power: "on_battery" },
    history: [{ at: 1000, power: "on_battery", battery: 64, load: 20 }] });
  await app.poll();
  assert.equal(app.ui.power.textContent, "On battery");
  assert.doesNotMatch(app.ui.plot.innerHTML, /64%/);
  app.document.hidden = false;
  app.document.onvisibilitychange();
  assert.match(app.ui.plot.innerHTML, /64%/);
  assert.match(app.ui.events.innerHTML, /On battery/);
});

test("save weekly updates without changing the shutdown rules",async () => {
  const app = dashboard();
  await app.login();
  const doc = structuredClone(config);
  doc.config.updates = {enabled:false,day:0,time:"03:00"};
  app.replies.push(doc,doc,dry);
  await app.ui.preferences.onclick();
  app.ui.autoUpdate.checked = true;
  app.ui.weekday.value = "4";
  app.ui.updateTime.value = "17:32";
  await app.ui.prefsForm.onsubmit(submit);
  assert.deepEqual(app.writes[0].config.updates,{enabled:true,day:4,time:"17:32"});
  assert.deepEqual(app.writes[0].config.shutdown,config.config.shutdown);
});

test("disabling scheduled updates allows a cleared time and keeps the last valid schedule",async()=>{
  const app=dashboard();
  await app.login();
  const doc=structuredClone(config);
  doc.config.updates={enabled:true,day:2,time:"17:32"};
  app.replies.push(doc,doc,dry);
  await app.ui.preferences.onclick();
  app.ui.updateTime.value="";
  app.ui.autoUpdate.checked=false;
  app.ui.autoUpdate.onchange();
  assert.equal(app.ui.updateTime.required,false);
  await app.ui.prefsForm.onsubmit(submit);
  assert.deepEqual(app.writes[0].config.updates,{enabled:false,day:2,time:"17:32"});
});

test("History shows the configured limit and saves a blank field as unlimited", async () => {
  const app = dashboard();
  await app.login();
  const data = { source: "A @ office:3493", sources: ["A @ office:3493"], history: [], start: 0, end: 1000 };
  const settings = (history_days) => ({ ...config, config: { ...config.config, history_days } });
  app.replies.push(data);
  await app.ui.historyNav.onclick();
  assert.equal(app.ui.retention.open, false);
  app.replies.push(settings(90), settings(90));
  await app.ui.openRetention.onclick();
  assert.equal(app.ui.retention.open, true);
  app.ui.history_days.value = "8";
  app.ui.retentionForm.oninput();
  app.ui.retentioncancel.onclick();
  await app.ui.openRetention.onclick();
  assert.equal(app.ui.history_days.valueAsNumber, 90);
  app.ui.history_days.value = "";
  app.replies.push(settings(0), dry, data);
  await app.ui.retentionForm.onsubmit(submit);
  assert.equal(app.reads.at(-1), "/api/history?source=A%20%40%20office%3A3493&minutes=60");
  assert.equal(app.writes[0].config.history_days, 0);
  assert.equal(app.ui.retention.open, false);
  assert.equal(app.ui.history_days.value, "");
  assert.equal(app.ui.notice.textContent, "Changes saved");
});

test("a failed UPS selection keeps the label paired with the visible history", async () => {
  const app = dashboard();
  await app.login();
  const data = { source: "A @ office:3493", sources: ["A @ office:3493", "B"], history: [{at:1, power:"online",battery:77,load:15}], start:0, end:1000 };
  app.replies.push(data);
  await app.ui.historyNav.onclick();
  const { sourceFilter, readings } = app.ui;
  assert.equal(sourceFilter.value, "A @ office:3493");
  assert.match(readings.innerHTML, /77%/);
  sourceFilter.value = "B";
  const failed = sourceFilter.onchange();
  assert.equal(sourceFilter.value, "A @ office:3493");
  await failed;
  assert.equal(sourceFilter.value, "A @ office:3493");
  assert.match(readings.innerHTML, /77%/);
  app.replies.push({...data, source:"B", history:[]}, data);
  sourceFilter.value = "B";
  await sourceFilter.onchange();
  assert.equal(sourceFilter.value, "B");
  assert.equal(readings.innerHTML, "");
});

test("History date navigation follows the selected zone through daylight saving changes", () => {
  const end = runInNewContext(read("history.js") + "\nendOfDay");
  for (const [timeZone, day, expected] of [
    ["Asia/Singapore","2026-12-20","2026-12-20T15:59:59.999Z"],
    ["America/New_York","2026-03-08","2026-03-09T03:59:59.999Z"],
    ["America/New_York","2026-11-01","2026-11-02T04:59:59.999Z"],
    ["Pacific/Chatham","2026-12-31","2026-12-31T10:14:59.999Z"],
    ["UTC","2026-12-31","2026-12-31T23:59:59.999Z"],
  ]) {
    const format = new Intl.DateTimeFormat("en-US", { timeZone, year:"numeric", month:"2-digit", day:"2-digit" });
    assert.equal(new Date(end(day,format)).toISOString(), expected);
  }
});

test("passwordless startup opens the dashboard and allows one password setup", async () => {
  const { ui, replies, writes } = dashboard(true);
  replies.push(dry);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(ui.login.hidden, true);
  assert.equal(ui.dashboard.hidden, false);
  assert.equal(ui.logout.hidden, true);
  replies.push(config);
  await ui.preferences.onclick();
  assert.equal(ui.passwordRow.hidden, false);
  ui.setPassword.onclick();
  ui.newPassword.value = "a-new-password";
  await ui.passwordForm.onsubmit(submit);
  assert.match(ui.passwordError.textContent, /match/);
  assert.equal(writes.length, 0);
  ui.confirmPassword.value = ui.newPassword.value;
  replies.push({token: "replacement"}, dry);
  await ui.passwordForm.onsubmit(submit);
  assert.deepEqual(writes, [{password: "a-new-password"}]);
  assert.equal(ui.passwordDialog.open, false);
  assert.equal(ui.passwordRow.hidden, true);
  assert.equal(ui.logout.hidden, false);
});

test("passwordless reconnect preserves pending changes without a sign-in form", async () => {
  const app = dashboard(true);
  app.replies.push(dry);
  await new Promise(resolve => setImmediate(resolve));
  app.replies.push(config);
  await app.ui.editPrimary.onclick();
  app.ui.ups.value = "pending";
  app.ui.connectionForm.oninput();
  await app.poll();
  assert.equal(app.ui.reconnect.hidden, false);
  assert.equal(app.ui.login.hidden, true);
  app.replies.push(dry);
  await app.ui.retry.onclick();
  assert.equal(app.ui.reconnect.hidden, true);
  assert.equal(app.ui.dashboard.hidden, false);
  assert.equal(app.ui.ups.value, "pending");
});

test("password recovery counts Unicode characters consistently", async () => {
  const {ui,replies} = dashboard();
  await new Promise(resolve => setImmediate(resolve));
  ui.forgot.onclick();
  ui.token.value = "🔋".repeat(11);
  await ui.login.onsubmit(submit);
  assert.match(ui.error.textContent, /12–256/);
  ui.token.value = "🔋".repeat(257);
  await ui.login.onsubmit(submit);
  assert.match(ui.error.textContent, /12–256/);
  ui.token.value = "🔋".repeat(12);
  replies.push(dry);
  await ui.login.onsubmit(submit);
  assert.equal(ui.dashboard.hidden, false);
  assert.equal(ui.error.textContent, "");
});

test("discovery uses the draft host and leaves manual entry available", async () => {
  const app = dashboard();
  await app.login();
  app.replies.push(config, { tower: "Office" });
  await app.ui.editPrimary.onclick();
  app.ui.host.value = "new.local";
  app.ui.devices.focus = app.ui.ups.focus = () => {};
  await app.ui.discover.onclick();
  assert.equal(app.writes[0].config.nut.host, "new.local");
  assert.equal(app.ui.devices.hidden, false);
  app.ui.devices.value = "tower";
  app.ui.devices.onchange();
  assert.equal(app.ui.ups.value, "tower");
  assert.equal(app.ui.ups.disabled, false);
});

test("the rules heading follows the configured power action", async () => {
  const app = dashboard();
  await app.login();
  assert.equal(app.ui.rulesTitle.textContent, "Shutdown Rules");
  for (const [action, heading] of [["sleep", "Sleep Rules"], ["hibernate", "Hibernate Rules"]]) {
    app.replies.push({...dry, rules: {action}});
    await app.poll();
    assert.equal(app.ui.rulesTitle.textContent, heading);
  }
});

test("countdown extension is bound to the displayed timer", async () => {
  const app = dashboard();
  const pending = { ...dry, action: "pending", state: {power:"on_battery"},
    rules: { delay_seconds: 30, action: "sleep" }, controls: { id: 4, extended: false }, remaining_seconds: 27 };
  await app.login(pending);
  assert.equal(app.ui.countdown.hidden, false);
  assert.equal(app.ui.countdownLabel.textContent, "Dry run · Sleep in 27s");
  const extended = { ...pending, controls: { id: 4, extended: true }, remaining_seconds: 87 };
  app.replies.push(extended, extended);
  await app.ui.extend.onclick();
  assert.deepEqual(app.writes[0], { id: 4, choice: "extend" });
  assert.equal(app.ui.extend.disabled, true);
  assert.equal(app.ui.remaining.value, 87);
  app.replies.push(dry);
  await app.poll();
  assert.equal(app.ui.countdown.hidden, true);
});

test("late settings responses cannot open over Diagnostics or Monitor Log", async () => {
  for (const log of [false, true]) {
    const app = dashboard();
    const {ui, replies} = app;
    await app.login();
    if (log) {
      replies.push({source:"A @ office:3493", history:[], start:0, end:3600000});
      await ui.historyNav.onclick();
    } else {
      replies.push(config, dry);
      await ui.deviceNav.onclick();
    }
    let release;
    replies.push(new Promise(resolve => { release = resolve; }), {report:{generated_at:1}, lines:[]});
    const pending = (log ? ui.openRetention : ui.openShared).onclick();
    await (log ? ui.openLog : ui.openDiagnostics).onclick();
    release(config);
    await pending;
    assert.equal(ui.diagnosticDialog.open, true);
    assert.equal((log ? ui.retention : ui.shared).open, false);
  }
});

test("Devices shows main UPS diagnostics and History searches the log without exposing export", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  await app.login();
  const snapshot = {
    versions: ["Network UPS Tools upsd 2.8.2 - https://www.networkupstools.org/", "1.3"],
    lines: ["UPS Online", "UPS Unknown: stale"], report: {generated_at: 1},
  };
  replies.push(config, dry, snapshot);
  await ui.deviceNav.onclick();
  await ui.openDiagnostics.onclick();
  assert.equal(ui.diagnosticDialog.open, true);
  assert.equal(ui.monitorLog.hidden, true);
  assert.equal(ui.health.children[0].lastElementChild.textContent, "Network UPS Tools upsd 2.8.2");
  assert.equal(ui.exportReport.disabled, false);
  assert.equal(ui.logLines.textContent, "");
  let release;
  replies.push(new Promise(resolve => { release = resolve; }));
  const pending = ui.refreshDiagnostics.onclick();
  ui.diagnosticClose.onclick();
  let finishLog;
  replies.push({source:"A @ office:3493", history:[], start:0, end:3600000},
    new Promise(resolve => { finishLog = resolve; }));
  await ui.historyNav.onclick();
  const loading = ui.openLog.onclick();
  assert.equal(ui.health.hidden, true);
  assert.equal(ui.exportReport.hidden, true);
  ui.logFilter.value = "STALE";
  ui.logFilter.oninput();
  assert.equal(ui.logLines.textContent, "");
  finishLog(snapshot);
  await loading;
  release({...snapshot, lines:[]});
  await pending;
  assert.equal(ui.logLines.textContent, "UPS Unknown: stale");
  assert.equal(ui.logCount.textContent, "1 of 2");
  assert.equal(ui.exportReport.disabled, true);
  await app.poll();
  assert.equal(ui.diagnosticDialog.open, false);
  assert.equal(ui.logLines.textContent, "");
});

test("active power labels follow the request through a failed poll", async () => {
  const app = dashboard();
  const live = { ...dry, dry_run: false, state: { power: "unknown" }, rules: { action: "sleep" } };
  await app.login({ ...live, action: "sleep" });
  assert.equal(app.ui.action.textContent, "Sleep requested");
  app.replies.push({ ...live, state: { power: "on_battery" }, action: "shutdown" });
  await app.poll();
  assert.equal(app.ui.action.textContent, "Shutdown requested");
  app.replies.push({ ...live, action: "local_error" });
  await app.poll();
  assert.equal(app.ui.action.textContent, "Power action failed");
});

test("leaving Device clears an unfinished variable description", async () => {
  const app = dashboard();
  await app.login({ ...dry, state:{power:"online",sampled_at:"2026-12-24T00:00:00Z"} });
  app.replies.push(config, { ...dry, variables: {} });
  await app.ui.deviceNav.onclick();
  app.ui.variableDescription.textContent = "ups.load · Loading…";
  await app.ui.home.onclick();
  app.replies.push(config, { ...dry, variables: {} });
  await app.ui.deviceNav.onclick();
  assert.equal(app.ui.variableDescription.textContent, "");
});

test("Device refresh preserves unchanged serial text and updates a changed reading", async () => {
  const app = dashboard();
  const data = { ...dry, state: { power: "online", sampled_at: "2026-12-24T00:00:00Z" } };
  await app.login(data);
  app.replies.push(config, { ...data, variables: {} });
  await app.ui.deviceNav.onclick();
  const serial = app.ui.identity.children[2].lastElementChild;
  let writes = 0, text = serial.textContent;
  Object.defineProperty(serial, "textContent", {
    get() { return text; },
    set(value) { writes++; text = value; },
  });
  app.replies.push(data);
  await app.poll();
  assert.equal(app.ui.identity.children[2].lastElementChild, serial);
  assert.equal(writes, 0);
  app.replies.push({ ...data, secondary: true, dry_run: false, registration: "Registered" });
  await app.poll();
  assert.equal(app.ui.identity.children[6].lastElementChild.textContent, "Registered");
});

test("Device ignores late filter input after a disconnect", async () => {
  const app = dashboard();
  await app.login();
  app.replies.push(config, { ...dry, variables: {} });
  await app.ui.deviceNav.onclick();
  await app.poll();
  assert.doesNotThrow(() => app.ui.variableFilter.oninput());
  await app.ui.refreshDiagnostics.onclick();
});

test("Device requests variables immediately and ignores an older summary", async () => {
  const app = dashboard();
  await app.login();
  let release;
  app.replies.push(new Promise(resolve => { release = resolve; }));
  const older = app.poll();
  assert.equal(app.reads.at(-1), "/api/status?since=");
  const details = { ...dry, variables: { "ups.serial": "tower-7" } };
  app.replies.push(config, details);
  await app.ui.deviceNav.onclick();
  assert.equal(app.reads.at(-1), "/api/status?variables=true&since=");
  release(dry);
  await older;
  assert.equal(app.ui.identity.children[2].lastElementChild.textContent, "tower-7");
  assert.equal(app.ui.variables.rows[0].cells[1].textContent, "tower-7");
  app.replies.push(details);
  await app.poll();
  assert.equal(app.reads.at(-1), "/api/status?variables=true&since=");
  await app.ui.home.onclick();
  app.replies.push(dry);
  await app.poll();
  assert.equal(app.reads.at(-1), "/api/status?since=");
});

test("Device keeps its snapshot during a countdown change and clears unavailable readings", async () => {
  const app = dashboard();
  const pending = { ...dry, action: "pending", state: { power: "on_battery", sampled_at: 1000 },
    controls: { id: 4, extended: false }, remaining_seconds: 27 };
  await app.login(pending);
  app.replies.push(config, { ...pending, variables: { "ups.serial": "tower-7" } });
  await app.ui.deviceNav.onclick();
  const extended = { ...pending, controls: { id: 4, extended: true }, remaining_seconds: 87 };
  let release;
  app.replies.push(extended, new Promise(resolve => { release = resolve; }));
  const change = app.ui.extend.onclick();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(app.ui.remaining.value, 87);
  app.ui.variableFilter.value = "serial";
  app.ui.variableFilter.oninput();
  assert.equal(app.ui.variableCount.textContent, "1");
  assert.equal(app.ui.identity.children[2].lastElementChild.textContent, "tower-7");
  release({ ...dry, state: { power: "unknown" }, variables: {} });
  await change;
  assert.equal(app.ui.variableCount.textContent, "0");
  assert.equal(app.ui.identity.children[2].lastElementChild.textContent, "—");
});

test("Device never uses a previous UPS snapshot for a new source", async () => {
  const app = dashboard();
  await app.login();
  const data = { ...dry, ups: "tower", state: { power: "online", sampled_at: 1000 } };
  app.replies.push({ ...config, config: {nut:{...main, ups:"tower"}} }, { ...data, variables: { "ups.serial": "tower-7" } });
  await app.ui.deviceNav.onclick();
  assert.equal(app.ui.variableCount.textContent, "1");
  app.replies.push({ ...data, ups: "rack", variables: null });
  await app.poll();
  assert.equal(app.ui.variableCount.textContent, "0");
  assert.equal(app.ui.identity.children.length, 0);
});

test("refreshes add changed readings to the history already loaded", async () => {
  const app = dashboard();
  const point = (at, power = "online") => ({ at, power, battery: 90, load: 10, gap: false, update: null });
  const times = () => app.history().map((p) => p.at);
  const refresh = async (history, history_cursor, history_keep = null) => {
    app.replies.push({ ...dry, generated_at_ms: 60, history, history_cursor, history_keep });
    await app.poll();
  };
  await app.login({ ...dry, history: [point(10), point(20), point(25)], history_cursor: "a.20", history_keep: null });
  assert.equal(app.reads.at(-1), "/api/status?since=");
  // The newest reading replaces the one that had not settled.
  await refresh([point(20), point(30, "on_battery")], "a.20", [10, 20]);
  assert.equal(app.reads.at(-1), "/api/status?since=a.20");
  assert.deepEqual(times(), [10, 20, 30]);
  assert.match(app.ui.events.innerHTML, /On battery/);
  // Readings that left the window go away.
  await refresh([point(20), point(35), point(50)], "a.50", [20, 20]);
  assert.deepEqual(times(), [20, 35, 50]);
  // The server no longer knows the view: archived readings, a new UPS or a restart.
  await refresh([point(1), point(2)], "b.2");
  assert.equal(app.reads.at(-1), "/api/status?since=a.50");
  assert.deepEqual(times(), [1, 2]);
  await refresh([point(2), point(3)], "b.3", [1, 2]);
  assert.deepEqual(times(), [1, 2, 3]);
  // Periodically replace the whole snapshot even if the server still recognizes it.
  app.advance(300000);
  await refresh([point(2), point(3), point(4)], "b.4");
  assert.equal(app.reads.at(-1), "/api/status?since=");
  assert.deepEqual(times(), [2, 3, 4]);
  // A server without cursors sends everything.
  await refresh([point(7)]);
  assert.deepEqual(times(), [7]);
  await refresh([point(8)]);
  assert.equal(app.reads.at(-1), "/api/status?since=");
  assert.deepEqual(times(), [8]);
});

test("complete replies and late refreshes do not break the history", async () => {
  const app = dashboard();
  const point = (at) => ({ at, power: "online", battery: 90, load: 10 });
  const times = () => app.history().map((p) => p.at);
  const status = { ...dry, controls: { id: 4, extended: false } };
  await app.login({ ...status, history: [point(1), point(2)], history_cursor: "a.2" });
  let release;
  app.replies.push(new Promise((resolve) => { release = resolve; }));
  const late = app.poll();
  // After a complete countdown reply, request a fresh snapshot and cursor.
  app.replies.push({ ...status, history: [point(1), point(2), point(3), point(4)] },
    { ...status, history: [point(1), point(2), point(3), point(5)], history_cursor: "a.3" });
  await app.ui.extend.onclick();
  assert.equal(app.reads.at(-1), "/api/status?since=");
  assert.deepEqual(times(), [1, 2, 3, 5]);
  release({ ...status, history: [point(2), point(3)], history_cursor: "a.2", history_keep: [1, 2] });
  await late;
  assert.deepEqual(times(), [1, 2, 3, 5]);
  app.replies.push({ ...status, history: [point(3), point(5), point(6)], history_cursor: "a.5", history_keep: [1, 3] });
  await app.poll();
  assert.equal(app.reads.at(-1), "/api/status?since=a.3");
  assert.deepEqual(times(), [1, 2, 3, 5, 6]);
});

test("Add UPS translates validation errors while preserving device names and numbers", async () => {
  const app = dashboard(false, () => true, "localhost", new Map([["wnc.language","de-DE"]]));
  const {ui, replies} = app;
  await app.login();
  replies.push(config, dry);
  await ui.deviceNav.onclick();
  ui.addUps.onclick();
  ui.ups.value = "rack";
  for (const [message, expected] of [
    ["Duplicate UPS: Online @ office:3493", "USV bereits vorhanden: Online @ office:3493"],
    ["Invalid NUT host, port or UPS name for device 12", "Ungültiger NUT-Host, Port oder USV-Name für Gerät 12"],
    ["Enter a username and password for device 2", "Geben Sie für Gerät 2 einen Benutzernamen und ein Passwort ein"],
    ["Enter a username and password for devices on another NUT server",
      "Geben Sie für Geräte auf einem anderen NUT-Server einen Benutzernamen und ein Passwort ein"],
  ]) {
    replies.push(new Error(message));
    await ui.connectionForm.onsubmit(submit);
    assert.equal(ui.connectionProblem.textContent, expected);
  }
});

test("Add UPS keeps secondary registration and the PC connection separate", async () => {
  const app = dashboard(false, () => true);
  const { ui, replies, writes } = app;
  const nut = {host: "office", port: 3493, ups: "desktop", authenticate: true, secondary: true};
  const doc = { ...config, config: {nut, poll_seconds: 5, additional: []} };
  await app.login({...dry, ...nut});
  replies.push(doc, {...dry, ...nut});
  await ui.deviceNav.onclick();
  assert.equal(ui.connection.open, false);
  ui.addUps.onclick();
  assert.equal(ui.connection.open, true);
  assert.equal(ui.connectionTitle.textContent, "Add UPS");
  assert.equal(ui.devicePicker.children.length, 1);
  assert.equal(ui.deviceName.textContent, "desktop");
  assert.match(ui.backupPriority.className, /upsRole monitorRole/);
  assert.equal(ui.removeUps.hidden, true);
  assert.equal(ui.secondaryRow.hidden, true);
  ui.host.value = "remote";
  ui.connectionForm.oninput({target: ui.host});
  assert.equal(ui.authenticate.disabled, false);
  assert.equal(ui.authenticate.checked, false);
  assert.match(ui.authLimit.textContent, /different server/);
  ui.host.value = "OFFICE";
  ui.connectionForm.oninput({target: ui.host});
  assert.equal(ui.authenticate.disabled, false);
  ui.authenticate.checked = true;
  ui.ups.value = "rack";
  replies.push({connected: true});
  await ui.test.onclick();
  const rack = {...nut, ups: "rack", secondary: false};
  assert.deepEqual(writes[0].config.nut, rack);
  assert.equal(writes[0].monitor_only, true);
  const both = {...dry, ...nut, additional:[{...dry, ...rack}]};
  replies.push({...doc, config: {...doc.config, additional: [rack]}}, both);
  await ui.connectionForm.onsubmit(submit);
  assert.deepEqual(writes[1].config, {...doc.config, additional: [rack]});
  assert.equal(ui.connection.open, false);
  ui.deviceConnection.onclick();
  assert.equal(ui.connectionTitle.textContent, "Connection · rack");
  assert.equal(ui.devicePicker.children.length, 2);
  replies.push(doc, {...dry, ...nut});
  await ui.removeUps.onclick();
  assert.deepEqual(writes[2].config, doc.config);
  assert.equal(ui.connection.open, false);
});

test("monitor details follow the source through reordering and clear on removal", async () => {
  const app = dashboard();
  const { ui, replies } = app;
  const rack = {host:"server", ups:"rack", port:3493, state:{power:"forced_shutdown", sampled_at:"2026-12-24T00:00:00Z"}};
  const missing = {...rack, port:3494, state:{power:"unknown"}, nut_error:"Unavailable"};
  const data = {...dry, additional:[rack, missing]};
  await app.login(data);
  assert.equal(ui.power.textContent, "Online");
  assert.equal(ui.monitorList.children[1].children[2].textContent, "Unavailable");
  const doc = {...config, config:{nut:main, additional:[rack,missing]}};
  replies.push(doc, {...data, additional:[missing, {...rack, variables:{"ups.serial":"rack-42"}}]},
    {...config, config:{nut:main, additional:[missing, rack]}});
  await ui.monitorList.children[0].children[0].onclick();
  assert.match(app.reads.at(-2), /source=rack%20%40%20server%3A3493/);
  assert.equal(ui.identity.children[6].hidden, true);
  assert.equal(ui.identity.children[2].lastElementChild.textContent, "rack-42");
  await ui.home.onclick();
  replies.push(doc, data);
  await ui.deviceNav.onclick();
  assert.equal(ui.devicePicker.children[0]["aria-pressed"], true);
  assert.equal(ui.identity.children[6].hidden, false);
  assert.equal(ui.identity.children[2].lastElementChild.textContent, "—");
  await ui.home.onclick();
  replies.push({...config, config:{nut:main, additional:[rack]}},
    {...data, additional:[{...rack, variables:{"ups.serial":"rack-42"}}]});
  await ui.monitorList.children[0].children[0].onclick();
  assert.equal(ui.identity.children[2].lastElementChild.textContent, "rack-42");
  replies.push(dry, config);
  await app.poll();
  assert.equal(ui.devicePicker.children.length, 1);
  assert.equal(ui.ups.value, "A");
  assert.equal(ui.identity.children[2].lastElementChild.textContent, "—");
  assert.equal(ui.monitors.hidden, true);
});

test("inspecting and editing another UPS keeps Main UPS pinned to the live primary", async () => {
  const app = dashboard();
  const { ui, replies } = app;
  const tower = { ups: "tower", host: "office", port: 3493, authenticate: false };
  const rack = { ...tower, ups: "rack", port: 3494 };
  const state = { power: "on_battery", sampled_at: 1000, battery_percent: 0, runtime_seconds: 42, load_percent: 10 };
  const status = { ...dry, ...tower, additional: [{ ...rack, state }] };
  await app.login(status);
  assert.equal(ui.primaryName.textContent, "tower");
  assert.equal(ui.source.textContent, "office@3493");
  assert.equal(ui.monitorList.children[0].children[3].children[0].textContent, "0% charge");
  const doc = {...config, config:{nut:tower, additional:[rack], poll_seconds:5}};
  replies.push(doc, status);
  await ui.deviceNav.onclick();
  ui.deviceSearch.value = "office@3494";
  ui.deviceSearch.oninput();
  assert.equal(ui.devicePicker.children[0].hidden, true);
  replies.push(status);
  await ui.devicePicker.children[1].onclick();
  assert.equal(ui.deviceName.textContent, "rack");
  assert.equal(ui.deviceMetrics.children[1].lastElementChild.textContent, "42 sec");
  assert.equal(ui.pcName.textContent, "tower");
  assert.equal(ui.pcEndpoint.textContent, "office@3493");
  replies.push(doc, status);
  await ui.pcSource.onclick();
  assert.equal(ui.devicePicker.children[0].hidden, false);
  assert.equal(ui.deviceRole.textContent, "Main UPS");
  await ui.home.onclick();
  replies.push({ ...config, config: { nut: tower, additional: [rack], poll_seconds: 5 } });
  await ui.monitorList.children[0].children[4].children[1].onclick();
  assert.equal(ui.ups.value, "rack");
  assert.equal(ui.devicePicker.children[1]["aria-pressed"], true);
  assert.match(ui.connectionStats.textContent, /42 sec/);
  ui.host.value = "other";
  ui.connectionForm.oninput({ target: ui.host });
  assert.equal(ui.connectionStats.textContent, "");
  assert.equal(ui.pcName.textContent, "tower");
  replies.push({...status, additional:[{...rack, state, variables:{"ups.serial":"rack-42"}}]});
  await app.poll();
  assert.match(app.reads.at(-1), /source=rack%20%40%20office%3A3494/);
  ui.host.value = "office";
  ui.connectionForm.oninput({target:ui.host});
  assert.equal(ui.identity.children[2].lastElementChild.textContent, "rack-42");
  ui.host.value = "other";
  ui.connectionForm.oninput({target:ui.host});
  replies.push({ ...dry, ...rack, additional: [{ ...tower, state }] });
  await app.poll();
  assert.equal(ui.pcName.textContent, "rack");
  assert.equal(ui.pcEndpoint.textContent, "office@3494");
  assert.equal(ui.host.value, "other");
});

test("timeline only draws observed power states within the requested window", () => {
  const segments = runInNewContext(read("history.js") + "\npowerSegments");
  const history = [
    { at: 10, power: "online" }, { at: 30, power: "online" },
    { at: 40, power: "on_battery" }, { at: 50, power: "on_battery" },
    { at: 80, power: "unknown", gap: true }, { at: 90, power: "online" },
  ];
  assert.deepEqual(structuredClone(segments(history, 20)), [
    { start: 20, end: 40, power: "online" },
    { start: 40, end: 50, power: "on_battery" },
    { start: 80, end: 90, power: "unknown" },
  ]);
});

test("a later poll confirms the right edge of a sparse timeline without adding a reading", () => {
  const segments = runInNewContext(read("history.js") + "\npowerSegments");
  const samples = [{at:5, power:"online"}, {at:65, power:"on_battery"}];
  assert.deepEqual(structuredClone(segments(samples, 60, false, 120)), [
    {start:60, end:65, power:"online"}, {start:65, end:120, power:"on_battery"},
  ]);
  assert.equal(samples.length, 2);
  assert.equal(segments(samples, 60).at(-1).end, 65);
});

test("History can retry a failed first request", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  await app.login();
  replies.push(Promise.reject(new Error("Unavailable")));
  await ui.historyNav.onclick();
  const request = reads.at(-1);
  assert.equal(ui.retryArchive.hidden, false);
  replies.push({source:"A @ office:3493", sources:[], history:[], start:0, end:3600000});
  await ui.retryArchive.onclick();
  assert.equal(reads.at(-1), request);
  assert.equal(ui.retryArchive.hidden, true);
  assert.equal(ui.traversal.hidden, false);
  assert.equal(ui.notice.textContent, "");
});

test("daily previews retain isolated outages and join observations across midnight", () => {
  const segments = runInNewContext(read("history.js") + "\npowerSegments");
  const history = [
    {at:95, power:"online"}, {at:105, power:"on_battery"},
    {at:125, power:"online", gap:true}, {at:140, power:"forced_shutdown"},
  ];
  assert.deepEqual(structuredClone(segments(history, 100, true)), [
    {start:95, end:105, power:"online"}, {start:105, end:106, power:"on_battery"},
    {start:125, end:140, power:"online"}, {start:140, end:141, power:"forced_shutdown"},
  ]);
});

test("timeline aligns devices, filters events and ignores late replies after drill-down", async () => {
  const app = dashboard();
  const { ui, replies, reads } = app;
  const tower = { ...dry, ups: "tower", host: "office", port: 3493 };
  const rack = { ...tower, ups: "rack<b>", state: { power: "on_battery" } };
  await app.login({ ...tower, additional: [rack] });
  const archive = (nut, at) => ({
    source: nut.ups + " @ office:3493", sources: [], start: 0, end: 3600000,
    history: [{ at: 0, power: "online" }, { at, power: "on_battery" }, { at: 3600000, power: "on_battery" }],
  });
  replies.push(archive(tower, 600000), archive(rack, 1200000));
  await ui.historyNav.onclick();
  assert.equal(ui.timeline.hidden, false);
  assert.match(reads.at(-1), /end=3600000&source=rack%3Cb%3E%20%40%20office%3A3493&timeline=60/);
  assert.equal(ui.lanes.children[0].status.textContent, "Online");
  assert.equal(ui.lanes.children[0].badge.className, "upsRole mainRole");
  assert.equal(ui.lanes.children[1].badge.className, "upsRole monitorRole");
  const bar = ui.lanes.children[1].children[1];
  assert.match(bar.innerHTML, /40 min/);
  assert.doesNotMatch(bar.innerHTML, /<title>/);
  bar.getBoundingClientRect = () => ({left:0, width:100, top:100, bottom:134, height:34});
  bar.onpointermove({clientX:50});
  assert.equal(ui.timelineTip.style["--guide-x"], "50px");
  assert.equal(ui.timelineTip.style["--bar-top"], "100px");
  assert.equal(ui.timelineTip.style["--bar-height"], "34px");
  assert.match(ui.timelineTip.textContent, /On battery/);
  assert.equal(ui.timelineTip.hidden, false);
  bar.onpointerleave({pointerType:"mouse"});
  assert.equal(ui.timelineTip.hidden, true);
  const other = ui.lanes.children[0].children[1];
  other.getBoundingClientRect = bar.getBoundingClientRect;
  const tap = {pointerType:"touch", clientX:25};
  bar.onpointerdown(tap);
  assert.match(ui.timelineTip.textContent, /Online/);
  other.onpointerdown(tap);
  assert.match(ui.timelineTip.textContent, /On battery/);
  bar.onpointerdown(tap);
  assert.match(ui.timelineTip.textContent, /Online/);
  bar.onpointerleave({pointerType:"touch"});
  assert.equal(ui.timelineTip.hidden, false);
  app.document.onpointerdown({target:{closest:() => null}});
  assert.equal(ui.timelineTip.hidden, true);
  assert.match(ui.archiveEvents.innerHTML, /rack&lt;b>/);
  ui.eventDevice.value = "tower @ office:3493";
  ui.eventType.value = "on_battery";
  ui.eventDevice.onchange();
  assert.doesNotMatch(ui.archiveEvents.innerHTML, /rack/);
  let finish;
  replies.push(new Promise(resolve => { finish = resolve; }));
  const slow = ui.timeline15.onclick();
  replies.push(archive(tower, 2400000), archive(rack, 1200000));
  await ui.lanes.children[0].children[0].onclick();
  finish(archive(tower, 1000));
  await slow;
  assert.equal(ui.timeline.hidden, false);
  assert.equal(ui.archivePlot.hidden, false);
  assert.doesNotMatch(reads.at(-2), /end=/);
  assert.equal(ui.sourceFilter.value, "tower @ office:3493");
  assert.equal(ui.eventDevice.value, "tower @ office:3493");
  assert.equal(ui.eventType.value, "on_battery");
  assert.match(ui.archiveEvents.innerHTML, /tower/);
  assert.doesNotMatch(ui.archiveEvents.innerHTML, /rack/);
  assert.equal(ui.readingSection.hidden, false);
});

test("History pages events and readings independently and resets on filter changes", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  const end = Date.parse("2026-12-28T13:00Z");
  await app.login({...dry, generated_at_ms:end});
  const history = Array.from({length:31}, (_, i) => ({
    at:end-(30-i)*60000, power:i%2 ? "on_battery" : "online", battery:i,
  }));
  replies.push({source:"A @ office:3493", sources:[], history, start:end-3600000, end});
  await ui.historyNav.onclick();
  ui.rowsSize.value = "25";
  ui.rowsSize.onchange();
  ui.eventsSize.value = "10";
  ui.eventsSize.onchange();
  assert.equal(ui.rowsPage.textContent, "1–25 of 31");
  assert.equal(ui.archiveEvents.innerHTML.match(/class="entry"/g).length, 10);
  ui.nextRows.onclick();
  assert.equal(ui.rowsPage.textContent, "26–31 of 31");
  assert.equal(ui.readings.innerHTML.match(/<tr>/g).length, 6);
  assert.equal(ui.nextRows.disabled, true);
  ui.nextEvents.onclick();
  assert.equal(ui.eventsPage.textContent, "11–20 of 30");
  ui.eventType.value = "restored";
  ui.eventType.onchange();
  assert.equal(ui.eventsPage.textContent, "1–10 of 15");
  assert.equal(ui.rowsPage.textContent, "26–31 of 31");
  ui.previousRows.onclick();
  assert.match(ui.readings.innerHTML, /30%/);
});

test("battery hue follows the charge and clamps at red and green", async () => {
  const app = dashboard();
  await app.login();
  for (const [percent, hue] of [[0,0], [5,0], [25,20], [50,45], [75,93.47], [99,140], [100,140]]) {
    app.replies.push({ ...dry, state: { ...dry.state, battery_percent: percent } });
    await app.poll();
    assert.equal(app.ui.charge.style.width, percent + "%");
    assert.equal(Math.round(parseFloat(app.ui.charge.style.backgroundColor.slice(4)) * 100) / 100, hue);
  }
});

test("saved configuration stays visible after closing the YAML editor", async () => {
  const app = dashboard();
  await app.login();
  app.replies.push(config);
  await app.ui.editPrimary.onclick();
  app.ui.connectioncancel.onclick();
  assert.equal(app.ui.savedConfig.hidden, true);
  app.ui.showConfig.onclick();
  assert.equal(app.ui.savedConfig.hidden, false);
  assert.equal(app.ui.connection.open, false);
  await app.ui.editYaml.onclick();
  assert.equal(app.ui.savedConfig.hidden, false);
  app.ui.rawcancel.onclick();
  assert.equal(app.ui.savedConfig.hidden, false);
  assert.equal(app.ui.showConfig["aria-expanded"], "true");
});

test("help follows keyboard focus across pointer movement and scrolling until dismissed", () => {
  const { info, ui, document } = dashboard();
  info.focused = true;
  info.onfocus();
  info.onmouseleave();
  assert.equal(ui.help.open, true);
  info.top = -30;
  document.onscroll();
  assert.equal(ui.help.open, false);
  info.top = 50;
  document.onscroll();
  assert.equal(ui.help.open, true);
  let prevented = false;
  document.onkeydown({ key: "Escape", preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  document.onscroll();
  assert.equal(ui.help.open, false);
  info.focused = false;
  info.onmouseenter();
  assert.equal(ui.help.open, true);
  info.onmouseleave();
  assert.equal(ui.help.open, false);
});

test("help returns to the hovered control on blur and closes on disconnect", async () => {
  const app = dashboard();
  await app.login();
  app.document.hovered = { ...app.info, getAttribute() { return "Other help"; } };
  app.info.onfocus();
  app.info.onblur();
  assert.equal(app.ui.help.textContent, "Other help");
  await app.poll();
  assert.equal(app.ui.help.open, false);
});

test("remote hook YAML keeps its revision and pending writes cannot be dismissed", async () => {
  const app = dashboard(false, undefined, "192.0.2.1");
  await app.login();
  const {ui, replies, writes} = app;
  replies.push(config, dry);
  await ui.deviceNav.onclick();
  ui.openHooks.onclick();
  ui.hookCode.value = "local";
  const doc = {revision:"r1", yaml:"# preserved\n[]", entries:[]};
  replies.push(doc, doc);
  await ui.hooksForm.onsubmit(submit);
  await ui.toggleHooks.onclick();
  assert.equal(ui.hookYaml.value, doc.yaml);
  ui.hookYaml.value = "[]";
  let resolve;
  replies.push(new Promise(done => { resolve = done; }));
  const pending = ui.hooksForm.onsubmit(submit);
  ui.hooks.oncancel(submit);
  assert.equal(ui.hooks.open, true);
  assert.equal(ui.hooksClose.disabled, true);
  assert.deepEqual(writes.at(-1), {code:"local", revision:"r1", save:true, yaml:"[]"});
  resolve(doc);
  await pending;
  assert.equal(ui.hooks.open, false);
  assert.equal(ui.hookCode.value, "");
  assert.equal(ui.hookYaml.value, "");
});

test("translated hook errors retain the hook number and warn about uncertain saves", async () => {
  const language = "es-ES", catalog = catalogs[language];
  const app = dashboard(false, undefined, "localhost", new Map([["wnc.language",language]]));
  const {ui, replies} = app;
  await app.login();
  replies.push(config, dry);
  await ui.deviceNav.onclick();
  ui.openHooks.onclick();
  ui.hookCode.value = "local";
  replies.push({revision:"r1", yaml:"[]", entries:[]});
  await ui.hooksForm.onsubmit(submit);
  for (const key of Object.keys(catalog).filter(key => key.startsWith("Hook {{number}}"))) {
    replies.push(new Error(key.replace("{{number}}", "12")));
    await ui.hooksForm.onsubmit(submit);
    assert.equal(ui.hooksProblem.textContent, catalog[key].replace("{{number}}", "12"));
  }
  replies.push(Promise.reject(new DOMException("Timed out", "TimeoutError")));
  await ui.hooksForm.onsubmit(submit);
  assert.equal(ui.hooksProblem.textContent, catalog["Save timed out. Check hooks.yaml before retrying."]);
});

test("localized diagnostics distinguish connection changes, timeouts and network failures", async () => {
  const app = dashboard(false, undefined, "localhost", new Map([["wnc.language","fr-FR"]]));
  await app.login();
  for (const [error, message] of [
    [new Error("Connection changed. Refresh diagnostics."), "La connexion a changé. Actualisez le diagnostic."],
    [new DOMException("Request expired", "TimeoutError"), "Délai de réponse de WNC dépassé"],
    [new TypeError("Failed to fetch"), "WNC indisponible"],
  ]) {
    app.replies.push(error.name === "Error" ? error : Promise.reject(error));
    await app.ui.openDiagnostics.onclick();
    assert.equal(app.ui.diagnosticStatus.textContent, message);
    app.ui.diagnosticClose.onclick();
  }
});

test("an expired hook code prompts for a new one after translation", async () => {
  const app = dashboard(false, undefined, "localhost", new Map([["wnc.language","es-ES"]]));
  const {ui, replies} = app;
  await app.login();
  replies.push(config, dry);
  await ui.deviceNav.onclick();
  ui.openHooks.onclick();
  ui.hookCode.value = "old";
  replies.push({revision:"r1", yaml:"[]", entries:[]});
  await ui.hooksForm.onsubmit(submit);
  assert.equal(ui.unlockHooks.hidden, true);
  replies.push(new Error("Run wnc.exe --edit-hooks for a new code."));
  await ui.hooksForm.onsubmit(submit);
  assert.equal(ui.unlockHooks.hidden, false);
  assert.equal(ui.hookCode.value, "");
  assert.equal(ui.hooksProblem.textContent, "Ejecute wnc.exe --edit-hooks para obtener un código nuevo.");
});

test("reopening a dismissed hook editor always starts a new read", async () => {
  const app = dashboard();
  await app.login();
  const {ui, replies, writes} = app;
  replies.push(config, dry);
  await ui.deviceNav.onclick();
  const doc = {revision:"r1", yaml:"[]", entries:[]};
  for (const code of ["first", "next"]) {
    ui.openHooks.onclick();
    assert.equal(ui.hookCode.value, "");
    ui.hookCode.value = code;
    replies.push(doc);
    await ui.hooksForm.onsubmit(submit);
    assert.deepEqual(writes.at(-1), {code, save:false});
    ui.hooks.close();
  }
});

test("hook argument fields preserve literal paths, spaces and empty arguments", async () => {
  const app = dashboard();
  await app.login();
  const {ui, replies, writes} = app;
  replies.push(config, dry);
  await ui.deviceNav.onclick();
  ui.openHooks.onclick();
  ui.hookCode.value = "local";
  const doc = {revision:"r1", yaml:"[]", entries:[]};
  replies.push(doc, doc);
  await ui.hooksForm.onsubmit(submit);
  const args = [String.raw`C:\temp\new\backup.log`, "two words", "", "a\r\nb"];
  ui.hookList.append({
    elements: {event:{value:"online"}, delay:{valueAsNumber:0}, program:{value:"/bin/tool"}},
    querySelectorAll: () => args.map((arg, i) => ({
      value:arg.replaceAll("\r\n", "\n"), defaultValue:i === 3 ? arg : "",
    })),
  });
  await ui.hooksForm.onsubmit(submit);
  assert.deepEqual(writes.at(-1).entries[0].args, args);
});

test("UPS credentials stay out of YAML drafts and do not follow a new UPS", async () => {
  const app = dashboard();
  const { ui, replies, writes } = app;
  const nut = {host:"server", ups:"office", port:3493, authenticate:true, secondary:false};
  const rack = {...nut, host:"other", ups:"rack", username:"operator", credential:"saved"};
  const doc = {...config, config:{nut, poll_seconds:5, additional:[rack]}};
  await app.login({...dry, ...nut});
  replies.push(doc);
  await ui.editPrimary.onclick();
  ui.devicePicker.children[1].onclick();
  assert.equal(ui.nutUsername.value, "operator");
  assert.equal(ui.nutPassword.value, "");
  assert.equal(ui.nutPassword.placeholder, "Saved");
  ui.nutPassword.value = "replacement";
  replies.push({connected:true});
  await ui.test.onclick();
  assert.deepEqual(writes[0].passwords, {"0":"replacement"});
  assert.deepEqual(writes[0].config.nut, rack);
  ui.devicePicker.children[0].onclick();
  assert.equal(ui.nutPassword.value, "");
  replies.push(doc, dry);
  await ui.connectionForm.onsubmit(submit);
  assert.deepEqual(writes[1].passwords, {"1":"replacement"});
  assert.equal(JSON.stringify(writes[1].config).includes("replacement"), false);
  ui.devicePicker.children[1].onclick();
  assert.equal(ui.nutPassword.value, "");
  ui.addUps.onclick();
  assert.equal(ui.nutUsername.value, "");
  assert.equal(ui.nutPassword.placeholder, "");
});

test("a pending password cannot follow the device to another server", async () => {
  const app = dashboard();
  const { ui, replies, writes } = app;
  const nut = {host:"server", ups:"office", port:3493, authenticate:true, secondary:false};
  const doc = {...config, config:{nut, poll_seconds:5, additional:[{...nut, ups:"rack"}]}};
  await app.login({...dry, ...nut});
  replies.push(doc);
  await ui.editPrimary.onclick();
  ui.nutUsername.value = "operator";
  ui.nutPassword.value = "pending";
  ui.devicePicker.children[1].onclick();
  ui.devicePicker.children[0].onclick();
  assert.equal(ui.nutPassword.placeholder, "New password entered");
  ui.host.value = "other";
  ui.connectionForm.oninput({target:ui.host});
  replies.push({connected:true});
  await ui.test.onclick();
  assert.equal(writes.at(-1).passwords, undefined);
  ui.nutPassword.value = "replacement";
  ui.port.value = "4000";
  ui.connectionForm.oninput({target:ui.port});
  assert.equal(ui.nutPassword.value, "");
  ui.nutPassword.value = "newest";
  ui.connectioncancel.onclick();
  assert.equal(ui.nutPassword.value, "");
  assert.equal(ui.nutPassword.placeholder, "");
});

test("moving a disabled login to a different endpoint never carries its credential", async () => {
  const app = dashboard();
  const {ui, replies, writes} = app;
  const nut = {host:"server", ups:"desktop", port:3493, authenticate:true, username:"user", credential:"id"};
  await app.login({...dry, ...nut});
  replies.push({...config, config:{nut, poll_seconds:5}});
  await ui.editPrimary.onclick();
  ui.host.value = "new-server";
  ui.connectionForm.oninput({target:ui.host});
  assert.equal(ui.nutPassword.placeholder, "Re-enter password");
  ui.authenticate.checked = false;
  ui.authenticate.onchange();
  replies.push({connected:true});
  await ui.test.onclick();
  assert.equal(writes[0].config.nut.credential, undefined);
  assert.equal(writes[0].config.nut.username, undefined);
});

test("the password hint follows username removal and unavailable credentials", async () => {
  const app = dashboard();
  const {ui, replies, writes} = app;
  const nut = {host:"server", ups:"desktop", port:3493, authenticate:true, username:"user", credential:"id"};
  await app.login({...dry, ...nut});
  const doc = {...config, config:{nut, poll_seconds:5}};
  replies.push(doc);
  await ui.editPrimary.onclick();
  ui.nutUsername.value = "";
  ui.connectionForm.oninput({target:ui.nutUsername});
  assert.equal(ui.nutPassword.placeholder, "");
  replies.push({connected:true});
  await ui.test.onclick();
  assert.equal(writes[0].config.nut.credential, undefined);
  ui.nutUsername.value = "new-user";
  ui.connectionForm.oninput({target:ui.nutUsername});
  assert.equal(ui.nutPassword.placeholder, "Saved");
  ui.nutUsername.value = "";
  ui.authenticate.checked = false;
  ui.authenticate.onchange();
  replies.push({connected:true});
  await ui.test.onclick();
  assert.equal(writes.at(-1).config.nut.credential, undefined);
  ui.connectioncancel.onclick();
  replies.push({...doc, missing_credentials:["id"]});
  await ui.editPrimary.onclick();
  assert.equal(ui.nutPassword.placeholder, "Re-enter password");
});

test("turning off an unavailable login drops its unusable reference on save", async () => {
  const app = dashboard();
  const {ui, replies, writes} = app;
  const nut = {host:"server", ups:"desktop", port:3493, authenticate:true, username:"user", credential:"id"};
  await app.login({...dry, ...nut});
  const doc = {...config, config:{nut, poll_seconds:5}, missing_credentials:["id"]};
  replies.push(doc);
  await ui.editPrimary.onclick();
  ui.authenticate.checked = false;
  ui.authenticate.onchange();
  replies.push({connected:true}, doc, dry);
  await ui.test.onclick();
  await ui.connectionForm.onsubmit(submit);
  assert.equal(writes.length, 2);
  for (const request of writes) {
    assert.equal(request.config.nut.credential, undefined);
    assert.equal(request.config.nut.username, undefined);
    assert.equal(request.config.nut.authenticate, false);
  }
});

test("clearing a username discards the pending password after switching devices", async () => {
  const app = dashboard();
  const {ui, replies, writes} = app;
  const nut = {host:"server", ups:"desktop", port:3493, authenticate:true};
  await app.login({...dry, ...nut});
  replies.push({...config, config:{nut, poll_seconds:5, additional:[{...nut, ups:"rack"}]}});
  await ui.editPrimary.onclick();
  ui.nutUsername.value = "operator";
  ui.nutPassword.value = "pending";
  ui.devicePicker.children[1].onclick();
  ui.devicePicker.children[0].onclick();
  ui.nutUsername.value = "";
  ui.connectionForm.oninput({target:ui.nutUsername});
  assert.equal(ui.nutPassword.placeholder, "");
  replies.push({connected:true});
  await ui.test.onclick();
  assert.equal(writes[0].passwords, undefined);
});

test("a polling edit preserves an already disabled unavailable login", async () => {
  const app = dashboard();
  const {ui, replies, writes} = app;
  const nut = {host:"server", ups:"desktop", port:3493, authenticate:false, secondary:false, username:"user", credential:"id"};
  await app.login({...dry, ...nut});
  const doc = {...config, config:{nut, poll_seconds:5}, missing_credentials:["id"]};
  replies.push(doc);
  await ui.editPrimary.onclick();
  ui.poll_seconds.value = "7";
  replies.push(doc, dry);
  await ui.connectionForm.onsubmit(submit);
  assert.deepEqual(writes[0].config.nut, {...nut, poll_seconds:7});
  assert.equal(writes[0].config.poll_seconds, 5);
});

test("disabling authentication discards both parts of a draft replacement", async () => {
  for (const switchDevice of [true, false]) {
    const app = dashboard();
    const {ui, replies, writes} = app;
    const nut = {host:"server", ups:"desktop", port:3493, authenticate:true, secondary:false,
      username:"original", credential:"saved"};
    await app.login({...dry, ...nut});
    const rack = {host:"server", ups:"rack", port:3493, authenticate:false, secondary:false};
    const doc = {...config, config:{nut, poll_seconds:5, additional:[rack]}};
    replies.push(doc);
    await ui.editPrimary.onclick();
    ui.nutUsername.value = "replacement";
    ui.nutPassword.value = "pending";
    if (switchDevice) {
      ui.devicePicker.children[1].onclick();
      ui.devicePicker.children[0].onclick();
    }
    ui.authenticate.checked = false;
    ui.authenticate.onchange();
    replies.push(doc, dry);
    await ui.connectionForm.onsubmit(submit);
    assert.deepEqual(writes[0].config.nut, {...nut, authenticate:false});
    assert.equal(writes[0].passwords, undefined);
  }
});

test("disconnect restores saved login pairs and invalidates the connection test", async () => {
  const app = dashboard();
  const {ui, replies, writes} = app;
  const nut = {host:"server", ups:"desktop", port:3493, authenticate:true, secondary:false,
    username:"first", credential:"one"};
  await app.login({...dry, ...nut});
  const rack = {...nut, ups:"rack", username:"second", credential:"two"};
  const doc = {...config, config:{nut, poll_seconds:5, additional:[rack]}};
  replies.push(doc);
  await ui.editPrimary.onclick();
  ui.nutUsername.value = "new-first";
  ui.nutPassword.value = "first-replacement";
  ui.devicePicker.children[1].onclick();
  ui.nutUsername.value = "new-second";
  ui.nutPassword.value = "second-replacement";
  replies.push({connected:true});
  await ui.test.onclick();
  assert.equal(ui.result.textContent, "Connection successful");
  await app.poll();
  await app.login();
  assert.equal(ui.result.textContent, "");
  assert.equal(ui.nutPassword.value, "");
  assert.equal(ui.nutUsername.value, "second");
  assert.equal(ui.nutPassword.placeholder, "Saved");
  ui.devicePicker.children[0].onclick();
  assert.equal(ui.nutUsername.value, "first");
  assert.equal(ui.nutPassword.placeholder, "Saved");
  assert.equal(ui.connectionsave.disabled, true);
  await ui.connectionForm.onsubmit(submit);
  assert.equal(writes.length, 1);
});

test("editing and restoring the address cannot pair a discarded replacement with the saved password", async () => {
  const app = dashboard();
  const {ui, replies, writes} = app;
  const nut = {host:"server", ups:"desktop", port:3493, authenticate:true, secondary:false,
    username:"original", credential:"id"};
  await app.login({...dry, ...nut});
  replies.push({...config, config:{nut, poll_seconds:5}});
  await ui.editPrimary.onclick();
  ui.nutUsername.value = "replacement";
  ui.nutPassword.value = "pending";
  for (const host of ["other", "server"]) {
    ui.host.value = host;
    ui.connectionForm.oninput({target:ui.host});
  }
  replies.push({connected:true});
  await ui.test.onclick();
  assert.equal(writes[0].passwords, undefined);
  assert.deepEqual(writes[0].config.nut, nut);
});

test("choose a main UPS and prioritize backup power without moving credentials", async () => {
  let accept = false;
  const app = dashboard(false, message => {
    assert.match(message, /Make rack @ office:3493 the main UPS/);
    assert.match(message, /desktop @ office:3493 will become monitor-only/);
    assert.match(message, /NUT secondary registration will turn off/);
    return accept;
  });
  const { ui, replies, writes } = app;
  const nut = {host:"office", port:3493, ups:"desktop", authenticate:false, secondary:false};
  await app.login({...dry, ...nut});
  const rack = {...nut, ups:"rack", authenticate:true, username:"demo", credential:"saved"};
  const network = {...nut, ups:"network", backup_priority:1};
  const doc = {...config, config:{nut:{...nut, authenticate:true, secondary:true}, poll_seconds:5, additional:[rack,network]}};
  replies.push(doc);
  await ui.editPrimary.onclick();
  ui.devicePicker.children[1].onclick();
  ui.backupPriority.value = "1";
  ui.backupPriority.onchange();
  assert.equal(ui.devicePicker.children[1].children[0].children[1].textContent, "Backup 1");
  assert.equal(ui.devicePicker.children[2].children[0].children[1].textContent, "Backup 2");
  replies.push({connected:true});
  await ui.test.onclick();
  assert.deepEqual(writes.at(-1).config.nut, rack);
  await ui.makeMain.onclick();
  assert.equal(ui.makeMain.hidden, false);
  accept = true;
  await ui.makeMain.onclick();
  assert.equal(ui.makeMain.hidden, true);
  assert.equal(ui.ups.value, "rack");
  assert.equal(ui.nutUsername.value, "demo");
  const expected = {...doc.config, nut:rack, additional:[{...nut, authenticate:true},network]};
  replies.push({...doc, config:expected},dry);
  await ui.connectionForm.onsubmit(submit);
  assert.deepEqual(writes.at(-1).config, expected);
});

test("Edit Rules saves power sources with thresholds and keeps logins on the right device", async () => {
  let accept = false;
  const app = dashboard(false, () => accept);
  const {ui, replies, writes} = app;
  const nut = {...main, authenticate:true, secondary:true};
  const rack = {...main, ups:"rack", authenticate:true, credential:"saved", username:"device"};
  const other = {...main, ups:"other", backup_priority:1};
  const settings = {...config, config:{nut, additional:[rack, other], shutdown:{battery_below:25}}};
  await app.login({...dry, additional:[{...dry, ...rack}, {...dry, ...other}]});
  assert.equal(ui.monitorList.children[0].children[0].children[1].textContent, "Monitor Only");
  assert.equal(ui.monitorList.children[1].children[0].children[1].textContent, "Backup 1");
  replies.push(settings);
  await ui.rules.onclick();
  const [primary, monitor, backup] = ui.ruleDevices.children.map(row => row.lastElementChild);
  assert.equal(primary.disabled, true);
  assert.equal(monitor.value, "");
  monitor.value = "main";
  await monitor.onchange();
  assert.equal(monitor.value, "");
  assert.equal(ui.editorsave.disabled, true);
  monitor.value = "1";
  await monitor.onchange();
  assert.equal(backup.value, 2);
  assert.equal(ui.editorsave.disabled, false);
  accept = true;
  monitor.value = "main";
  await monitor.onchange();
  assert.equal(primary.value, "");
  assert.equal(monitor.disabled, true);
  assert.equal(writes.length, 0);
  ui.battery_below.value = 30;
  replies.push(settings, dry);
  await ui.editorForm.onsubmit(submit);
  assert.deepEqual(writes[0].config.nut, rack);
  assert.deepEqual(writes[0].config.additional, [{...nut, secondary:false}, other]);
  assert.equal(writes[0].config.shutdown.battery_below, 30);
});

test("inserting a backup into an occupied slot preserves the existing order", async () => {
  for (const [rank, existing, shifted] of [[1, [1,2], [2,3]], [15, [14,15], [13,14]]]) {
    const app = dashboard();
    const { ui, replies } = app;
    const nut = {host:"office", port:3493, ups:"desktop", authenticate:false, secondary:false};
    await app.login({...dry, ...nut});
    const additional = ["rack","network","studio"].map((ups,i) => ({
      ...nut, ups, backup_priority:existing[i],
    }));
    replies.push({...config, config:{nut, poll_seconds:5, additional}});
    await ui.editPrimary.onclick();
    ui.devicePicker.children[3].onclick();
    ui.backupPriority.value = String(rank);
    ui.backupPriority.onchange();
    [...shifted,rank].forEach((n,i) => {
      assert.equal(ui.devicePicker.children[i+1].children[0].children[1].textContent, "Backup " + n);
    });
  }
});

test("a backup with utility power but no output does not appear online", async () => {
  const app = dashboard();
  const backup = {host:"office", port:3493, ups:"rack", backup_priority:1};
  const status = flags => ({...dry, additional:[{...backup, state:{
    power:"online", status:flags, sampled_at:1000,
  }}]});
  await app.login(status("OL OFF"));
  const label = app.ui.monitorList.children[0].children[1];
  assert.equal(label.textContent, "Output off");
  assert.doesNotMatch(label.className, /online/);
  app.replies.push(status("OL CHRG"));
  await app.poll();
  assert.equal(label.textContent, "Online");
});

test("a slow backup check replaces the online link until the feed replies", async () => {
  const app = dashboard();
  const active_backup = {host:"office", port:3493, ups:"rack", backup_priority:1};
  const status = {...dry, state:{power:"on_battery"}};
  await app.login({...status, active_backup});
  const badge = app.ui.activeBackup;
  assert.equal(app.ui.backupRole.textContent, "Backup 1");
  assert.equal(app.ui.backupRole.className, "upsRole backupRole");
  assert.equal(app.ui.backupStatus.textContent, "Online · rack");
  app.replies.push({...status, checking_backup:true}, {...status, active_backup}, status);
  await app.poll();
  assert.equal(badge.hidden, false);
  assert.equal(badge.disabled, true);
  assert.equal(badge.onclick, null);
  assert.equal(app.ui.backupRole.hidden, true);
  assert.equal(app.ui.backupStatus.textContent, "Checking backup power…");
  await app.poll();
  assert.equal(badge.disabled, false);
  assert.equal(typeof badge.onclick, "function");
  await app.poll();
  assert.equal(badge.hidden, true);
});

test("unchanged, restored and switched device fields do not prompt or write", async () => {
  let prompts = 0;
  const app = dashboard(false, () => { prompts++; return false; });
  const { ui, replies, writes } = app;
  const rack = {...main, ups:"rack"};
  const settings = {...config, config:{nut:main, additional:[rack], poll_seconds:5}};
  const status = {...dry, additional:[{...dry, ...rack}]};
  await app.login(status);
  replies.push(settings, status);
  await ui.deviceNav.onclick();
  assert.equal(ui.connectionsave.disabled, true);
  ui.deviceSearch.value = "rack";
  ui.deviceSearch.oninput();
  replies.push(status);
  await ui.devicePicker.children[1].onclick();
  assert.equal(ui.connectionsave.disabled, true);
  ui.ups.value = "other";
  ui.connectionForm.oninput({target:ui.ups});
  assert.equal(ui.connectionsave.disabled, false);
  await ui.home.onclick();
  assert.equal(prompts, 1);
  assert.equal(ui.device.hidden, false);
  ui.ups.value = "rack";
  ui.connectionForm.oninput({target:ui.ups});
  assert.equal(ui.connectionsave.disabled, true);
  await ui.connectionForm.onsubmit(submit);
  assert.equal(writes.length, 0);
  ui.addUps.onclick();
  assert.equal(ui.connectionsave.disabled, true);
  ui.ups.value = "server";
  ui.connectionForm.oninput({target:ui.ups});
  assert.equal(ui.connectionsave.disabled, false);
  ui.ups.value = "";
  ui.connectionForm.oninput({target:ui.ups});
  assert.equal(ui.connectionsave.disabled, true);
  ui.connectioncancel.onclick();
  assert.equal(ui.connectionsave.disabled, true);
  await ui.home.onclick();
  assert.equal(ui.device.hidden, true);
  assert.equal(prompts, 1);
});

test("save follows effective rule, YAML and preference values", async () => {
  const app = dashboard();
  const { ui, replies } = app;
  await app.login();
  replies.push(config);
  await ui.rules.onclick();
  assert.equal(ui.editorsave.disabled, true);
  ui.dry_run.checked = true;
  ui.editorForm.oninput();
  assert.equal(ui.editorsave.disabled, false);
  ui.dry_run.checked = false;
  ui.editorForm.oninput();
  assert.equal(ui.editorsave.disabled, true);
  Object.defineProperty(ui.battery_below, "valueAsNumber", {value:NaN});
  ui.battery_belowEnabled.checked = true;
  ui.battery_belowEnabled.onchange();
  ui.editorForm.onchange();
  assert.equal(ui.editorsave.disabled, false);
  ui.battery_belowEnabled.checked = false;
  ui.battery_belowEnabled.onchange();
  ui.editorForm.onchange();
  assert.equal(ui.editorsave.disabled, true);
  ui.editorcancel.onclick();
  replies.push(config);
  await ui.editPrimary.onclick();
  ui.connectioncancel.onclick();
  await ui.editYaml.onclick();
  assert.equal(ui.rawsave.disabled, true);
  ui.yaml.value += "# edit";
  ui.rawForm.oninput();
  assert.equal(ui.rawsave.disabled, false);
  ui.yaml.value = config.yaml;
  ui.rawForm.oninput();
  assert.equal(ui.rawsave.disabled, true);
  ui.rawcancel.onclick();
  replies.push(config);
  await ui.preferences.onclick();
  assert.equal(ui.prefssave.disabled, true);
  ui.prefZone.value = "UTC";
  ui.prefsForm.oninput();
  assert.equal(ui.prefssave.disabled, false);
  ui.prefZone.value = ui.timezone.value;
  ui.prefsForm.oninput();
  assert.equal(ui.prefssave.disabled, true);
});

test("backup positions reflect configured feeds, including sparse YAML ranks", async () => {
  const app = dashboard();
  await app.login();
  const { ui, replies } = app;
  const options = [];
  ui.backupPriority.add = option => options.push(option.text);
  ui.backupPriority.replaceChildren = () => { options.length = 0; };
  replies.push({...config, config:{nut:main, additional:[{...main, ups:"rack"}, {...main, ups:"aux", backup_priority:15}]}});
  await ui.editPrimary.onclick();
  ui.devicePicker.children[1].onclick();
  assert.deepEqual(options, ["Monitor Only", "Backup 1", "Backup 15 · aux"]);
  ui.backupPriority.value = "1";
  ui.backupPriority.onchange();
  ui.devicePicker.children[2].onclick();
  assert.deepEqual(options, ["Monitor Only", "Backup 1 · rack", "Backup 2", "Backup 15"]);
  ui.backupPriority.value = "";
  ui.backupPriority.onchange();
  assert.ok(options.includes("Backup 15"));
});

test("resizing either timeline edge keeps the opposite timestamp and loads only on release", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-12-30T00:05:37.123Z");
  await app.login({...dry, generated_at_ms:end});
  const data = {source:"A @ office:3493", sources:[], history:[], start:end-3600000, end};
  replies.push(data);
  await ui.historyNav.onclick();
  const model = ui.traversal.model;
  const count = reads.length;
  model.resize("start", end - 2 * 86400000);
  assert.equal(model.range, 1440);
  assert.equal(model.end, end);
  model.resize("start", end);
  assert.equal(model.range, 1);
  model.resize("start", end - 96 * 60000);
  model.resize("end", end + 60000);
  assert.equal(model.range, 96);
  model.resize("end", end - 60000);
  assert.equal(model.start, end - 96 * 60000);
  assert.equal(model.range, 95);
  assert.equal(reads.length, count);
  replies.push({...data, start:model.start, end:model.end});
  await model.commit();
  assert.match(reads.at(-1), new RegExp("end=" + (end - 60000) + "&source=.*&minutes=95"));
  assert.equal(ui.traversal.model.range, 95);
});

test("day arrows preserve wall time including milliseconds across a daylight saving change", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-03-08T16:00:59.456Z");
  await app.login({...dry, generated_at_ms:end});
  ui.timezone.value = "America/New_York";
  const data = {source:"A @ office:3493", sources:[], history:[], start:end-3600000, end};
  const previous = end - 23 * 3600000;
  replies.push(data, {...data, start:previous-3600000, end:previous}, data);
  await ui.historyNav.onclick();
  await ui.dayBack.onclick();
  assert.match(reads.at(-1), new RegExp("end=" + previous));
  await ui.dayForward.onclick();
  assert.match(reads.at(-1), new RegExp("end=" + end));
});

test("the first occurrence of a fall-back minute can precede an earlier clock cutoff", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-11-01T07:15Z");
  await app.login({...dry, generated_at_ms:end});
  ui.timezone.value = "America/New_York";
  const data = {source:"A @ office:3493", sources:[], history:[], start:end-3600000, end};
  replies.push(data);
  await ui.historyNav.onclick();
  assert.equal(ui.traversal.model.time.local(ui.traversal.model.start), "2026-11-01T01:15");
  const count = reads.length;
  await ui.traversal.model.jump("2026-11-01T02:00");
  assert.equal(reads.length, count);
  const at = Date.parse("2026-11-01T05:45Z");
  replies.push({...data, start:at, end:at+3600000});
  await ui.traversal.model.jump("2026-11-01T01:45");
  assert.match(reads.at(-1), new RegExp("end=" + (at+3600000)));
  assert.equal(ui.traversal.model.start, at);
});

test("time navigation keeps one UPS chart and timeline together and previews without requests", async () => {
  const app = dashboard();
  const { ui, reads, replies } = app;
  const end = Date.parse("2026-03-08T16:00:00Z");
  await app.login({...dry, generated_at_ms:end});
  ui.timezone.value = "America/New_York";
  const data = {source:"A @ office:3493", sources:[], history:[{at:end, power:"online", battery:60}], start:end-3600000, end};
  replies.push(data);
  await ui.historyNav.onclick();
  assert.equal(ui.timeline.hidden, false);
  assert.equal(ui.lanes.children.length, 1);
  assert.equal(ui.eventDevice.hidden, true);
  assert.match(ui.archivePlot.innerHTML, /60%/);
  const model = ui.traversal.model;
  const day = model.time.day(end);
  assert.equal(model.time.midnight(day + 86400000) - model.time.midnight(day), 23 * 3600000);
  assert.equal(ui.traversal.model.time.local(ui.traversal.model.start), "2026-03-08T11:00");
  assert.equal(model.time.parse("2026-03-08T02:15"), undefined);
  assert.equal(model.time.parse("2026-03-08T02:15", true), Date.parse("2026-03-08T07:15Z"));
  assert.equal(model.time.parse("2026-03-08T11:00", true), Date.parse("2026-03-08T15:00Z"));
  model.jump("2026-03-08T02:15");
  assert.equal(ui.traversal.model.time.local(ui.traversal.model.start), "2026-03-08T11:00");
  const count = reads.length;
  model.set(model.time.midnight(day) + 180 * 60000);
  assert.equal(model.time.clock(model.start), "04:00");
  assert.equal(reads.length, count);
  const at = Date.parse("2026-03-08T09:00:00Z");
  replies.push({...data, start:at-3600000, end:at});
  await ui.traversal.model.commit();
  assert.match(reads.at(-1), new RegExp("end=" + at + "&source=.*&minutes=60"));
  replies.push({...data, start:at-38*60000, end:at-23*60000});
  await ui.timeline15.onclick();
  assert.match(reads.at(-1), new RegExp("end=" + (at-23*60000) + "&source=.*&minutes=15"));
  replies.push(data);
  await ui.now.onclick();
  assert.doesNotMatch(reads.at(-1), /end=/);
  assert.equal(ui.newer.disabled, true);
  assert.equal(ui.archive["aria-busy"], undefined);
});

test("View history preserves the Overview window including older restorations", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const history = [{at:14000000, power:"on_battery"}, {at:14400000, power:"online"}];
  const end = 21600000;
  await app.login({...dry, generated_at_ms:end, history});
  ui.range360.onclick();
  assert.match(ui.events.innerHTML, /Power restored/);
  ui.eventSection.scrollIntoView = () => {};
  replies.push({source:"A @ office:3493", sources:[], start:0, end, history});
  await ui.allEvents.onclick();
  assert.match(reads.at(-1), /end=21600000&source=.*&minutes=360/);
  assert.match(ui.archiveEvents.innerHTML, /Power restored/);
  replies.push({source:"A @ office:3493", sources:[], start:end-3600000, end, history:[]});
  await ui.timeline60.onclick();
  assert.match(reads.at(-1), /end=21600000&source=.*&minutes=60/);
});

test("a capped range preserves a chosen start until Now or an arrow changes the window", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-12-30T12:00Z");
  await app.login({...dry, generated_at_ms:end});
  ui.timezone.value = "UTC";
  const data = {source:"A @ office:3493", sources:[], history:[], start:end-3600000, end};
  const chosen = {...data, start:end-7200000, end:end-3600000, older:end-7800000};
  replies.push(data, chosen, {...data, start:end-21600000}, chosen);
  await ui.historyNav.onclick();
  await ui.traversal.model.jump("2026-12-30T10:00");
  await ui.timeline360.onclick();
  await ui.timeline60.onclick();
  assert.match(reads.at(-1), new RegExp("end=" + chosen.end + "&"));
  replies.push({...data, end:chosen.older, start:chosen.older-3600000});
  await ui.older.onclick();
  const zoomEnd = chosen.older - 23*60000;
  replies.push({...data, end:zoomEnd, start:zoomEnd-900000});
  await ui.timeline15.onclick();
  assert.match(reads.at(-1), new RegExp("end=" + zoomEnd + "&"));
});

test("a delayed navigation cannot replace a main UPS confirmation", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  await app.login();
  const rack = {...main, ups:"rack"};
  const status = {...dry, additional:[{...dry, ...rack}]};
  replies.push({...config, config:{nut:main, additional:[rack]}}, status, status);
  await ui.deviceNav.onclick();
  await ui.devicePicker.children[1].onclick();
  let release;
  replies.push(new Promise(resolve => { release = resolve; }));
  const navigation = ui.preferences.onclick();
  ui.deviceConnection.onclick();
  ui.poll_seconds.value = "7";
  ui.connectionForm.oninput({target:ui.poll_seconds});
  const promotion = ui.makeMain.onclick();
  release(config);
  await navigation;
  assert.match(ui.warningText.textContent, /Make rack/);
  ui.warningAccept.onclick();
  await promotion;
  assert.equal(ui.ups.value, "rack");
  assert.equal(Number(ui.poll_seconds.value), 7);
  assert.equal(ui.device.hidden, false);
});

test("discard and rule saves retain the saved UPS without warning about a deleted draft", async () => {
  const app = dashboard(false, () => true);
  const {ui, replies} = app;
  const rack = {...main, ups:"rack"};
  const settings = {...config, config:{...config.config, additional:[rack], poll_seconds:5}};
  const status = {...dry, additional:[{...dry, ...rack}]};
  await app.login(status);
  replies.push(settings, status, status);
  await ui.deviceNav.onclick();
  await ui.devicePicker.children[1].onclick();
  ui.deviceConnection.onclick();
  ui.ups.value = "renamed";
  ui.connectionForm.oninput({target:ui.ups});
  ui.connectionClose.onclick();
  replies.push(settings);
  await ui.rules.onclick();
  assert.equal(ui.ups.value, "rack");
  assert.equal(ui.notice.textContent, "");
  ui.dry_run.checked = true;
  replies.push(settings, status);
  await ui.editorForm.onsubmit(submit);
  assert.equal(ui.ups.value, "rack");
  ui.addUps.onclick();
  ui.ups.value = "draft";
  ui.connectionForm.oninput({target:ui.ups});
  ui.connection.oncancel(submit);
  await ui.editYaml.onclick();
  assert.equal(ui.notice.textContent, "");
  assert.equal(ui.ups.value, "rack");
});

test("moving the ruler while a UPS switch loads keeps the requested source", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-07-09T10:00:00Z");
  await app.login({...dry, generated_at_ms:end});
  const data = {source:"A @ office:3493", sources:["rack"], history:[], start:end-3600000, end};
  replies.push(data);
  await ui.historyNav.onclick();
  let release;
  replies.push(new Promise(resolve => { release = resolve; }));
  ui.sourceFilter.value = "rack";
  const switching = ui.sourceFilter.onchange();
  const moved = {...data, start:data.start-60000, end:end-60000};
  ui.traversal.model.set(moved.start);
  replies.push({...moved, source:"rack"}, moved);
  await ui.traversal.model.commit();
  release({...data, source:"rack"});
  await switching;
  assert.match(reads.at(-2), new RegExp("end=" + moved.end + "&source=rack&minutes=60"));
  assert.equal(ui.traversal.model.start, moved.start);
  assert.equal(ui.sourceFilter.value, "rack");
});

test("canceling a drag restores the pending UPS selection", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  const end = Date.parse("2026-07-09T10:00:00Z");
  await app.login({...dry, generated_at_ms:end});
  const data = {source:"A @ office:3493", sources:["rack"], history:[], start:end-3600000, end};
  replies.push(data);
  await ui.historyNav.onclick();
  let release;
  replies.push(new Promise(resolve => { release = resolve; }));
  ui.sourceFilter.value = "rack";
  const switching = ui.sourceFilter.onchange();
  ui.traversal.model.set(data.start - 60000);
  replies.push({...data, source:"rack"}, data);
  await ui.traversal.model.cancelPreview();
  release(data);
  await switching;
  assert.equal(ui.traversal.model.start, data.start);
  assert.equal(ui.sourceFilter.value, "rack");
});

test("rapid range changes keep the midpoint of a freely positioned window", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-12-26T12:00Z");
  await app.login({...dry, generated_at_ms:end + 86400000});
  const data = {source:"A @ office:3493", sources:[], history:[], start:end-3600000, end};
  replies.push(data, data);
  await ui.historyNav.onclick();
  await ui.traversal.model.commit();
  let release;
  replies.push(new Promise(resolve => { release = resolve; }));
  const first = ui.timeline360.onclick();
  const until = end - 23*60000;
  replies.push({...data, end:until, start:until-900000});
  await ui.timeline15.onclick();
  release(data);
  await first;
  assert.match(reads.at(-1), new RegExp("end=" + until + "&source=.*&minutes=15"));
  assert.equal(ui.traversal.model.range, 15);
  replies.push(data);
  await ui.timeline60.onclick();
  assert.match(reads.at(-1), new RegExp("end=" + end + "&source=.*&minutes=60"));
});

test("resizing a live window holds the end still and keeps later presets live", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-07-09T10:00:12.345Z");
  await app.login({...dry, generated_at_ms:end});
  const data = {source:"A @ office:3493", sources:[], history:[], start:end-3600000, end};
  const later = end + 120000;
  replies.push(data, {...data, start:end-5400000}, {...data, start:later-21600000, end:later});
  await ui.historyNav.onclick();
  ui.traversal.updateBounds(end + 30000);
  const model = ui.traversal.model;
  model.resize("start", end - 5400000);
  await model.commit();
  assert.match(reads.at(-1), new RegExp("end=" + end + "&source=.*&minutes=90"));
  ui.traversal.updateBounds(later);
  await ui.timeline360.onclick();
  assert.doesNotMatch(reads.at(-1), /end=/);
  assert.equal(ui.traversal.model.end, later);
});

test("live ranges stay live and rapid ruler changes accumulate until a response arrives", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-07-09T10:00:00Z");
  await app.login({...dry, generated_at_ms:end});
  ui.timezone.value = "UTC";
  const data = {source:"A @ office:3493", sources:[], history:[], start:end-3600000, end};
  replies.push(data, {...data, start:end-21600000});
  await ui.historyNav.onclick();
  await ui.timeline360.onclick();
  assert.doesNotMatch(reads.at(-1), /end=/);
  let release;
  replies.push(new Promise(resolve => { release = resolve; }));
  ui.traversal.model.set(ui.traversal.model.start - 60000);
  const first = ui.traversal.model.commit();
  ui.traversal.model.set(ui.traversal.model.start - 60000);
  const at = end - 120000;
  replies.push({...data, start:at-21600000, end:at});
  await ui.traversal.model.commit();
  assert.match(reads.at(-1), new RegExp("end=" + at));
  release(data);
  await first;
  assert.equal(ui.traversal.model.start, at - 21600000);
  ui.traversal.model.set(ui.traversal.model.start - 60000);
  await ui.traversal.model.commit();
  assert.equal(ui.traversal.model.start, at - 21600000);
});

test("Overview opens Add UPS and Escape discards only the unsaved device", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  await app.login();
  replies.push(config);
  await ui.addMonitor.onclick();
  assert.equal(ui.connection.open, true);
  assert.equal(ui.connectionsave.disabled, true);
  ui.host.value = "new-host";
  ui.connectionForm.oninput({target:ui.host});
  ui.connection.oncancel(submit);
  assert.equal(ui.connection.open, false);
  assert.equal(ui.ups.value, main.ups);
  assert.equal(ui.devicePicker.children.length, 1);
  assert.equal(app.writes.length, 0);
});

test("a saved source can jump over long gaps while other UPS devices keep reporting", async () => {
  const app = dashboard();
  const {ui, reads, replies} = app;
  await app.login();
  const end = 31 * 86400000;
  const live = {source:"A @ office:3493", sources:["retired"], history:[], end, start:end-3600000, older:end-3600001};
  const retired = {...live, source:"retired", older:86400000};
  replies.push(live, retired, live);
  await ui.historyNav.onclick();
  ui.sourceFilter.value = "retired";
  await ui.sourceFilter.onchange();
  replies.push({...retired, end:86400000, start:82800000, older:null}, live);
  await ui.older.onclick();
  assert.match(reads.at(-2), /end=86400000&source=retired/);
  assert.equal(ui.older.disabled, true);
});

test("Devices refreshes changed roles but preserves edits made during the reload", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  const rack = {...main, ups:"rack", backup_priority:1};
  const settings = {...config, config:{nut:main, additional:[rack], poll_seconds:5}};
  const status = {...dry, additional:[{...dry, ...rack}]};
  await app.login(status);
  replies.push(settings, status);
  await ui.deviceNav.onclick();
  const next = {...rack, backup_priority:2};
  const extra = {...main, ups:"tower"};
  const changed = {...settings, revision:"b", config:{...settings.config, additional:[next, extra]}};
  replies.push({...dry, additional:[{...dry, ...next}, {...dry, ...extra}]}, changed);
  await app.poll();
  assert.equal(ui.devicePicker.children.length, 3);
  assert.match(ui.devicePicker.children[1].children[0].children[1].textContent, /Backup 2/);
  let release;
  replies.push(status, new Promise(resolve => {release = resolve;}));
  const refreshing = app.poll();
  await new Promise(resolve => setImmediate(resolve));
  ui.poll_seconds.value = "8";
  ui.connectionForm.oninput({target:ui.poll_seconds});
  release(settings);
  await refreshing;
  assert.equal(ui.poll_seconds.value, "8");
  assert.equal(ui.connectionsave.disabled, false);
  assert.match(ui.notice.textContent, /changed elsewhere/);
  ui.notice.textContent = "Save failed";
  replies.push(status);
  await app.poll();
  assert.equal(ui.notice.textContent, "Save failed");
});

test("History applies calendar dates once and redraws at the new width after reconnect", async () => {
  const app = dashboard(true);
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-12-30T12:00:00Z");
  const status = {...dry, generated_at_ms:end};
  replies.push(status);
  await new Promise(resolve => setImmediate(resolve));
  ui.timezone.value = "UTC";
  const data = {source:"A @ office:3493", sources:[], history:[{at:end, power:"online", battery:60}], start:end-3600000, end};
  ui.archivePlot.clientWidth = 910;
  replies.push(data);
  await ui.historyNav.onclick();
  const count = reads.length;
  assert.equal(ui.traversal.model.time.parse("2026-01-30T11:00"), Date.parse("2026-01-30T11:00Z"));
  assert.equal(reads.length, count);
  replies.push(data);
  await ui.traversal.model.jump("2026-12-29T09:45");
  assert.match(reads.at(-1), new RegExp("end=" + Date.parse("2026-12-29T10:45:00Z")));
  await app.poll();
  ui.archivePlot.clientWidth = 0;
  app.document.onvisibilitychange();
  assert.match(ui.archivePlot.innerHTML, /viewBox="0 0 910 230"/);
  ui.archivePlot.clientWidth = 660;
  replies.push(status);
  await ui.retry.onclick();
  assert.match(ui.archivePlot.innerHTML, /viewBox="0 0 660 230"/);
});

test("renaming a draft to another configured UPS cannot borrow its readings or history", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  const additional = ["rack", "tower"].map(ups => ({...main, ups}));
  const status = {...dry, additional:additional.map(nut => ({...dry, ...nut}))};
  await app.login(status);
  replies.push({...config, config:{nut:main, additional}}, status);
  await ui.editPrimary.onclick();
  await ui.devicePicker.children[1].onclick();
  assert.equal(ui.deviceHistory.disabled, false);
  ui.ups.value = "tower";
  ui.connectionForm.oninput({target:ui.ups});
  assert.equal(ui.deviceHistory.disabled, true);
  assert.equal(ui.deviceMetrics.hidden, false);
  assert.equal(ui.deviceMetrics.children[0].lastElementChild.textContent, "—");
  ui.ups.value = "rack";
  ui.connectionForm.oninput({target:ui.ups});
  assert.equal(ui.deviceHistory.disabled, false);
});

test("a failed password save after disconnect leaves a clean connection disabled", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  await app.login();
  const nut = {...main, authenticate:true, username:"user", credential:"one"};
  replies.push({...config, config:{nut, poll_seconds:5}});
  await ui.editPrimary.onclick();
  ui.nutPassword.value = "replacement";
  ui.connectionForm.oninput({target:ui.nutPassword});
  assert.equal(ui.connectionsave.disabled, false);
  let fail;
  replies.push(new Promise((_, reject) => { fail = reject; }));
  const save = ui.connectionForm.onsubmit(submit);
  await app.poll();
  fail(new Error("Save failed"));
  await save;
  await app.login();
  assert.equal(ui.nutPassword.value, "");
  assert.equal(ui.connectionsave.disabled, true);
});

test("clicking a range while a calendar jump loads preserves both changes", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-12-30T12:00:00Z");
  const cutoff = Date.parse("2026-12-29T15:45:00Z");
  await app.login({...dry, generated_at_ms:end});
  ui.timezone.value = "UTC";
  const data = {source:"A @ office:3493", sources:[], history:[], start:end-3600000, end};
  replies.push(data);
  await ui.historyNav.onclick();
  let release;
  replies.push(new Promise(resolve => { release = resolve; }));
  const jump = ui.traversal.model.jump("2026-12-29T09:45");
  replies.push({...data, end:cutoff, start:cutoff-21600000});
  await ui.timeline360.onclick();
  release(data);
  await jump;
  assert.match(reads.at(-1), new RegExp("end=" + cutoff + "&source=.*&minutes=360"));
  assert.equal(ui.traversal.model.time.local(ui.traversal.model.start), "2026-12-29T09:45");
  assert.equal(ui.timeline360["aria-pressed"], true);
});

test("canceling UPS removal keeps the selected connection open and unchanged", async () => {
  const app = dashboard(false, () => false);
  const {ui, replies} = app;
  const rack = {...main, ups:"rack"};
  const status = {...dry, additional:[{...dry, ...rack}]};
  await app.login(status);
  replies.push({...config, config:{nut:main, additional:[rack]}});
  await ui.monitorList.children[0].children[4].children[1].onclick();
  await ui.removeUps.onclick();
  assert.match(ui.warningText.textContent, /Remove rack/);
  assert.equal(ui.connection.open, true);
  assert.equal(ui.ups.value, "rack");
  assert.equal(ui.connectionsave.disabled, true);
  ui.poll_seconds.value = "9";
  ui.connectionForm.oninput({target:ui.poll_seconds});
  await ui.removeUps.onclick();
  assert.match(ui.warningText.textContent, /unsaved changes/i);
  assert.equal(ui.poll_seconds.value, "9");
  assert.equal(app.writes.length, 0);
});

test("History extends date and time limits past midnight without moving the selected window", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-12-29T22:00:00Z");
  await app.login({...dry, generated_at_ms:end});
  ui.timezone.value = "UTC";
  const data = {source:"A @ office:3493", sources:[], history:[], start:end-3600000, end};
  replies.push(data);
  await ui.historyNav.onclick();
  assert.equal(ui.traversal.model.time.local(ui.traversal.model.now - 3600000), "2026-12-29T21:00");
  const period = ui.traversal.model.start;
  const next = Date.parse("2026-12-30T01:30:00Z");
  replies.push({...dry, generated_at_ms:next});
  await app.poll();
  assert.equal(ui.traversal.model.time.local(ui.traversal.model.now - 3600000), "2026-12-30T00:30");
  assert.equal(ui.traversal.model.time.local(ui.traversal.model.start), "2026-12-29T21:00");
  assert.equal(ui.traversal.model.start, period);
  replies.push({...data, start:next-3600000, end:next});
  await ui.traversal.model.jump("2026-12-30T00:30");
  assert.match(reads.at(-1), new RegExp("end=" + Date.parse("2026-12-30T01:30:00Z")));
  assert.equal(ui.traversal.model.start, next - 3600000);
});

test("a range click during History reentry keeps the newly requested UPS", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  await app.login({...dry, additional:[{...dry, ups:"rack"}]});
  const data = {source:"A @ office:3493", sources:[], history:[], start:0, end:3600000};
  const rack = {...data, source:"rack @ office:3493"};
  replies.push(data, rack);
  await ui.historyNav.onclick();
  await ui.home.onclick();
  let release;
  replies.push(new Promise(resolve => { release = resolve; }));
  const opening = ui.monitorList.children[0].children[4].children[0].onclick();
  await new Promise(resolve => setImmediate(resolve));
  assert.match(reads.at(-1), /source=rack.*minutes=60/);
  replies.push(rack, data);
  await ui.timeline360.onclick();
  assert.match(reads.at(-2), /source=rack.*minutes=360/);
  release(rack);
  await opening;
  assert.equal(ui.sourceFilter.value, rack.source);
});

test("a disabled login survives an address round trip across device switches", async () => {
  const app = dashboard();
  const {ui, replies, writes} = app;
  const nut = {...main, username:"user", credential:"saved"};
  const rack = {...main, ups:"rack"};
  const status = {...dry, additional:[{...dry, ...rack}]};
  await app.login(status);
  replies.push({...config, config:{nut, additional:[rack], poll_seconds:5}}, status);
  await ui.editPrimary.onclick();
  ui.host.value = "new-server";
  ui.connectionForm.oninput({target:ui.host});
  await ui.devicePicker.children[1].onclick();
  await ui.devicePicker.children[0].onclick();
  replies.push({connected:true});
  await ui.test.onclick();
  assert.equal(writes.at(-1).config.nut.credential, undefined);
  ui.host.value = "office";
  ui.connectionForm.oninput({target:ui.host});
  assert.equal(ui.connectionsave.disabled, true);
  replies.push({connected:true});
  await ui.test.onclick();
  assert.equal(writes.at(-1).config.nut.credential, "saved");
});

test("an untouched addition uses the shared interval and does not copy another device override", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  const rack = {...main, ups:"rack"};
  const status = {...dry, additional:[{...dry, ...rack}]};
  await app.login(status);
  replies.push({...config, config:{nut:{...main, poll_seconds:8}, additional:[rack], poll_seconds:5}}, status);
  await ui.editPrimary.onclick();
  assert.equal(ui.poll_seconds.value, 8);
  ui.addUps.onclick();
  ui.connectionForm.reportValidity = () => false;
  await ui.devicePicker.children[1].onclick();
  assert.equal(ui.ups.value, "rack");
  assert.equal(ui.devicePicker.children.length, 2);
  assert.equal(ui.poll_seconds.value, "");
  assert.equal(ui.connectionsave.disabled, true);
});

test("clearing a newly promoted main UPS cannot remove it when switching devices", async () => {
  const app = dashboard(false, () => true);
  const {ui, replies} = app;
  await app.login();
  replies.push({...config, config:{nut:main, additional:[{...main, ups:"aux"}]}});
  await ui.editPrimary.onclick();
  ui.addUps.onclick();
  ui.ups.value = "rack";
  ui.connectionForm.oninput({target:ui.ups});
  await ui.makeMain.onclick();
  ui.ups.value = "";
  ui.connectionForm.oninput({target:ui.ups});
  ui.connectionForm.reportValidity = () => !!ui.ups.value;
  await ui.devicePicker.children[1].onclick();
  replies.push(dry);
  await app.poll();
  assert.equal(ui.dashboard.hidden, false);
  assert.equal(ui.devicePicker.children.length, 2);
  assert.equal(ui.deviceName.textContent, main.ups);
  assert.equal(ui.makeMain.hidden, true);
  assert.equal(ui.devicePicker.children[0]["aria-pressed"], true);
  assert.equal(ui.ups.value, "");
  assert.equal(ui.connectionsave.disabled, false);
});

test("date steps build on the pending date and roll back if navigation fails", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const end = Date.parse("2026-12-30T12:00:00Z");
  await app.login({...dry, generated_at_ms:end});
  ui.timezone.value = "UTC";
  const data = {source:"A @ office:3493", sources:[], history:[], start:end-3600000, end};
  replies.push(data);
  await ui.historyNav.onclick();
  let release;
  replies.push(new Promise(resolve => { release = resolve; }));
  const first = ui.traversal.model.jump("2026-12-29T09:45");
  assert.equal(ui.traversal.model.time.local(ui.traversal.model.start), "2026-12-29T09:45");
  await ui.traversal.model.jump("2026-12-28T09:45");
  assert.match(reads.at(-1), new RegExp("end=" + Date.parse("2026-12-28T10:45:00Z")));
  release(data);
  await first;
  assert.equal(ui.traversal.model.time.local(ui.traversal.model.start), "2026-12-30T11:00");
});

test("History holds relative jumps until the requested readings arrive and resets on disconnect", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  const end = Date.parse("2026-12-30T12:00:00Z");
  const status = {...dry, generated_at_ms:end};
  await app.login(status);
  ui.timezone.value = "UTC";
  const data = {source:"A @ office:3493", sources:["rack"], history:[], start:end-3600000, end, older:end-3600001};
  replies.push(data);
  await ui.historyNav.onclick();
  assert.equal(ui.older.disabled, false);
  let release;
  replies.push(new Promise(resolve => {release = resolve;}), data);
  ui.sourceFilter.value = "rack";
  const switchUps = ui.sourceFilter.onchange();
  assert.equal(ui.older.disabled, true);
  release({...data, source:"rack", older:end-86400000});
  await switchUps;
  assert.equal(ui.older.disabled, false);
  replies.push(new Promise(resolve => {release = resolve;}));
  const moving = ui.traversal.model.jump("2026-12-29T09:45");
  assert.equal(ui.archive["aria-busy"], "true");
  await app.poll();
  await app.login(status);
  release(data);
  await moving;
  assert.equal(ui.traversal.model.time.local(ui.traversal.model.start), "2026-12-30T11:00");
  assert.equal(ui.older.disabled, false);
  assert.equal(ui.sourceFilter.value, "rack");
  assert.equal(ui.archive["aria-busy"], undefined);
});

test("Shared Settings retains device overrides and clearing an override restores inheritance", async () => {
  const app = dashboard();
  const {ui, replies, writes} = app;
  const nut = {...main, poll_seconds:12};
  const doc = {...config, config:{...config.config, nut, poll_seconds:5}};
  await app.login();
  replies.push(doc, dry, doc);
  await ui.deviceNav.onclick();
  await ui.openShared.onclick();
  assert.equal(ui.shared.open, true);
  assert.equal(ui.sharedPoll.value, 5);
  ui.sharedPoll.value = "9";
  ui.sharedForm.oninput();
  assert.equal(ui.sharedsave.disabled, false);
  replies.push({...doc, config:{...doc.config, poll_seconds:9}}, dry);
  await ui.sharedForm.onsubmit(submit);
  assert.equal(writes[0].config.poll_seconds, 9);
  assert.equal(writes[0].config.nut.poll_seconds, 12);
  ui.deviceConnection.onclick();
  assert.equal(ui.poll_seconds.placeholder, 9);
  ui.poll_seconds.value = "";
  replies.push(doc, dry);
  await ui.connectionForm.onsubmit(submit);
  assert.equal(writes[1].config.poll_seconds, 9);
  assert.ok(!("poll_seconds" in writes[1].config.nut));
});

test("overview source changes keep events, chart and archive together and reject late responses", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const source = "rack @ office:3493";
  const rack = {...dry, ups:"rack"};
  const status = {...dry, additional:[rack]};
  await app.login(status);
  let release;
  ui.plotSource.value = source;
  replies.push(new Promise(resolve => { release = resolve; }));
  const pending = ui.plotSource.onchange();
  assert.equal(ui.allEvents.disabled, true);
  ui.plotSource.value = "A @ office:3493";
  await ui.plotSource.onchange();
  release({source, end:0, history:[{at:0, power:"low_battery", battery:11}]});
  await pending;
  assert.doesNotMatch(ui.events.innerHTML, /11%/);
  ui.plot.clientWidth = 600;
  const history = [null, 0, 22, 55, 93].map((battery, i) => ({
    battery, load:30, at:i, power:i%2 ? "online" : "on_battery"
  }));
  replies.push({source, end:5, history});
  ui.plotSource.value = source;
  await ui.plotSource.onchange();
  assert.match(reads.at(-1), /source=rack%20%40%20office%3A3493&minutes=60/);
  assert.match(ui.plot.innerHTML, /93%/);
  for (const level of ["empty","low","medium","full"]) assert.match(ui.events.innerHTML, new RegExp("battery-" + level));
  assert.equal(ui.allEvents.disabled, false);
  ui.eventSection.scrollIntoView = () => {};
  replies.push({source, end:5, start:0, sources:[], history},
    {source:"A @ office:3493", end:5, start:0, history:[]});
  await ui.allEvents.onclick();
  assert.equal(ui.sourceFilter.value, source);
  assert.equal(ui.eventDevice.value, source);
  await ui.home.onclick();
  replies.push(dry);
  await app.poll();
  assert.equal(ui.plotSource.value, "A @ office:3493");
  assert.doesNotMatch(ui.events.innerHTML, /93%/);
});

test("a Connection priority change only applies the final selection", async () => {
  const {ui, login, replies, writes} = dashboard(false, () => true);
  const additional = [1,2,3].map(backup_priority => ({...main, ups:"feed"+backup_priority, backup_priority}));
  const status = {...dry, additional:additional.map(n => ({...dry, ...n}))};
  const doc = {...config, config:{nut:main, additional, poll_seconds:5}};
  await login(status);
  replies.push(doc);
  await ui.monitorList.children[0].children[4].children[1].onclick();
  for (const rank of ["2","3","1"]) {
    ui.backupPriority.value = rank;
    ui.backupPriority.onchange();
  }
  assert.equal(ui.connectionsave.disabled, true);
  ui.backupPriority.value = "3";
  ui.backupPriority.onchange();
  await ui.makeMain.onclick();
  replies.push(doc, status);
  await ui.connectionForm.onsubmit(submit);
  assert.deepEqual(writes[0].config.additional.map(n => n.backup_priority), [undefined,2,3]);
});

test("Overview translates a pending history request without fetching it twice", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  await app.login({...dry, additional:[{...dry, ups:"rack"}]});
  ui.plotSource.value = "rack @ office:3493";
  let release;
  replies.push(new Promise(resolve => { release = resolve; }));
  const pending = ui.plotSource.onchange();
  assert.match(ui.plot.innerHTML, /Loading history…/);
  replies.push(config);
  await ui.preferences.onclick();
  ui.language.value = "es-ES";
  await ui.prefsForm.onsubmit(submit);
  const reads = app.reads.length;
  await ui.home.onclick();
  assert.equal(app.reads.length, reads);
  assert.match(ui.plot.innerHTML, /Cargando historial…/);
  release({start:0, end:60000, history:[{at:0, power:"online", load:20, battery:45}]});
  await pending;
  assert.match(ui.plot.innerHTML, /45 %/);
});

test("Overview keeps secondary readings across a language change and a failed refresh", async () => {
  const app = dashboard();
  const {ui, replies} = app;
  await app.login({...dry, additional:[{...dry, ups:"rack"}]});
  ui.plotSource.value = "rack @ office:3493";
  replies.push({start:0, end:60000, history:[{at:0, power:"online", load:20, battery:45}]});
  await ui.plotSource.onchange();
  assert.match(ui.plot.innerHTML, /45%/);
  replies.push(config);
  await ui.preferences.onclick();
  ui.language.value = "de-DE";
  await ui.prefsForm.onsubmit(submit);
  const reads = app.reads.length;
  await ui.home.onclick();
  assert.equal(app.reads.length, reads);
  assert.match(ui.plot.innerHTML, /45 %/);
  app.advance(31000);
  replies.push(new Error("NUT timed out"));
  await ui.plotSource.onchange();
  assert.match(ui.plot.innerHTML, /45 %/);
  assert.equal(ui.plotStale.textContent, catalogs["de-DE"]["History refresh failed. Showing the last available readings."]);
});

test("overview caches remote history, marks partial outages and keeps the chart through failed refreshes", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const rack = {...dry, ups:"rack", state:{power:"on_battery"}};
  const status = {...dry, additional:[rack]};
  await app.login(status);
  const page = {start:60000, end:3660000, history:[0,60000,3600000].map(at =>
    ({at, power:"on_battery", load:20, battery:45}))};
  ui.plot.clientWidth = 600;
  ui.plotSource.value = "rack @ office:3493";
  replies.push(page);
  await ui.plotSource.onchange();
  assert.match(ui.intervals.innerHTML, /at least 61 min/);
  assert.match(ui.plot.innerHTML, /45%/);
  const count = () => reads.filter(p => p.startsWith("/api/history?")).length;
  app.advance(3000);
  replies.push(status);
  await app.poll();
  assert.equal(count(), 1);
  app.advance(30000);
  await ui.plotSource.onchange();
  assert.equal(count(), 2);
  assert.match(ui.plot.innerHTML, /45%/);
  assert.doesNotMatch(ui.intervals.innerHTML, /now/);
  assert.equal(ui.plotStale.hidden, false);
  await ui.plotSource.onchange();
  assert.equal(count(), 2);
  app.advance(30000);
  replies.push(page);
  await ui.plotSource.onchange();
  assert.equal(count(), 3);
  assert.equal(ui.plotStale.hidden, true);
  ui.plotSource.value = "A @ office:3493";
  await ui.plotSource.onchange();
  assert.doesNotMatch(ui.plot.innerHTML, /45%/);
});

test("Overview edits the displayed UPS even if another session promoted a different one", async () => {
  const {ui, login, replies} = dashboard();
  await login();
  const next = {...main, ups:"B"};
  const doc = {...config, config:{nut:next, additional:[main], poll_seconds:5}};
  replies.push(doc);
  await ui.editPrimary.onclick();
  assert.equal(ui.connection.open, true);
  assert.equal(ui.ups.value, "A");
  assert.equal(ui.makeMain.hidden, false);
  ui.connectioncancel.onclick();
  await ui.home.onclick();
  replies.push({...config, config:{nut:next}}, {...dry, ...next});
  await ui.editPrimary.onclick();
  assert.equal(ui.connection.open, false);
  assert.match(ui.notice.textContent, /no longer configured/);
});

test("Edit Rules replays the last choice on one row without undoing changes on other rows", async () => {
  const {ui, login, replies} = dashboard();
  await login();
  const additional = [1,2,3,undefined].map((backup_priority, i) => ({...main, ups:"feed"+i, backup_priority}));
  replies.push({...config, config:{...config.config, additional, poll_seconds:5}});
  await ui.rules.onclick();
  const choices = ui.ruleDevices.children.slice(1).map(row => row.lastElementChild);
  const ranks = () => choices.map(choice => Number(choice.value));
  async function choose(i, values) {
    for (const value of values) {
      choices[i].value = value;
      await choices[i].onchange();
    }
  }
  await choose(0, ["2","3","1"]);
  assert.deepEqual(ranks(), [1,2,3,0]);
  assert.equal(ui.editorsave.disabled, true);
  await choose(3, ["1",""]);
  assert.deepEqual(ranks(), [1,2,3,0]);
  assert.equal(ui.editorsave.disabled, true);
  await choose(0, ["2"]);
  await choose(3, ["1","2",""]);
  assert.deepEqual(ranks(), [2,1,3,0]);
  assert.equal(ui.editorsave.disabled, false);
});

test("restoring the original main and backup disables Save even with a poll override", async () => {
  const {ui, login, replies} = dashboard(false, () => true);
  await login();
  const additional = [{...main, ups:"B", secondary:false, backup_priority:1, poll_seconds:10}];
  replies.push({...config, config:{...config.config, nut:{...main, secondary:false}, additional, poll_seconds:5}});
  await ui.rules.onclick();
  const [a,b] = ui.ruleDevices.children.map(row => row.lastElementChild);
  for (const [choice, value] of [[b,"main"], [a,"main"], [b,"1"]]) {
    choice.value = value;
    await choice.onchange();
  }
  assert.equal(ui.editorsave.disabled, true);
});

test("rotating the main role preserves original order and secondary registration on undo", async () => {
  const {ui, login, replies, writes} = dashboard(false, () => true);
  await login();
  const nut = {...main, authenticate:true, secondary:true};
  const additional = ["B","C"].map(ups => ({...main, ups, secondary:false}));
  const doc = {...config, config:{nut, additional, poll_seconds:5, shutdown:{battery_below:25}}};
  replies.push(doc);
  await ui.rules.onclick();
  const [a,b,c] = ui.ruleDevices.children.map(row => row.lastElementChild);
  for (const choice of [b,c,a]) {
    choice.value = "main";
    await choice.onchange();
  }
  assert.equal(ui.editorsave.disabled, true);
  ui.battery_below.value = 30;
  replies.push(doc, dry);
  await ui.editorForm.onsubmit(submit);
  assert.deepEqual(writes[0].config.nut, nut);
  assert.deepEqual(writes[0].config.additional, additional);
});

test("a staged main reading keeps the outage active while a backup times out", async () => {
  const app = dashboard();
  const state = {power:"on_battery", sampled_at:"1970-01-01T00:00:10Z"};
  const history = [{at:0, power:"online"}, {at:5000, power:"on_battery"}];
  await app.login({...dry, generated_at_ms:12000, history, state});
  assert.match(app.ui.intervals.innerHTML, /– now · 7 sec/);
});

test("Overview retries a lagging archive once per transition and marks stale readings", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const status = power => ({...dry, additional:[{...dry, ups:"rack",
    state:{power, sampled_at:"1970-01-01T00:00:10Z"}}]});
  const old = {start:0, end:12000, history:[{at:5000, power:"on_battery"}]};
  const current = {...old, history:[...old.history, {at:10000, power:"online"}]};
  await app.login(status("on_battery"));
  ui.plotSource.value = "rack @ office:3493";
  replies.push(old);
  await ui.plotSource.onchange();
  assert.doesNotMatch(ui.intervals.innerHTML, /now/);
  assert.equal(ui.plotStale.hidden, false);
  const count = () => reads.filter(path => path.startsWith("/api/history?")).length;
  async function poll(power, response) {
    app.advance(3000);
    replies.push(status(power));
    if (response) replies.push(response);
    await app.poll();
    await new Promise(resolve => setImmediate(resolve));
  }
  await poll("on_battery", old);
  await poll("on_battery");
  assert.equal(count(), 2);
  await poll("online", old);
  assert.equal(ui.plotStale.hidden, false);
  await poll("online", current);
  assert.equal(count(), 4);
  assert.equal(ui.plotStale.hidden, true);
  assert.match(ui.events.innerHTML, /Power restored/);
});

test("slow archives keep a continuing outage active and stop showing now immediately on recovery", async () => {
  const {ui, login, replies, poll} = dashboard();
  const status = (power, at) => ({...dry, additional:[{...dry, ups:"rack",
    state:{power, sampled_at:new Date(at).toISOString()}}]});
  const old = {start:0, end:12000, history:[{at:5000, power:"online"}, {at:10000, power:"on_battery"}]};
  await login(status("on_battery", 10000));
  ui.plotSource.value = "rack @ office:3493";
  let finish;
  replies.push(new Promise(resolve => { finish = resolve; }));
  const pending = ui.plotSource.onchange();
  replies.push(status("on_battery", 13000));
  await poll();
  finish(old);
  await pending;
  assert.match(ui.intervals.innerHTML, /now/);
  assert.equal(ui.plotStale.hidden, true);
  replies.push(status("online", 16000), new Promise(resolve => { finish = resolve; }));
  await poll();
  assert.doesNotMatch(ui.intervals.innerHTML, /now/);
  assert.equal(ui.plotStale.hidden, false);
  finish({...old, end:17000, history:[...old.history, {at:16000, power:"online"}]});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(ui.plotStale.hidden, true);
  assert.match(ui.events.innerHTML, /Power restored/);
});

test("history uses status received mid-request and retries a missing contact-loss event", async () => {
  const {ui, login, replies, poll, reads} = dashboard();
  const status = (power, sampled_at = null) => ({...dry, additional:[{...dry, ups:"rack", state:{power, sampled_at}}]});
  const old = {start:0, end:12000, history:[{at:5000, power:"online"}, {at:10000, power:"on_battery"}]};
  await login(status("on_battery", "1970-01-01T00:00:10Z"));
  ui.plotSource.value = "rack @ office:3493";
  let finish;
  replies.push(new Promise(resolve => { finish = resolve; }));
  const pending = ui.plotSource.onchange();
  replies.push(status("online", "1970-01-01T00:00:13Z"));
  await poll();
  finish(old);
  await pending;
  assert.doesNotMatch(ui.intervals.innerHTML, /now/);
  assert.equal(ui.plotStale.hidden, false);
  replies.push(status("unknown"), old);
  await poll();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(ui.plotStale.hidden, false);
  assert.match(ui.plotStale.textContent, /No current UPS reading/);
  replies.push({...old, history:[...old.history, {at:12000, power:"unknown"}]});
  await ui.plotSource.onchange();
  assert.equal(reads.filter(path => path.startsWith("/api/history?")).length, 3);
  assert.equal(ui.plotStale.hidden, true);
});

test("stale history cannot join an old battery outage to a live reading", () => {
  const window = runInNewContext(read("history.js") + "\nhistoryWindow");
  const end = 26 * 3600000, start = end - 3600000;
  const point = at => ({at, power:"on_battery"});
  const sampled = new Date(end - 1000).toISOString();
  assert.equal(window([point(0)], start, end, "on_battery").intervals.length, 0);
  const old = window([point(start + 10)], start, end, "on_battery", sampled);
  assert.equal(old.intervals[0].end, start + 10);
  assert.ok(!old.intervals[0].active);
  const live = window([point(end - 500)], start, end, "on_battery", sampled);
  assert.equal(live.intervals[0].active, true);
});

test("Add UPS keeps fetching the selected device's details until the dialog is dismissed", async () => {
  const app = dashboard();
  const {ui, replies, reads} = app;
  const rack = {...main, ups:"rack"};
  const status = {...dry, additional:[{...rack, state:{power:"online", sampled_at:1000}, variables:{"ups.model":"Rack 2200"}}]};
  await app.login(status);
  replies.push({...config, config:{nut:main, additional:[rack], poll_seconds:5}}, status, status);
  await ui.deviceNav.onclick();
  await ui.devicePicker.children[1].onclick();
  ui.addUps.onclick();
  ui.ups.value = "new";
  ui.connectionForm.oninput({target:ui.ups});
  ui.backupPriority.value = "1";
  ui.backupPriority.onchange();
  const updated = structuredClone(status);
  updated.additional[0].state.battery_percent = 43;
  replies.push(updated);
  await app.poll();
  assert.equal(ui.deviceMetrics.children[0].lastElementChild.textContent, "43%");
  assert.match(ui.backupPriority.className, /upsRole backupRole/);
  assert.equal(ui.devicePicker.children.length, 2);
  assert.equal(ui.devicePicker.children[1]["aria-pressed"], true);
  assert.equal(ui.deviceName.textContent, "rack");
  assert.equal(ui.connectionStats.textContent, "");
  assert.match(reads.at(-1), /source=rack%20%40%20office%3A3493/);
  ui.connectioncancel.onclick();
  assert.equal(ui.identity.children[1].lastElementChild.textContent, "Rack 2200");
});

test("dense chart paths preserve peaks and gaps without drawing every sample", () => {
  const draw = runInNewContext(localization + read("history.js") + "\nchart", {
    catalogs, document:{documentElement:{}, body:{childNodes:[]}},
  });
  const points = Array.from({length: 86400}, (_, at) => ({
    at, battery: 50 + at % 2, load: 20 + at % 3,
  }));
  points[101].battery = 100;
  points[102].battery = 0;
  points[103].gap = true;
  points[104].load = null;
  const svg = draw(points, [], 0, points.length, 904, String);
  const paths = [...svg.matchAll(/<path d="([^"]+)" stroke="var\(--(line|load)\)"/g)];
  const lines = color => paths.filter(m => m[2] === color).map(m => m[1]);
  assert.equal(lines("line").length, 2);
  assert.match(lines("line")[0], /,20\.00L[\d.]+,202\.00/);
  assert.equal(lines("load").length, 3);
  for (const path of [...lines("line"), ...lines("load")]) {
    assert.ok(path.split("L").length <= 4 * 801);
  }
});
