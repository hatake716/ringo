// Full history controller with deterministic local/server storage. Run with
// node --test test-workspace-history.js; no production conversations are used.
const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const source = fs.readFileSync(path.join(__dirname, "chat-history.js"), "utf8");
const clone = value => value === undefined ? undefined : JSON.parse(JSON.stringify(value));

function storage() {
  const localStorage = {};
  Object.defineProperties(localStorage, {
    getItem: {value(key) { return localStorage[key] ?? null; }},
    setItem: {value(key, value) { localStorage[key] = String(value); }},
    removeItem: {value(key) { delete localStorage[key]; }}
  });
  return {localStorage, stores: {conversations: new Map(), pending: new Map()}, server: new Map(), offline: false};
}

async function fixture(state = storage(), {lanHttp = false, coarse = false, legacy = []} = {}) {
  const nodes = new Map(), restored = [], notices = [], events = {}, documentEvents = {};
  const node = id => {
    if (!nodes.has(id)) nodes.set(id, {
      dataset: {}, value: "", disabled: false, firstChild: null,
      append() {}, appendChild() {}, prepend() {}, after() {},
      replaceChildren() {}, setAttribute() {}, querySelectorAll() { return []; },
      focus() { this.focusCount = (this.focusCount || 0) + 1; }, classList: {add() {}}
    });
    return nodes.get(id);
  };
  let bootResolve;
  const boot = new Promise(resolve => { bootResolve = resolve; });
  const db = {
    objectStoreNames: {contains: () => true}, close() {},
    transaction(name) {
      const map = state.stores[name];
      const transaction = {objectStore() {
        return {
          getAll() { return {result: clone([...map.values()])}; },
          get(key) { const request = {result: clone(map.get(key))}; queueMicrotask(() => request.onsuccess?.()); return request; },
          put(record) { map.set(name === "pending" ? record._pendingKey : record.id, clone(record)); return {}; },
          delete(key) { map.delete(key); return {}; }
        };
      }};
      setImmediate(() => transaction.oncomplete?.());
      return transaction;
    }
  };
  const context = {
    window: {
      strataHistoryBoot: boot, strataHistoryBootResolve: bootResolve,
      strataWorkspace: {restore(value) { restored.push(value); }, busy() {}},
      addEventListener(name, handler) { events[name] = handler; }
    },
    document: {createElement() { return node(crypto.randomUUID()); }, getElementById: node,
      querySelector: node, addEventListener(name, handler) { documentEvents[name] = handler; }, body: node("body")},
    localStorage: state.localStorage,
    indexedDB: {open() { const request = {result: db}; queueMicrotask(() => request.onsuccess()); return request; }},
    fetch: async (url, options = {}) => {
      if (state.offline) throw new Error("offline");
      const id = url.split("/")[1], method = options.method || "GET";
      let result, status = 200;
      if (method === "GET") {
        result = id ? state.server.get(id) : {chats: [...state.server.values()].map(({messages, ...summary}) => summary)};
        if (!result) { status = 404; result = {error: {message: "not found"}}; }
      } else if (method === "PUT") {
        const payload = JSON.parse(options.body), prior = state.server.get(id);
        if ((prior?.revision || 0) !== payload.revision) { status = 409; result = {error: {message: "conflict"}, current: prior}; }
        else {
          result = {id, ...payload, revision: payload.revision + 1, created_at: prior?.created_at || Date.now(),
            updated_at: Date.now(), message_count: payload.messages.length, preview: ""};
          state.server.set(id, clone(result));
        }
      } else throw new Error("unexpected method " + method);
      return {ok: status < 300, status, async json() { return clone(result); }};
    },
    crypto: lanHttp ? {getRandomValues: crypto.webcrypto.getRandomValues.bind(crypto.webcrypto)} : crypto.webcrypto,
    AbortController, TextEncoder, Date, JSON, Map,
    setTimeout, clearTimeout, setInterval() {}, matchMedia(query) { return {matches: query.includes("coarse") ? coarse : true}; },
    innerWidth: 1200, messages: clone(legacy), attachments: [], headers() { return {}; },
    renderChat() {}, renderAttachments() {}, autosize() {}, toast(...args) { notices.push(args); }
  };
  vm.createContext(context); vm.runInContext(source, context);
  await boot;
  return {api: context.window.strataHistory, state, node, context, restored, notices, events, documentEvents};
}

test("an empty chat selection persists, reloads, and new chats start at default", async () => {
  const f = await fixture();
  assert.equal(await f.api.setWorkspace("/tmp/日本語の作業"), true);
  const id = f.api.currentId;
  assert.deepEqual(f.state.server.get(id).messages, []);
  assert.equal(f.state.server.get(id).workspace, "/tmp/日本語の作業");
  const reloaded = await fixture(f.state);
  assert.equal(reloaded.api.currentId, id);
  assert.equal(reloaded.api.workspace, "/tmp/日本語の作業");
  assert.equal(reloaded.restored.at(-1), "/tmp/日本語の作業");
  await reloaded.node("history-new").onclick();
  assert.notEqual(reloaded.api.currentId, id);
  assert.equal(reloaded.api.workspace, null);
  assert.equal(reloaded.restored.at(-1), null);
  assert.equal(f.state.server.get(id).workspace, "/tmp/日本語の作業");
});

test("generation prevents workspace changes and explicit default clears a saved choice", async () => {
  const f = await fixture();
  await f.api.setWorkspace("/tmp/first");
  f.api.busy(true);
  assert.equal(await f.api.setWorkspace("/tmp/second"), false);
  assert.equal(f.api.workspace, "/tmp/first");
  f.api.busy(false);
  assert.equal(await f.api.setWorkspace(null), true);
  assert.equal(f.state.server.get(f.api.currentId).workspace, null);
});

test("offline folder-only changes report failure and survive reload for durable retry", async () => {
  const f = await fixture();
  f.state.offline = true;
  assert.equal(await f.api.setWorkspace("/tmp/pending"), false);
  assert.match(f.notices.at(-1)[2], /保存できていません/);
  assert.equal(f.state.server.size, 0);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal([...f.state.stores.pending.values()][0].workspace, "/tmp/pending");
  f.events.pagehide();
  await new Promise(resolve => setImmediate(resolve));
  f.state.offline = false;
  const reloaded = await fixture(f.state);
  assert.equal(reloaded.api.workspace, "/tmp/pending");
  assert.equal(f.state.server.get(reloaded.api.currentId).workspace, "/tmp/pending");
  assert.equal(f.state.stores.pending.size, 0);
});

test("folder-only revision conflicts retain both chat copies with their own folders", async () => {
  const f = await fixture();
  await f.api.setWorkspace("/tmp/original");
  const id = f.api.currentId, remote = f.state.server.get(id);
  remote.workspace = "/tmp/other-tab"; remote.revision++;
  assert.equal(await f.api.setWorkspace("/tmp/this-tab"), true);
  assert.notEqual(f.api.currentId, id);
  assert.equal(f.state.server.get(id).workspace, "/tmp/other-tab");
  assert.equal(f.state.server.get(f.api.currentId).workspace, "/tmp/this-tab");
  assert.equal(f.restored.at(-1), "/tmp/this-tab");
});

test("recovery keeps two empty pending chats when only their workspace differs", async () => {
  const state = storage(), id = crypto.randomUUID();
  for (const [index, workspace] of ["/tmp/offline-one", "/tmp/offline-two"].entries()) {
    const record = {id, title: "新しいチャット", messages: [], workspace, revision: 0,
      updated_at: index + 1, created_at: 1, dirty: true, _pendingKey: id + ":tab-" + index};
    state.stores.pending.set(record._pendingKey, record);
  }
  await fixture(state);
  assert.deepEqual([...state.server.values()].map(record => record.workspace).sort(), ["/tmp/offline-one", "/tmp/offline-two"]);
});

test("first message names an empty chat that already saved its selected folder", async () => {
  const f = await fixture();
  await f.api.setWorkspace("/tmp/named-later");
  f.context.messages = [{role: "user", text: "ここにプロジェクトを作成"}];
  f.api.changed(true);
  await f.api.retry();
  assert.equal(f.state.server.get(f.api.currentId).title, "ここにプロジェクトを作成");
  assert.equal(f.state.server.get(f.api.currentId).workspace, "/tmp/named-later");
});

test("viewing then leaving an unchanged chat in a second tab does not revise it or create a conflict", async () => {
  const first = await fixture();
  await first.api.setWorkspace("/tmp/chat-a");
  first.context.messages = [{role: "user", text: "最初の会話"}, {role: "assistant", text: "準備しました"}];
  first.api.changed(true); await first.api.retry();
  const firstId = first.api.currentId, revision = first.state.server.get(firstId).revision;
  const second = await fixture(first.state);
  assert.equal(second.api.currentId, firstId);
  second.context.document.hidden = true;
  second.documentEvents.visibilitychange();
  await second.api.flush();
  second.events.pagehide();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(first.state.server.get(firstId).revision, revision);
  assert.equal(first.state.stores.pending.size, 0);
  assert.equal(Object.keys(first.state.localStorage).filter(key => key.startsWith("strata.history.recovery")).length, 0);
  await second.node("history-new").onclick();
  assert.equal(await second.api.setWorkspace("/tmp/chat-b"), true);
  assert.equal(first.state.server.get(firstId).revision, revision);
  first.context.messages.push({role: "user", text: "作業を続けて"});
  first.api.changed(true); await first.api.retry();
  assert.equal(first.api.currentId, firstId);
  assert.equal(first.state.server.size, 2);
  assert.equal(first.state.server.get(firstId).revision, revision + 1);
  assert.equal(first.state.server.get(firstId).workspace, "/tmp/chat-a");
  assert.equal(first.state.server.get(second.api.currentId).workspace, "/tmp/chat-b");
  assert.equal(first.notices.some(args => args[2].includes("重なった")), false);
});

test("streaming markers and final fragments remain durable despite no-op save suppression", async () => {
  const f = await fixture();
  await f.api.setWorkspace("/tmp/streaming");
  f.context.messages = [{role: "user", text: "作業して"}, {role: "assistant", text: "途中"}];
  f.api.busy(true); f.api.changed(true); await f.api.retry();
  const id = f.api.currentId, revision = f.state.server.get(id).revision;
  assert.equal(f.state.server.get(id).messages.at(-1)._historyStreaming, true);
  f.context.document.hidden = true; f.documentEvents.visibilitychange();
  await f.api.flush();
  assert.equal(f.state.server.get(id).revision, revision);
  f.context.messages.at(-1).text = "途中から最後まで";
  f.events.pagehide();
  const emergency = Object.keys(f.state.localStorage).find(key => key.startsWith("strata.history.recovery"));
  assert.equal(JSON.parse(f.state.localStorage[emergency]).messages.at(-1).text, "途中から最後まで");
  f.api.busy(false); f.api.changed(true); await f.api.retry();
  const saved = f.state.server.get(id);
  assert.equal(saved.messages.at(-1).text, "途中から最後まで");
  assert.equal(saved.messages.at(-1)._historyStreaming, undefined);
  assert.equal(saved.workspace, "/tmp/streaming");
});

test("LAN HTTP initializes history with random v4 UUIDs and saves the server PC workspace", async () => {
  const f = await fixture(storage(), {lanHttp: true, coarse: true});
  assert.equal(f.api.ready, true);
  const ids = new Set();
  for (let i = 0; i < 16; i++) {
    assert.match(f.api.currentId, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    ids.add(f.api.currentId);
    await f.node("history-new").onclick();
  }
  assert.equal(ids.size, 16);
  assert.equal(f.node("input").focusCount || 0, 0);
  assert.equal(await f.api.setWorkspace("/etc/nixos"), true);
  f.context.messages = [{role: "user", text: "スマートフォンからこの PC で作業"}];
  f.api.changed(true); await f.api.retry();
  const saved = f.state.server.get(f.api.currentId);
  assert.equal(saved.workspace, "/etc/nixos");
  assert.equal(saved.messages[0].text, "スマートフォンからこの PC で作業");
  const restored = await fixture(f.state, {lanHttp: true, coarse: true});
  assert.equal(restored.api.currentId, f.api.currentId);
  assert.equal(restored.api.workspace, "/etc/nixos");
});

test("SHA-256 HTTP fallback matches standard digest across padding boundaries and UTF-8", () => {
  const start = source.indexOf("  function historyDigest(bytes) {");
  const end = source.indexOf("  async function migrationRecord(list) {", start);
  const context = {}; vm.createContext(context); vm.runInContext(source.slice(start, end), context);
  for (const value of ["", "abc", "日本語😀", ...[55, 56, 63, 64, 65, 1000, 65536].map(length => "a".repeat(length))]) {
    const bytes = new TextEncoder().encode(value);
    assert.equal(Buffer.from(context.historyDigest(bytes)).toString("hex"), crypto.createHash("sha256").update(bytes).digest("hex"));
  }
});

test("LAN HTTP migrates legacy chats with the same identity as localhost and keeps the saved marker", async () => {
  const legacy = [{role: "user", text: "日本語の会話 😀"}, {role: "assistant", text: "保存した内容です"}];
  const local = await fixture(storage(), {legacy});
  const remote = await fixture(storage(), {lanHttp: true, legacy});
  assert.equal(remote.api.ready, true);
  assert.equal(remote.api.currentId, local.api.currentId);
  assert.deepEqual(remote.state.server.get(remote.api.currentId).messages, legacy);
  assert.equal(remote.state.localStorage["strata.history.migrated." + remote.api.currentId], "saved");
  const reloaded = await fixture(remote.state, {lanHttp: true, legacy});
  assert.equal(reloaded.api.currentId, remote.api.currentId);
  assert.equal(remote.state.server.size, 1);
});
