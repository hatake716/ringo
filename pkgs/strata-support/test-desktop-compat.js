// Actual adapter events/export bytes/import writes, without a model or browser.
// Run: node --test test-desktop-compat.js
"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const test = require("node:test");
const {webcrypto} = require("node:crypto");
const tick = () => new Promise(resolve => setImmediate(resolve));

function fixture(native = true) {
  const nodes = new Map(), calls = [], attached = [], notices = [], saved = [], timers = [];
  class Element {
    constructor(tag) { this.tagName = tag.toUpperCase(); this.children = []; this.style = {}; this.dataset = {}; this.events = {}; this.disabled = false; this.classList = {toggle() {}, remove() {}}; }
    set id(value) { this._id = value; nodes.set(value, this); }
    get id() { return this._id; }
    appendChild(child) { this.children.push(child); return child; }
    append(...children) { this.children.push(...children); }
    remove() {}
    focus() {}
    setAttribute() {}
    querySelectorAll() { return []; }
    addEventListener(name, fn) { this.events[name] = fn; }
    showModal() { this.close("restore"); }
    close(value) { this.returnValue = value; this.onclose?.(); }
    click() { this.onclick?.(); }
  }
  class Anchor extends Element {
    constructor() { super("a"); this.href = ""; this.download = ""; }
    click() { this.browserClicks = (this.browserClicks || 0) + 1; }
  }
  class Reader {
    readAsDataURL(blob) { blob.arrayBuffer().then(data => { this.result = `data:${blob.type};base64,${Buffer.from(data).toString("base64")}`; this.onload(); }); }
  }
  const get = id => { if (!nodes.has(id)) { const node = new Element("div"); node.id = id; } return nodes.get(id); };
  const listeners = {}, document = {body: new Element("body"), createElement: tag => tag === "a" ? new Anchor() : new Element(tag),
    getElementById: get, querySelector: () => get("about"), addEventListener(name, fn) { this[name] = fn; }};
  const window = {addEventListener(name, fn) { (listeners[name] ||= []).push(fn); }, dispatchEvent(event) { for (const fn of listeners[event.type] || []) fn(event); }};
  window.parent = native ? {} : window;
  const storage = new Map([["strata.apikey", JSON.stringify("secret-should-not-copy")]]);
  const defaults = {thinking: "high", temperature: 1, top_p: .95, top_k: 20, max: "", seed: "", show: true, esp: true, mcp: true};
  const context = {window, document, location: {pathname: native ? "/local/" : "/", origin: "http://127.0.0.1:47831"},
    HTMLAnchorElement: Anchor, File, Blob, FileReader: Reader, Buffer, crypto: webcrypto, TextEncoder,
    URL: {createObjectURL: () => "blob:test", revokeObjectURL() {}},
    CustomEvent: class { constructor(type, options) { this.type = type; this.detail = options.detail; } },
    MutationObserver: class { observe() {} }, setTimeout: callback => { timers.push(callback); },
    headers: () => ({"Content-Type": "application/json"}), renderAbout() {}, facts: (el, rows) => { context.factsRows = rows; },
    addFiles: files => attached.push(...files), toast: (...args) => notices.push(args),
    localStorage: {getItem: key => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value)},
    DEFAULTS: defaults, settings: {...defaults}, busy: false, setTheme() {},
    store: {set: (key, value) => storage.set("strata." + key, JSON.stringify(value))},
    fetch: async (url, init = {}) => {
      calls.push({url, init});
      if (url === "desktop/download") return {ok: true, json: async () => ({saved: true, path: "/Downloads/export.json"})};
      if (url.startsWith("/api/app/drop/")) return {ok: true, blob: async () => new Blob(["const 日本語 = true;\n"])};
      if (url === "blob:test") return {ok: true, blob: async () => new Blob(["# 日本語の会話\n"], {type: "text/markdown"})};
      if (url === "chat-history") return {ok: true, json: async () => ({chats: [{id: "existing-id"}]})};
      if (url === "chat-history/existing-id") return {ok: true, json: async () => ({title: "保存済み", messages: [{role: "user", text: "日本語", images: [{name: "picture.png", url: "data:image/png;base64,aA=="}]}, {role: "assistant", text: "回答", reasoning: "考える", tools: [{result: "結果"}]}], workspace: "/home/me/仕事", created_at: 100})};
      if (url.startsWith("chat-history/") && init.method === "PUT") return {ok: true, json: async () => ({revision: 1})};
      throw new Error("Unexpected fetch " + url);
    }};
  window.strataHistory = {ready: true, readyPromise: Promise.resolve(), flush: async () => true, retry: async () => {}};
  window.strataSaveFile = async (blob, name) => { saved.push({blob, name}); };
  vm.createContext(context);
  return {context, get, calls, attached, notices, saved, storage, window, document,
    load(name) { vm.runInContext(fs.readFileSync(path.join(__dirname, name), "utf8"), context, {filename: name}); },
    transferNodes() { const box = get("data-transfer"); return {exportButton: box.children[2].children[0], importButton: box.children[2].children[1], file: box.children[3], status: box.children[4]}; }};
}

test("only same-origin parent native drops become actual Files, through the one-use host endpoint", async () => {
  const f = fixture(); f.load("desktop-compat.js");
  const id = "12345678-1234-4234-8234-123456789abc", data = {type: "strata:native-drop", detail: [{id, name: "日本語.js", type: "application/octet-stream"}]};
  f.window.dispatchEvent({type: "message", source: {}, origin: f.context.location.origin, data});
  f.window.dispatchEvent({type: "message", source: f.window.parent, origin: "https://foreign.test", data});
  await tick(); assert.equal(f.calls.length, 0);
  f.window.dispatchEvent({type: "message", source: f.window.parent, origin: f.context.location.origin, data});
  await tick(); await tick();
  assert.equal(f.calls.length, 1); assert.equal(f.calls[0].url, "/api/app/drop/" + id);
  assert.equal(f.attached[0].name, "日本語.js"); assert.equal(await f.attached[0].text(), "const 日本語 = true;\n");
});

test("detached Markdown download in native frame saves actual UTF-8 bytes with completion feedback", async () => {
  const f = fixture(); f.load("desktop-compat.js");
  const anchor = f.document.createElement("a"); anchor.href = "blob:test"; anchor.download = "conversation.md"; anchor.click();
  await tick(); await tick();
  const call = f.calls.find(c => c.url === "desktop/download"); assert(call);
  const payload = JSON.parse(call.init.body);
  assert.equal(payload.name, "conversation.md"); assert.equal(Buffer.from(payload.data, "base64").toString(), "# 日本語の会話\n");
  assert.equal(anchor.browserClicks, undefined); assert(f.notices.some(n => n[2] === "/Downloads/export.json"));
});

test("native binary-labeled images regain picker MIME types while text code keeps its extension", async () => {
  const f = fixture(); f.load("desktop-compat.js");
  const id = "12345678-1234-4234-8234-123456789abc";
  f.window.dispatchEvent({type: "strata:native-drop", detail: [{id, name: "photo.AVIF", type: "application/octet-stream"}, {id: "12345678-1234-4234-8234-123456789abd", name: "source.kt", type: "application/octet-stream"}]});
  await tick(); await tick();
  assert.equal(f.attached[0].type, "image/avif"); assert.equal(f.attached[1].name, "source.kt");
  assert.equal(f.attached[1].type, "application/octet-stream");
});

test("ordinary browser keeps normal downloads, and native API addresses use the model service", () => {
  const browser = fixture(false); browser.load("desktop-compat.js");
  const anchor = browser.document.createElement("a"); anchor.href = "blob:test"; anchor.download = "chat.md"; anchor.click();
  assert.equal(anchor.browserClicks, 1); assert.equal(browser.calls.length, 0);
  const native = fixture(); native.load("desktop-compat.js"); native.context.renderAbout({model: "IQ3_S"});
  assert.equal(native.context.factsRows[0][1], "http://127.0.0.1:8080/v1");
});

test("portable export preserves images, reasoning, tools and workspace, while excluding the API key", async () => {
  const f = fixture(false); f.load("data-transfer.js");
  await f.transferNodes().exportButton.onclick();
  const text = await f.saved[0].blob.text(), data = JSON.parse(text);
  assert(!text.includes("secret-should-not-copy")); assert(!Object.hasOwn(data.settings, "apikey"));
  assert.equal(data.chats[0].workspace, "/home/me/仕事"); assert.equal(data.chats[0].messages[1].reasoning, "考える");
  assert.equal(data.chats[0].messages[1].tools[0].result, "結果"); assert.equal(data.chats[0].messages[0].images[0].url, "data:image/png;base64,aA==");
});

test("migration preserves valid zero/default and wider server sampling values without slider restrictions", async () => {
  for (const values of [{seed: "0", max: "", top_k: 0, temperature: 2, top_p: .01},
                        {seed: 0, max: "-1", top_k: 128, temperature: 0, top_p: 1}]) {
    const f = fixture(false); Object.assign(f.context.settings, values); f.load("data-transfer.js");
    await f.transferNodes().exportButton.onclick();
    assert.equal(f.saved.length, 1);
    const backup = JSON.parse(await f.saved[0].blob.text());
    for (const [key, value] of Object.entries(values)) assert.equal(backup.settings.sampling[key], value);
    f.transferNodes().file.files = [new File([JSON.stringify(backup)], "backup.json")];
    await f.transferNodes().file.onchange();
    const stored = JSON.parse(f.storage.get("strata.sampling"));
    for (const [key, value] of Object.entries(values)) assert.equal(stored[key], value);
  }
});

test("restore validates whole backup before writes and restores to fresh IDs without touching credentials", async () => {
  const f = fixture(false); f.load("data-transfer.js");
  const {file} = f.transferNodes();
  const backup = {format: "strata-webui-backup", version: 1, settings: {theme: "dark", apikey: "do-not-import"}, chats: [{title: "Imported", messages: [{role: "user", text: "Keep me"}], workspace: "/tmp/project"}]};
  file.files = [new File([JSON.stringify(backup)], "backup.json")]; await file.onchange();
  const writes = f.calls.filter(c => c.init.method === "PUT"); assert.equal(writes.length, 1);
  assert.match(writes[0].url, /^chat-history\/[0-9a-f-]{36}$/); assert.notEqual(writes[0].url, "chat-history/existing-id");
  assert.equal(JSON.parse(writes[0].init.body).revision, 0); assert.equal(f.storage.get("strata.theme"), "dark");
  assert.equal(JSON.parse(f.storage.get("strata.apikey")), "secret-should-not-copy");
  const bad = fixture(false); bad.load("data-transfer.js"); backup.chats.push({title: "Bad", messages: [{role: "invalid"}]});
  bad.transferNodes().file.files = [new File([JSON.stringify(backup)], "bad.json")]; await bad.transferNodes().file.onchange();
  assert.equal(bad.calls.length, 0); assert(bad.notices.some(n => n[0] === "error"));
});
