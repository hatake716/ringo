// Event regressions for viewport fitting and status disclosure. No browser,
// production chats, model, or screenshots are needed for these state checks.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const source = fs.readFileSync(path.join(__dirname, "mobile.js"), "utf8");

function fixture({mobile = true, height = 740, scale = 1, visual = true, profile = "loaded", contextState = "ready"} = {}) {
  const nodes = new Map(), frames = new Map(), attributes = new Map();
  let nextFrame = 0, observer;
  class Element {
    constructor(tag = "div") { this.tagName = tag; this.childNodes = []; this.dataset = {}; this.events = {}; this.open = false; }
    set id(value) { this._id = value; nodes.set(value, this); }
    get id() { return this._id; }
    appendChild(node) { this.childNodes.push(node); }
    before(node) { this.previous = node; }
    setAttribute(name, value) { (this.attributes ||= {})[name] = value; }
    addEventListener(name, handler) { this.events[name] = handler; }
  }
  const byId = id => { if (!nodes.has(id)) { const node = new Element(); node.id = id; } return nodes.get(id); };
  const root = {dataset: {}, style: {setProperty(name, value) { attributes.set(name, value); }, removeProperty(name) { attributes.delete(name); }}};
  const query = {matches: mobile, events: {}, addEventListener(name, handler) { this.events[name] = handler; }};
  const visible = {height, scale, offsetTop: 0, events: {}, addEventListener(name, handler) { this.events[name] = handler; }};
  const window = {innerHeight: height, events: {}, visualViewport: visual ? visible : undefined,
    addEventListener(name, handler) { this.events[name] = handler; }};
  byId("system-profile").dataset.state = profile;
  byId("context-compaction").dataset.state = contextState;
  const sandbox = {
    window, document: {documentElement: root, getElementById: id => nodes.get(id) || byId(id), createElement: tag => new Element(tag)},
    matchMedia: () => query,
    MutationObserver: class { constructor(callback) { this.callback = callback; observer = this; } observe() {} },
    requestAnimationFrame(callback) { const id = ++nextFrame; frames.set(id, callback); return id; },
    cancelAnimationFrame(id) { frames.delete(id); }
  };
  vm.runInNewContext(source, sandbox);
  const details = byId("composer-status"), summary = details.childNodes[0];
  const api = {
    details, summary, window, visible, attributes, frames, root, byId,
    flush() { const pending = [...frames.values()]; frames.clear(); pending.forEach(callback => callback()); },
    viewport(height, scale = visible.scale) { visible.height = height; visible.scale = scale; visible.events.resize?.(); },
    resize(mobile) { query.matches = mobile; query.events.change?.({matches: mobile}); },
    toggle(open) { details.open = open; details.events.toggle?.({newState: open ? "open" : "closed"}); },
    state(id, value) { byId(id).dataset.state = value; observer.callback(); }
  };
  api.flush();
  return api;
}

test("software keyboard resizes the layout and restores full height after dismissal", () => {
  const f = fixture();
  assert.equal(f.attributes.get("--strata-viewport-height"), "740px");
  assert.equal(f.root.dataset.strataCompact, "false");
  f.viewport(418.7); f.flush();
  assert.equal(f.attributes.get("--strata-viewport-height"), "419px");
  assert.equal(f.root.dataset.strataCompact, "true");
  f.viewport(740); f.flush();
  assert.equal(f.attributes.get("--strata-viewport-height"), "740px");
  assert.equal(f.root.dataset.strataCompact, "false");
});

test("pinch zoom preserves the CSS layout until zoom returns to its normal scale", () => {
  const f = fixture(); f.viewport(370, 2); f.flush();
  assert.equal(f.attributes.get("--strata-viewport-height"), "740px");
  assert.equal(f.root.dataset.strataCompact, "false");
  f.viewport(210, 3); f.flush();
  assert.equal(f.attributes.get("--strata-viewport-height"), "740px");
  f.viewport(520, 1); f.flush();
  assert.equal(f.attributes.get("--strata-viewport-height"), "520px");
});

test("leaving mobile removes the viewport override even while the page is zoomed", () => {
  const f = fixture(); f.viewport(320, 2); f.flush();
  f.resize(false); f.flush();
  assert.equal(f.attributes.has("--strata-viewport-height"), false);
  assert.equal(Object.hasOwn(f.root.dataset, "strataCompact"), false);
  assert.equal(f.details.open, true);
});

test("mobile disclosure choice survives a desktop visit, while desktop details stay expanded", () => {
  const f = fixture(); assert.equal(f.details.open, false);
  f.toggle(false); f.resize(false); f.flush();
  assert.equal(f.details.open, true);
  f.resize(true); f.flush(); assert.equal(f.details.open, false);
  f.toggle(true); f.resize(false); f.flush();
  f.resize(true); f.flush(); assert.equal(f.details.open, true);
});

test("normal status remains collapsed, progress is visible in the summary, and a new error opens details", () => {
  const f = fixture();
  assert.match(f.summary.textContent, /PC情報を反映済み/);
  f.state("context-compaction", "progress");
  assert.match(f.summary.textContent, /要約しています/); assert.equal(f.details.open, false);
  f.state("context-compaction", "error");
  assert.equal(f.details.open, true); assert.equal(f.details.dataset.attention, "true");
  assert.match(f.summary.textContent, /確認/);
  f.toggle(false); f.state("system-profile", "loaded");
  assert.equal(f.details.open, false);
  f.state("context-compaction", "ready");
  assert.equal(f.details.dataset.attention, "false");
  f.state("system-profile", "error"); assert.equal(f.details.open, true);
});

test("a new profile error opens its retry control even when a context error is already collapsed", () => {
  const f = fixture(); f.state("context-compaction", "error"); f.toggle(false);
  f.state("system-profile", "error");
  assert.equal(f.details.open, true);
});

test("collapsed status announces updates and shows an interrupted summary explicitly", () => {
  const f = fixture();
  assert.equal(f.summary.attributes["aria-live"], "polite");
  assert.equal(f.summary.attributes["aria-atomic"], "true");
  f.state("context-compaction", "interrupted");
  assert.match(f.summary.textContent, /中断/);
  assert.equal(f.details.open, false);
});

test("resolving one error does not reopen a disclosure the user collapsed", () => {
  const f = fixture();
  f.state("context-compaction", "error"); f.state("system-profile", "error"); f.toggle(false);
  f.state("context-compaction", "ready");
  assert.equal(f.details.open, false);
  assert.equal(f.details.dataset.attention, "true");
});

test("browsers without visualViewport fit the current innerHeight", () => {
  const f = fixture({visual: false});
  f.window.innerHeight = 462; f.window.events.resize(); f.flush();
  assert.equal(f.attributes.get("--strata-viewport-height"), "462px");
});

test("burst viewport events coalesce and apply the latest keyboard height", () => {
  const f = fixture(); f.viewport(600); f.viewport(500); f.viewport(410);
  assert.equal(f.frames.size, 1); f.flush();
  assert.equal(f.attributes.get("--strata-viewport-height"), "410px");
});

test("wide desktop starts expanded and clears any mobile viewport override", () => {
  const f = fixture({mobile: false});
  assert.equal(f.details.open, true);
  assert.equal(f.attributes.has("--strata-viewport-height"), false);
  assert.equal(Object.hasOwn(f.root.dataset, "strataCompact"), false);
  assert.deepEqual(f.details.childNodes.slice(1).map(row => row.id), ["context-compaction", "system-profile"]);
});

test("compact chrome follows visible height boundaries and ignores zoom shrinking", () => {
  const f = fixture(); f.viewport(500); f.flush();
  assert.equal(f.root.dataset.strataCompact, "true");
  f.viewport(200, 2); f.flush();
  assert.equal(f.root.dataset.strataCompact, "true");
  assert.equal(f.attributes.get("--strata-viewport-height"), "500px");
  f.viewport(501, 1); f.flush();
  assert.equal(f.root.dataset.strataCompact, "false");
});
