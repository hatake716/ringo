// Run with node --test test-workspace.js. These tests exercise async folder
// selection, cancellation, validation and durable history without a browser.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const tick = () => new Promise(resolve => setImmediate(resolve));
const deferred = () => { let resolve; const promise = new Promise(done => { resolve = done; }); return {promise, resolve}; };
const response = (data, ok = true) => ({ok, status: ok ? 200 : 400, json: async () => data});
const listing = (folder, directories = []) => ({default_path: "/home/me/StrataWorkspace", home: "/home/me", path: folder,
  parent: folder === "/" ? null : path.dirname(folder), directories, has_more: false, next_offset: null});

function fixture({coarse = false} = {}) {
  const nodes = new Map(), calls = [], pending = [], saves = [], notices = [], storage = new Map();
  class Node {
    constructor(tag = "div") { this.tagName = tag.toUpperCase(); this.childNodes = []; this.attributes = {}; this.textContent = ""; this.value = ""; this.checked = false; this.open = false; this.events = {}; }
    set id(value) { this._id = value; nodes.set(value, this); }
    get id() { return this._id; }
    set innerHTML(value) {
      this.html = value;
      for (const match of value.matchAll(/<([a-z]+)\b[^>]*\bid="([^"]+)"[^>]*>/g)) {
        const node = get(match[2], match[1]); node.disabled = match[0].includes(" disabled"); node.hidden = match[0].includes(" hidden");
      }
    }
    get innerHTML() { return this.html; }
    appendChild(node) { this.childNodes.push(node); }
    append(...children) { this.childNodes.push(...children); }
    prepend(node) { this.childNodes.unshift(node); }
    replaceChildren(...children) { this.childNodes = [...children]; }
    insertAdjacentHTML() {}
    setAttribute(name, value) { this.attributes[name] = String(value); }
    querySelectorAll() { return [...nodes.values()].filter(node => ["BUTTON", "INPUT"].includes(node.tagName) && node.id !== "workspace-button"); }
    addEventListener(type, handler) { this.events[type] = handler; }
    showModal() { this.open = true; }
    close() { this.open = false; }
    focus() { this.focusCount = (this.focusCount || 0) + 1; }
    select() {}
  }
  function get(id, tag) { if (!nodes.has(id)) { const node = new Node(tag); node.id = id; } return nodes.get(id); }
  const context = {
    document: {createElement: tag => new Node(tag), getElementById: get, body: new Node("body")},
    window: {strataHistory: {async setWorkspace(folder) { saves.push(folder); return true; }}},
    headers: () => ({"Content-Type": "application/json"}), toast: (...args) => notices.push(args),
    localStorage: {getItem: key => storage.get(key), setItem: (key, value) => storage.set(key, value)},
    URLSearchParams, AbortController, setTimeout, clearTimeout, requestAnimationFrame: callback => callback(),
    matchMedia: () => ({matches: coarse}),
    fetch: (url, options) => { const promise = deferred(); calls.push({url, options}); pending.push(promise); return promise.promise; }
  };
  vm.runInNewContext(fs.readFileSync(path.join(__dirname, "workspace.js"), "utf8"), context);
  return {api: context.window.strataWorkspace, history: context.window.strataHistory, get, calls, pending, saves, notices, storage,
    async ready() { pending[0].resolve(response(listing("/home/me/StrataWorkspace"))); await tick(); this.api.busy(false); },
    async open(folder = "/home/me/StrataWorkspace", directories = []) { const promise = get("workspace-button").onclick(); await tick(); pending.at(-1).resolve(response(listing(folder, directories))); await promise; }
  };
}

test("restored chat selection wins over late default metadata, and new chats reset to default", async () => {
  const f = fixture(); f.api.restore("/etc/nixos");
  await f.ready();
  assert.equal(f.api.path, "/etc/nixos");
  assert.equal(f.get("workspace-name").textContent, "nixos");
  assert.equal(await f.api.prepare(), "/etc/nixos");
  f.api.restore(null);
  const fresh = f.api.prepare();
  f.pending.at(-1).resolve(response({...listing("/home/me/NewDefault"), default_path: "/home/me/NewDefault"}));
  assert.equal(await fresh, "/home/me/NewDefault");
  assert.equal(f.saves.length, 0);
});

test("late metadata cannot overwrite a path typed immediately after opening", async () => {
  const f = fixture(); f.api.busy(false);
  const opening = f.get("workspace-button").onclick();
  f.get("workspace-path").value = "/typed-before-default-arrives";
  f.get("workspace-path").oninput();
  f.pending[0].resolve(response(listing("/home/me/StrataWorkspace"))); await opening;
  assert.equal(f.get("workspace-path").value, "/typed-before-default-arrives");
  assert.equal(f.calls.length, 1);
  assert.equal(f.get("workspace-home").disabled, false);
});

test("deleted default can be recovered in picker and never silently sends from home", async () => {
  const f = fixture(), broken = {...listing("/home/me"), default_path: "/deleted", default_error: "既定のフォルダーが見つかりません。"};
  f.pending[0].resolve(response(broken)); await tick(); f.api.busy(false);
  const preparing = f.api.prepare(); f.pending.at(-1).resolve(response(broken));
  assert.equal(await preparing, null);
  assert.equal(f.notices.length, 1);
  const opening = f.get("workspace-button").onclick(); await tick();
  assert.match(f.calls.at(-1).url, /path=%2Fhome%2Fme/);
  f.pending.at(-1).resolve(response(broken)); await opening;
  assert.match(f.get("workspace-error").textContent, /別のフォルダー/);
  assert.equal(f.get("workspace-default").disabled, true);
  const choosing = f.get("workspace-use").onclick();
  f.pending.at(-1).resolve(response({path: "/home/me"})); await choosing;
  assert.deepEqual(f.saves, ["/home/me"]);
  assert.equal(await f.api.prepare(), "/home/me");
});

test("folder browsing is temporary; validated canonical path is saved before closing", async () => {
  const f = fixture(); await f.ready(); await f.open();
  f.get("workspace-path").value = "~/Projects";
  f.get("workspace-path").oninput();
  assert.equal(f.api.path, "/home/me/StrataWorkspace");
  const promise = f.get("workspace-use").onclick();
  assert.equal(f.get("workspace-use").disabled, true);
  assert.equal(JSON.parse(f.calls.at(-1).options.body).path, "~/Projects");
  f.pending.at(-1).resolve(response({path: "/home/me/Projects", name: "Projects"}));
  await promise;
  assert.deepEqual(f.saves, ["/home/me/Projects"]);
  assert.equal(f.api.path, "/home/me/Projects");
  assert.equal(f.get("workspace-dialog").open, false);
  assert.deepEqual(JSON.parse(f.storage.get("strata.workspace.recent")), ["/home/me/Projects"]);
});

test("validation or durable save failure keeps dialog open and does not claim saved selection", async () => {
  const f = fixture(); await f.ready(); await f.open();
  f.get("workspace-path").value = "/missing";
  let promise = f.get("workspace-use").onclick();
  f.pending.at(-1).resolve(response({error: {message: "フォルダーが見つかりません。"}}, false)); await promise;
  assert.equal(f.saves.length, 0); assert.equal(f.get("workspace-dialog").open, true);
  assert.match(f.get("workspace-error").textContent, /見つかりません/);
  f.history.setWorkspace = async () => false;
  promise = f.get("workspace-use").onclick();
  f.pending.at(-1).resolve(response({path: "/somewhere"})); await promise;
  assert.match(f.get("workspace-error").textContent, /保存できません/);
  assert.equal(f.get("workspace-dialog").open, true);
  assert.equal(f.api.path, "/home/me/StrataWorkspace");
  assert.equal(f.storage.has("strata.workspace.recent"), false);
});

test("typing another path cancels a pending browse and ignores its late result", async () => {
  const f = fixture(); await f.ready(); await f.open();
  f.get("workspace-path").value = "/old";
  f.get("workspace-path-form").onsubmit({preventDefault() {}});
  const late = f.pending.at(-1), call = f.calls.at(-1);
  f.get("workspace-path").value = "/new"; f.get("workspace-path").oninput();
  assert.equal(call.options.signal.aborted, true);
  late.resolve(response(listing("/old"))); await tick();
  assert.equal(f.get("workspace-path").value, "/new");
  assert.equal(f.get("workspace-selected-path").textContent, "/new");
  assert.equal(f.get("workspace-use").disabled, false);
});

test("closing and reopening ignores old browse results; generation locks the picker", async () => {
  const f = fixture(); await f.ready();
  const first = f.get("workspace-button").onclick(); await tick(); const late = f.pending.at(-1);
  f.get("workspace-cancel").onclick();
  const second = f.get("workspace-button").onclick(); await tick();
  f.pending.at(-1).resolve(response(listing("/current"))); await second;
  late.resolve(response(listing("/old"))); await first;
  assert.equal(f.get("workspace-path").value, "/current");
  f.api.busy(true);
  assert.equal(f.get("workspace-dialog").open, false);
  assert.equal(f.get("workspace-button").disabled, true);
  assert.equal(f.saves.length, 0);
});

test("hidden directory pagination appends names as text and preserves the selected folder", async () => {
  const f = fixture(); await f.ready(); await f.open();
  f.get("workspace-hidden").checked = true;
  f.get("workspace-hidden").onchange();
  assert.match(f.calls.at(-1).url, /hidden=true/);
  const data = listing("/home/me/StrataWorkspace", [{name: "<img onerror=x>", path: "/home/me/StrataWorkspace/<img onerror=x>"}]);
  data.has_more = true; data.next_offset = 100;
  f.pending.at(-1).resolve(response(data)); await tick();
  assert.equal(f.get("workspace-directories").childNodes[0].childNodes[0].textContent, "<img onerror=x>");
  assert.equal(f.get("workspace-more").hidden, false);
  const more = f.get("workspace-more").onclick();
  assert.match(f.calls.at(-1).url, /offset=100/);
  f.pending.at(-1).resolve(response(listing(data.path, [{name: "last", path: data.path + "/last"}]))); await more;
  assert.equal(f.get("workspace-directories").childNodes.length, 2);
  assert.equal(f.get("workspace-more").hidden, true);
  assert.equal(f.api.path, data.path); assert.equal(f.saves.length, 0);
});

test("touch folder picker identifies server PC paths without opening the software keyboard", async () => {
  const f = fixture({coarse: true}); await f.ready(); await f.open();
  assert.match(f.get("workspace-dialog").innerHTML, /Strata が動いているこの PC のフォルダー/);
  assert.match(f.get("workspace-button").attributes["aria-label"], /この PC の作業フォルダー/);
  assert.equal(f.get("workspace-path").focusCount || 0, 0);
  const desktop = fixture(); await desktop.ready(); await desktop.open();
  assert.equal(desktop.get("workspace-path").focusCount, 1);
});
