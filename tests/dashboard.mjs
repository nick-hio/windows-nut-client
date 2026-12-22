// Exercise the embedded dashboard with controlled network responses and time.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const read = (file) => readFileSync(new URL("../client/static/" + file, import.meta.url), "utf8");
const submit = { preventDefault() {} };
const dry = { dry_run: true, action: "idle", state: { power: "online" } };
const config = {
  revision: "a", yaml: "original", config: { nut: {}, shutdown: { dry_run: false } },
  status: { dry_run: false, action: "idle", state: { power: "unknown" } },
};

function dashboard() {
  const ui = {};
  for (const [, id] of read("index.html").matchAll(/id="([^"]+)"/g)) {
    ui[id] = {
      style: {}, classList: { toggle() {} }, add() {}, open: false,
      showModal() { this.open = true; },
      close() { this.open = false; },
      children: [],
      replaceChildren() { this.firstChild = null; this.children = []; },
      append(child) { this.firstChild ??= child; this.children.push(child); },
      querySelectorAll() { return this.children.map((child) => child.input ?? child); },
    };
  }
  let poll, tick, now = 0;
  const replies = [], writes = [];
  runInNewContext(read("app.js"), {
    document: {
      getElementById: (id) => ui[id],
      createElement: () => ({
        setAttribute() {},
        append(input) { this.input = input; },
        prepend(input) { this.input = input; },
        get valueAsNumber() { return Number(this.value); },
      }),
    },
    Option: function () {},
    AbortSignal,
    performance: { now: () => now },
    Date: { now: () => now },
    setTimeout(fn) { poll = fn; },
    clearTimeout() { poll = undefined; },
    setInterval(fn) { tick = fn; },
    clearInterval() { tick = undefined; },
    async fetch(path, options) {
      if (options.body) writes.push(JSON.parse(options.body));
      const data = await replies.shift();
      if (!data) throw Error("Disconnected");
      return { ok: true, json: () => data };
    },
  });
  return {
    ui, replies, writes,
    login(data = dry) {
      ui.token.value = "test";
      replies.push(data);
      return ui.login.onsubmit(submit);
    },
    poll: () => poll(),
    advance(ms) { now += ms; tick?.(); },
  };
}

test("a delayed update cannot restore dry run after a live save", async () => {
  const app = dashboard();
  await app.login();
  let release;
  app.replies.push(new Promise((resolve) => { release = resolve; }));
  const old = app.poll();
  app.replies.push(config, config, { ...dry, dry_run: false });
  await app.ui.settings.onclick();
  await app.ui.edit.onsubmit(submit);
  release(dry);
  await old;
  assert.equal(app.ui.mode.textContent, "Live");
});

test("disconnect ignores delayed editor loads and preserves an open draft", async () => {
  const app = dashboard();
  await app.login();
  let release;
  app.replies.push(new Promise((resolve) => { release = resolve; }));
  const load = app.ui.settings.onclick();
  await app.poll();
  release(config);
  await load;
  assert.equal(app.ui.editor.open, false);
  await app.login();
  app.replies.push(config);
  await app.ui.settings.onclick();
  app.ui.fields.firstChild.value = "draft";
  await app.poll();
  assert.equal(app.ui.editor.open, false);
  await app.login();
  assert.equal(app.ui.editor.open, true);
  assert.equal(app.ui.fields.firstChild.value, "draft");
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
  const login = app.login({ ...dry, action: "pending", remaining_seconds: 8, generated_at_ms: 5000 });
  app.advance(6000);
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
    await app.ui.settings.onclick();
    let release;
    app.replies.push(new Promise((resolve) => { release = resolve; }));
    const save = app.ui.edit.onsubmit(submit);
    await app.poll();
    const live = { ...dry, dry_run: false };
    if (reconnectFirst) {
      await app.login();
      app.replies.push(live);
    }
    release(config);
    await save;
    if (!reconnectFirst) await app.login(live);
    assert.equal(app.ui.editor.open, false);
    assert.equal(app.ui.mode.textContent, "Live");
  }
});

test("rule editing keeps disabled limits null and enforces the contact-loss minimum", async () => {
  const app = dashboard();
  await app.login();
  const settings = { ...config, config: { poll_seconds: 5, shutdown: {
    dry_run: true, force: false, battery_below: 20, delay_seconds: 30,
  } } };
  app.replies.push(settings, config, dry);
  await app.ui.rules.onclick();
  const inputs = Object.fromEntries(app.ui.fields.querySelectorAll().map((i) => [i.name, i]));
  assert.equal(inputs.contact_loss_seconds.min, 10);
  assert.equal(inputs.delay_seconds.required, true);
  inputs.battery_below.value = "24";
  await app.ui.edit.onsubmit(submit);
  assert.equal(app.writes[0].config.shutdown.battery_below, 24);
  assert.equal(app.writes[0].config.shutdown.contact_loss_seconds, null);
  assert.equal(app.writes[0].config.shutdown.force, false);
});

test("a save during reauthentication invalidates the pre-save login status", async () => {
  const app = dashboard();
  await app.login();
  app.replies.push(config);
  await app.ui.settings.onclick();
  let completeSave, completeLogin;
  app.replies.push(new Promise((resolve) => { completeSave = resolve; }));
  const save = app.ui.edit.onsubmit(submit);
  await app.poll();
  const login = app.login(new Promise((resolve) => { completeLogin = resolve; }));
  app.replies.push({ ...dry, dry_run: false });
  completeSave(config);
  await save;
  assert.equal(app.ui.overview.hidden, true);
  completeLogin(dry);
  await login;
  assert.equal(app.ui.overview.hidden, false);
  assert.equal(app.ui.editor.open, false);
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
  await app.ui.settings.onclick();
  let commit, respond;
  app.replies.push(new Promise((resolve) => { commit = resolve; }));
  const save = app.ui.edit.onsubmit(submit);
  await app.poll();
  await app.login();
  app.replies.push(new Promise((resolve) => { respond = resolve; }));
  commit(config);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(app.ui.editor.open, false);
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
    await app.ui.settings.onclick();
    app.ui.fields.firstChild.value = "draft";
    let fail;
    app.replies.push(new Promise((_, reject) => { fail = reject; }));
    const save = app.ui.edit.onsubmit(submit);
    await app.poll();
    if (reconnectFirst) await app.login();
    fail(new Error("Save failed"));
    await save;
    if (!reconnectFirst) await app.login();
    assert.equal(app.ui.editor.open, true);
    assert.equal(app.ui.fields.firstChild.value, "draft");
    assert.equal(app.ui.problem.textContent, "Save failed");
    assert.equal(app.ui.save.disabled, false);
  }
});

test("saving blocks dismissal and duplicate submissions until the request settles", async () => {
  for (const success of [true, false]) {
    const app = dashboard();
    const { editor, edit, save, cancel, close, problem } = app.ui;
    await app.login();
    app.replies.push(config);
    await app.ui.settings.onclick();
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
      assert.equal(retryEscape.defaultPrevented, false);
      cancel.onclick();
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
  const inputs = app.ui.fields.querySelectorAll();
  assert.deepEqual(inputs.map((input) => input.name), ["keep_running_on_close", "power_api_enabled"]);
  for (const input of inputs) {
    assert.equal(input.checked, true);
    input.checked = false;
  }
  await app.ui.edit.onsubmit(submit);
  assert.deepEqual(app.writes[0], { revision: "a", config: {
    ...config.config, keep_running_on_close: false, power_api_enabled: false,
  } });
  app.replies.push({ ...app.writes[0], desktop: true });
  await app.ui.preferences.onclick();
  for (const input of app.ui.fields.querySelectorAll()) assert.equal(input.checked, false);
});

test("a boot task only offers preferences that apply without a desktop", async () => {
  const app = dashboard();
  await app.login();
  app.replies.push({ ...config, desktop: false });
  await app.ui.preferences.onclick();
  assert.deepEqual(app.ui.fields.querySelectorAll().map((i) => i.name), ["power_api_enabled"]);
});

test("a YAML preference save shows the continuing countdown before the next poll", async () => {
  const app = dashboard();
  const status = { ...dry, action: "pending", remaining_seconds: 12, state: { power: "on_battery" } };
  await app.login(status);
  let finish;
  app.replies.push(config, { ...config, status: { ...status, remaining_seconds: 9 } },
    new Promise((resolve) => { finish = resolve; }));
  await app.ui.settings.onclick();
  app.ui.fields.firstChild.value = "power_api_enabled: false";
  const save = app.ui.edit.onsubmit(submit);
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(app.ui.power.textContent, "On battery");
  assert.equal(app.ui.action.textContent, "Pending · 9s");
  app.advance(1000);
  assert.equal(app.ui.action.textContent, "Pending · 8s");
  finish(dry);
  await save;
});
