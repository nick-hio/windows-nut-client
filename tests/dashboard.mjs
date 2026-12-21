// Exercise the embedded dashboard with controlled network responses and time.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const read = (file) => readFileSync(new URL("../client/static/" + file, import.meta.url), "utf8");
const submit = { preventDefault() {} };
const dry = { dry_run: true, action: "idle", state: { power: "online" } };
const config = { revision: "a", yaml: "original", config: { nut: {}, shutdown: { dry_run: false } } };

function dashboard() {
  const ui = {};
  for (const [, id] of read("index.html").matchAll(/id="([^"]+)"/g)) {
    ui[id] = {
      style: {}, classList: { toggle() {} }, add() {}, open: false,
      showModal() { this.open = true; },
      close() { this.open = false; },
      replaceChildren() { this.firstChild = null; },
      append(child) { this.firstChild = child; },
    };
  }
  let poll, tick, now = 0;
  const replies = [];
  runInNewContext(read("app.js"), {
    document: {
      getElementById: (id) => ui[id],
      createElement: () => ({ setAttribute() {} }),
    },
    Option: function () {},
    AbortSignal,
    performance: { now: () => now },
    setTimeout(fn) { poll = fn; },
    clearTimeout() { poll = undefined; },
    setInterval(fn) { tick = fn; },
    clearInterval() { tick = undefined; },
    async fetch() {
      const data = await replies.shift();
      if (!data) throw Error("Disconnected");
      return { ok: true, json: () => data };
    },
  });
  return {
    ui, replies,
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
