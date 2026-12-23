// Independent DOM regression tests for model selection and RAM/VRAM release.
// Uses only Node built-ins and does not access the network.
// Usage: node test-memory-release.js [path/to/model-switching.js] [baseline]
"use strict";
const fs = require('node:fs');
const vm = require('node:vm');
const assert = require('node:assert/strict');

class Element {
  constructor(tag, doc) {
    this.tagName = tag.toUpperCase(); this.doc = doc; this.children = [];
    this.parentNode = null; this.attributes = {}; this.dataset = {};
    this.hidden = false; this.disabled = false; this.checked = false; this._text = ''; this.value = '';
    this.className = ''; this.id = ''; this.style = {}; this.listeners = {};
    this._textContentWrites = 0;
  }
  setAttribute(key, value) {
    value = String(value); this.attributes[key] = value;
    if (key === 'id') this.id = value;
    if (key === 'class') this.className = value;
    if (key === 'hidden') this.hidden = true;
    if (key === 'disabled') this.disabled = true;
    if (key === 'checked') this.checked = true;
    if (key.startsWith('data-')) this.dataset[key.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] = value;
  }
  getAttribute(key) { return this.attributes[key] ?? null; }
  removeAttribute(key) { delete this.attributes[key]; if (key === 'disabled') this.disabled = false; if (key === 'hidden') this.hidden = false; }
  appendChild(child) { child.parentNode = this; this.children.push(child); return child; }
  append(...children) { children.forEach(child => this.appendChild(child)); }
  prepend(child) { child.parentNode = this; this.children.unshift(child); }
  after(child) { const siblings = this.parentNode.children; child.parentNode = this.parentNode; siblings.splice(siblings.indexOf(this) + 1, 0, child); }
  replaceChildren(...children) { this.children = []; this._text = ''; this.append(...children); }
  contains(other) { return other === this || this.children.some(c => c.contains(other)); }
  focus() { this.doc.activeElement = this; }
  addEventListener(type, listener) { (this.listeners[type] ??= []).push(listener); }
  click() { if (!this.disabled) return this.onclick?.({target: this, preventDefault() {}, stopPropagation() {}}); }
  get textContent() { return this._text + this.children.map(child => child.textContent).join(''); }
  set textContent(text) { this.children = []; this._text = String(text); this._textContentWrites++; }
  set innerHTML(html) {
    this.children = []; this._text = ''; const stack = [this];
    for (const token of html.match(/<[^>]+>|[^<]+/g) || []) {
      if (token.startsWith('</')) { if (stack.length > 1) stack.pop(); continue; }
      if (token.startsWith('<')) {
        if (token.startsWith('<!--')) continue;
        const tag = token.match(/^<([\w-]+)/)?.[1]; if (!tag) continue;
        const child = new Element(tag, this.doc);
        const attrs = token.slice(tag.length + 1, -1);
        for (const match of attrs.matchAll(/([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g)) child.setAttribute(match[1], match[2] ?? match[3] ?? match[4] ?? '');
        stack.at(-1).appendChild(child);
        if (!token.endsWith('/>') && !['input', 'img', 'br', 'hr', 'meta', 'link'].includes(tag)) stack.push(child);
      } else stack.at(-1)._text += token;
    }
  }
  matches(selector) {
    if (selector.startsWith('#')) return this.id === selector.slice(1);
    if (selector.startsWith('.')) return this.className.split(/\s+/).includes(selector.slice(1));
    const attr = selector.match(/^\[([^\]^=]+)(\^?=)?(?:["']?)([^"'\]]*)["']?\]$/);
    if (attr) {
      const value = attr[1].startsWith('data-') ? this.dataset[attr[1].slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] : this.getAttribute(attr[1]);
      return attr[2] ? attr[2] === '^=' ? value?.startsWith(attr[3]) : value === attr[3] : value !== undefined && value !== null;
    }
    return this.tagName.toLowerCase() === selector;
  }
  querySelectorAll(selector) { return this.children.flatMap(child => [...(child.matches(selector) ? [child] : []), ...child.querySelectorAll(selector)]); }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
}

const catalog = (patch = {}) => ({
  state: 'ready', generation: 1, current: 'iq3_s', current_name: 'Model A', loaded: true, busy: false,
  models: [{id: 'iq3_s', label: 'IQ3 S', installed: true, model_name: 'Model A'}, {id: 'iq4_xs', label: 'IQ4 XS', installed: true, model_name: 'Model B'}],
  ...patch,
});
const deferred = () => { let resolve, reject; const promise = new Promise((yes, no) => { resolve = yes; reject = no; }); return {promise, resolve, reject}; };

function boot(sourcePath, initial = catalog()) {
  const doc = {hidden: false, activeElement: null, listeners: {}, addEventListener(type, fn) { (this.listeners[type] ??= []).push(fn); }};
  doc.head = new Element('head', doc);
  doc.documentElement = new Element('html', doc);
  doc.documentElement.dataset = {};
  doc.body = new Element('body', doc);
  doc.createElement = tag => new Element(tag, doc);
  doc.getElementById = id => doc.head.querySelector('#' + id) || doc.body.querySelector('#' + id);
  doc.querySelector = selector => doc.head.querySelector(selector) || doc.body.querySelector(selector);
  for (const [tag, id, cls] of [['div', 'view-chat', 'history-content'], ['button', 'send-btn'], ['button', 'attach-btn'], ['div', 'chat-empty-sub'], ['textarea', 'chat-input'], ['div', 'chat-messages']]) {
    const el = doc.createElement(tag); el.id = id; el.className = cls || ''; doc.body.appendChild(el);
  }
  doc.getElementById('chat-input').value = 'draft kept';
  doc.getElementById('chat-messages').textContent = 'existing conversation';
  const historySentinel = {ready: true, sessions: [{id: 'kept'}]};
  const calls = [], notifications = [], timers = new Map(); let nextTimer = 0;
  let server = structuredClone(initial), postHandler = null, getHandler = null, healthHandler = null;
  const healthData = () => ({model: server.current_name, max_context: 32768, images: false});
  const context = {
    document: doc, window: {strataHistory: historySentinel, addEventListener() {}},
    CSS: {escape: s => s}, AbortController, console, JSON,
    headers: () => ({}), health: null,
    toast: (...args) => notifications.push(args),
    setTimeout: (fn, ms) => { const id = ++nextTimer; timers.set(id, {fn, ms}); return id; },
    clearTimeout: id => timers.delete(id),
    fetch: async (url, options) => {
      const call = {url, method: options?.method || 'GET', body: options?.body, signal: options?.signal}; calls.push(call);
      let outcome;
      if (call.method === 'POST') outcome = postHandler ? await postHandler(call) : server;
      else if (url === 'health') outcome = healthHandler ? await healthHandler(call) : healthData();
      else outcome = getHandler ? await getHandler(call) : server;
      if (outcome?.response) return outcome.response;
      return {ok: true, status: 200, json: async () => structuredClone(outcome)};
    },
  };
  vm.createContext(context); vm.runInContext(fs.readFileSync(sourcePath, 'utf8'), context, {filename: sourcePath});
  const flush = async () => { for (let i = 0; i < 20; i++) await Promise.resolve(); };
  return {
    doc, calls, notifications, timers, context, flush, models: context.window.strataModels,
    byId: id => doc.getElementById(id),
    get server() { return server; }, set server(next) { server = structuredClone(next); },
    set post(fn) { postHandler = fn; }, set get(fn) { getHandler = fn; }, set getHealth(fn) { healthHandler = fn; },
    async tick(ms) { const entry = [...timers].find(([, timer]) => timer.ms === ms); assert(entry, `timer ${ms}ms missing`); timers.delete(entry[0]); entry[1].fn(); await flush(); },
    assertHistory() {
      assert.equal(doc.getElementById('chat-input').value, 'draft kept');
      assert.equal(doc.getElementById('chat-messages').textContent, 'existing conversation');
      assert.equal(context.window.strataHistory, historySentinel);
      assert.deepEqual(historySentinel.sessions, [{id: 'kept'}]);
    },
  };
}

const path = require('node:path');
const source = process.argv[2] || path.join(__dirname, 'model-switching.js');
const mode = process.argv[3] || 'release';
const tests = [];
const test = (name, fn) => tests.push({name, fn});
const settled = async initial => { const app = boot(source, initial); await app.flush(); return app; };

if (mode !== 'baseline') {
  const visibilityModels = (...hidden) => catalog().models.map(model => ({...model, visible: !hidden.includes(model.id)}));
  const preference = (app, id) => app.byId('models-visibility-options').querySelector(`[data-visibility-model="${id}"]`);
  const openPreferences = app => {
    const button = app.byId('models-visibility'); assert(button, 'model visibility settings must be reachable');
    button.click();
    assert.equal(app.byId('models-visibility-dialog').hidden, false);
  };
  const togglePreference = async (app, id, visible) => {
    const input = preference(app, id); assert(input, `missing display preference for ${id}`);
    input.checked = visible;
    input.onchange?.({target: input});
    await app.flush();
  };

  test('visibility defaults to all displayed and preferences include unavailable models', async () => {
    const models = [...catalog().models, {id: 'gyro_m', label: 'Gyro-M', installed: false, visible: false}];
    const app = await settled(catalog({models}));
    assert.equal(app.byId('models-options').querySelectorAll('[data-model]').length, 2);
    openPreferences(app);
    assert.equal(app.byId('models-visibility-options').querySelectorAll('[data-visibility-model]').length, 3);
    assert.equal(preference(app, 'iq3_s').checked, true, 'missing visible field means displayed');
    assert.equal(preference(app, 'gyro_m').checked, false);
    assert.equal(preference(app, 'gyro_m').disabled, false, 'availability must not prevent display preferences');
    app.byId('models-visibility-close').click();
    assert.equal(app.byId('models-visibility-dialog').hidden, true);
    app.assertHistory();
  });

  test('hiding the current model removes its option while preserving identity and sending', async () => {
    const app = await settled(catalog({models: visibilityModels('iq3_s')}));
    assert.equal(app.byId('models-options').querySelector('[data-model="iq3_s"]'), null);
    assert(app.byId('models-options').querySelector('[data-model="iq4_xs"]'));
    assert.equal(app.byId('models-current').textContent, 'IQ3 S');
    assert.equal(app.models.current, 'iq3_s');
    assert.equal(app.byId('send-btn').disabled, false);
    assert.equal(app.models.ready, true);
    assert.equal(app.calls.filter(call => call.method === 'POST').length, 0);
    openPreferences(app);
    assert.equal(preference(app, 'iq3_s').checked, false);
    app.assertHistory();
  });

  test('visibility saves one model at a time and survives a fresh page', async () => {
    const app = await settled(); openPreferences(app);
    app.post = call => {
      assert.equal(call.url, 'strata/models/visibility');
      assert.deepEqual(JSON.parse(call.body), {model: 'iq4_xs', visible: false});
      app.server = catalog({models: visibilityModels('iq4_xs')});
      return app.server;
    };
    await togglePreference(app, 'iq4_xs', false);
    assert.equal(app.byId('models-options').querySelector('[data-model="iq4_xs"]'), null);
    assert.equal(preference(app, 'iq4_xs').checked, false);
    assert(app.calls.filter(call => call.url === 'strata/models' && call.method === 'GET').length >= 2, 'save must reconcile with a fresh catalog');
    assert.equal(app.models.current, 'iq3_s');
    assert.equal(app.models.ready, true);
    const reloaded = await settled(app.server);
    assert.equal(reloaded.byId('models-options').querySelector('[data-model="iq4_xs"]'), null);
    openPreferences(reloaded); assert.equal(preference(reloaded, 'iq4_xs').checked, false);
    app.assertHistory(); reloaded.assertHistory();
  });

  test('all models can be hidden and a model can be restored from the persistent settings entry', async () => {
    const app = await settled(catalog({models: visibilityModels('iq3_s', 'iq4_xs')}));
    assert.equal(app.byId('models-options').querySelectorAll('[data-model]').length, 0);
    assert(app.byId('models-options').textContent.trim(), 'empty picker needs an explanation');
    assert.equal(app.byId('models-current').textContent, 'IQ3 S');
    assert.equal(app.models.ready, true);
    openPreferences(app);
    assert.equal(preference(app, 'iq4_xs').checked, false);
    app.post = call => {
      assert.deepEqual(JSON.parse(call.body), {model: 'iq4_xs', visible: true});
      app.server = catalog({models: visibilityModels('iq3_s')}); return app.server;
    };
    await togglePreference(app, 'iq4_xs', true);
    assert(app.byId('models-options').querySelector('[data-model="iq4_xs"]'));
    assert.equal(app.byId('models-options').querySelector('[data-model="iq3_s"]'), null);
    assert.equal(app.models.current, 'iq3_s');
    app.assertHistory();
  });

  test('visibility save failure restores the authoritative checkbox and presents an error', async () => {
    const app = await settled(); openPreferences(app);
    app.post = () => ({response: {ok: false, status: 500, json: async () => ({error: {message: '表示設定を保存できません'}})}});
    await togglePreference(app, 'iq4_xs', false);
    assert.equal(preference(app, 'iq4_xs').checked, true);
    assert.equal(preference(app, 'iq4_xs').disabled, false);
    assert(app.byId('models-options').querySelector('[data-model="iq4_xs"]'));
    const error = app.byId('models-visibility-error');
    assert.equal(error.getAttribute('role'), 'alert');
    assert.equal(error.hidden, false);
    assert(error.textContent.includes('表示設定を保存できません'));
    assert.equal(app.models.ready, true);
    app.assertHistory();
  });

  test('pending visibility save disables checkboxes and rejects duplicate changes without blocking send', async () => {
    const app = await settled(); openPreferences(app); const pending = deferred();
    app.post = () => pending.promise;
    await togglePreference(app, 'iq4_xs', false);
    assert.equal(preference(app, 'iq4_xs').disabled, true);
    assert.equal(preference(app, 'iq3_s').disabled, true);
    assert.equal(app.byId('send-btn').disabled, false);
    assert.equal(await app.models.prepare(), true, 'display settings must not block sending a conversation');
    await togglePreference(app, 'iq3_s', false);
    assert.equal(app.calls.filter(call => call.url === 'strata/models/visibility' && call.method === 'POST').length, 1);
    app.server = catalog({models: visibilityModels('iq4_xs')});
    pending.resolve(app.server); await app.flush();
    assert.equal(preference(app, 'iq4_xs').disabled, false);
    assert.equal(preference(app, 'iq3_s').checked, true);
    assert.equal(app.models.current, 'iq3_s');
    assert.equal(app.models.ready, true);
    app.assertHistory();
  });

  test('visibility save keeps keyboard focus in the dialog and restores the checkbox after success or failure', async () => {
    for (const succeeds of [true, false]) {
      const app = await settled(); openPreferences(app); const pending = deferred();
      preference(app, 'iq4_xs').focus();
      app.post = () => pending.promise;
      await togglePreference(app, 'iq4_xs', false);
      const close = app.byId('models-visibility-close');
      assert.equal(app.doc.activeElement, close, 'move focus before disabling the edited checkbox');
      assert.equal(app.byId('models-button').disabled, false, 'closing settings must leave a usable return target');
      let prevented = false;
      for (const listener of app.byId('models-visibility-dialog').listeners.keydown || []) {
        listener({key: 'Tab', shiftKey: false, preventDefault() {prevented = true;}});
      }
      assert.equal(prevented, true, 'Tab must remain within the dialog while checkboxes are disabled');
      assert.equal(app.doc.activeElement, close);
      if (succeeds) {
        app.server = catalog({models: visibilityModels('iq4_xs')}); pending.resolve(app.server);
      } else {
        pending.resolve({response: {ok: false, status: 500, json: async () => ({error: {message: 'save failed'}})}});
      }
      await app.flush();
      assert.equal(app.doc.activeElement, preference(app, 'iq4_xs'), 'restore focus to the regenerated checkbox');
      assert.equal(preference(app, 'iq4_xs').disabled, false);
      assert.equal(preference(app, 'iq4_xs').checked, !succeeds);
      assert.equal(app.byId('send-btn').disabled, false);
      app.assertHistory();
    }
  });

  test('catalog polling started before a display save cannot restore a hidden option', async () => {
    const app = await settled(); openPreferences(app);
    const old = structuredClone(app.server), stale = deferred(); let catalogGets = 0;
    app.get = () => ++catalogGets === 1 ? stale.promise : app.server;
    const refreshing = app.models.refresh(); await app.flush();
    app.post = () => {app.server = catalog({models: visibilityModels('iq4_xs')}); return app.server;};
    await togglePreference(app, 'iq4_xs', false);
    stale.resolve(old); await refreshing; await app.flush();
    assert.equal(app.byId('models-options').querySelector('[data-model="iq4_xs"]'), null);
    assert.equal(preference(app, 'iq4_xs').checked, false);
    assert.equal(app.models.ready, true);
    app.assertHistory();
  });
}

test('initial catalog and health enable send; busy disables send and preserves conversation', async () => {
  const app = await settled();
  assert.equal(app.byId('models-current').textContent, 'IQ3 S');
  assert.equal(app.byId('send-btn').disabled, false);
  assert.equal(app.models.ready, true);
  app.models.busy(true); assert.equal(app.byId('send-btn').disabled, true);
  app.models.busy(false); assert.equal(app.byId('send-btn').disabled, false);
  app.assertHistory();
});

test('existing model selector posts chosen model and refreshes model capabilities', async () => {
  const app = await settled();
  const pending = deferred();
  app.post = call => { assert.equal(call.url, 'strata/models'); assert.deepEqual(JSON.parse(call.body), {model: 'iq4_xs'}); return pending.promise; };
  const choose = app.byId('models-options').querySelector('[data-model="iq4_xs"]').click();
  await app.flush();
  assert.equal(app.byId('send-btn').disabled, true);
  assert.equal(app.byId('models-button').disabled, true);
  app.server = catalog({generation: 2, current: 'iq4_xs', current_name: 'Model B'});
  pending.resolve(app.server); await choose; await app.flush();
  assert.equal(app.context.health.model, 'Model B');
  assert.equal(app.byId('models-current').textContent, 'IQ4 XS');
  assert.equal(app.byId('send-btn').disabled, false);
  app.assertHistory();
});

test('ready catalog with unloaded model permits prepare and send', async () => {
  const app = await settled(catalog({loaded: false}));
  assert.equal(app.models.ready, true);
  assert.equal(app.byId('send-btn').disabled, false);
  assert.equal(await app.models.prepare(), true);
  assert.equal(app.context.health.model, 'Model A');
  app.assertHistory();
});

if (mode !== 'baseline') {
  test('release posts empty JSON, disables actions, and only reports success after authoritative GET', async () => {
    const app = await settled();
    const release = app.byId('memory-release'); assert(release, 'memory-release button missing');
    assert.equal(release.disabled, false);
    const pending = deferred();
    app.post = call => {
      assert.equal(call.url, 'strata/memory/release');
      assert.deepEqual(JSON.parse(call.body), {});
      return pending.promise;
    };
    const operation = release.click(); await app.flush();
    assert.equal(app.byId('send-btn').disabled, true, 'POST is pending: local release intent must make ready() false and disable send before awaiting fetch.');
    assert.equal(app.byId('models-button').disabled, true, 'POST is pending: selector must lock from local release intent, before a server releasing snapshot arrives.');
    assert.equal(release.disabled, true, 'POST is pending: release button must lock to prevent duplicate requests.');
    app.assertHistory();
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 0);
    app.server = catalog({generation: 1, state: 'releasing'});
    pending.resolve(app.server); await operation; await app.flush();
    assert.equal(app.byId('send-btn').disabled, true);
    assert.equal(app.byId('models-button').disabled, true);
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 0);
    app.server = catalog({generation: 1, loaded: false});
    await app.models.refresh(); await app.flush();
    assert.equal(app.byId('send-btn').disabled, false, 'GET confirmed ready+loaded=false: clear all local release flags BEFORE the final controls() call so send unlocks immediately.');
    assert.equal(app.byId('models-button').disabled, false, 'GET confirmed completion: selector must unlock in the same refresh, without requiring a second GET.');
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 1, 'Exactly one memory-release success announcement must follow authoritative GET ready+loaded=false.');
    assert(app.calls.filter(call => call.url === 'strata/models' && call.method === 'GET').length >= 2, 'Success must include a post-release GET, in addition to the initial catalog GET.');
    assert.equal(await app.models.prepare(), true);
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 1, 'Subsequent ready+loaded=false GETs must not repeat the release success announcement.');
    app.assertHistory();
  });

  test('other tab releasing snapshot disables all actions and recovers from GET', async () => {
    const app = await settled();
    app.server = catalog({state: 'releasing', generation: 1});
    await app.models.refresh(); await app.flush();
    assert.equal(app.byId('send-btn').disabled, true);
    assert.equal(app.byId('models-button').disabled, true);
    assert.equal(app.byId('memory-release').disabled, true);
    assert.equal(await app.models.prepare(), false);
    app.server = catalog({loaded: false, generation: 1});
    await app.models.refresh(); await app.flush();
    assert.equal(app.byId('send-btn').disabled, false);
    assert.equal(await app.models.prepare(), true);
    app.assertHistory();
  });

  test('instant unloaded POST response cannot report success until GET confirms unloaded', async () => {
    const app = await settled();
    const release = app.byId('memory-release'); assert(release);
    const confirmation = deferred();
    app.server = catalog({loaded: false});
    app.post = () => app.server;
    app.get = () => confirmation.promise;
    const operation = release.click(); await app.flush();
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 0, 'POST ready+loaded=false is only acknowledgement: accept() must distinguish POST from GET and cannot confirm release or announce success from POST.');
    const refreshing = app.models.refresh(); await app.flush();
    assert(app.calls.filter(call => call.url === 'strata/models' && call.method === 'GET').length >= 2);
    confirmation.resolve(app.server); await operation; await refreshing; await app.flush();
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 1);
    assert.equal(app.byId('send-btn').disabled, false);
    app.assertHistory();
  });

  test('release cannot start while local request or authoritative server busy', async () => {
    const app = await settled();
    const release = app.byId('memory-release'); assert(release);
    app.models.busy(true); assert.equal(release.disabled, true); release.click();
    app.models.busy(false); assert.equal(release.disabled, false);
    app.server = catalog({busy: true}); await app.models.refresh(); await app.flush();
    assert.equal(release.disabled, true); release.click();
    assert.equal(app.calls.filter(call => call.method === 'POST').length, 0);
    app.assertHistory();
  });

  test('error with unloaded model still permits retrying partial resource cleanup', async () => {
    const app = await settled(catalog({state: 'error', loaded: false, error: 'vision cleanup failed'}));
    const release = app.byId('memory-release'); assert(release);
    assert.equal(release.disabled, false);
    app.server = catalog({state: 'releasing', loaded: false, phase: 'unloading'});
    app.post = call => { assert.equal(call.url, 'strata/memory/release'); return app.server; };
    await release.click(); await app.flush();
    assert.equal(app.calls.filter(call => call.url === 'strata/memory/release' && call.method === 'POST').length, 1);
    assert.equal(app.byId('send-btn').disabled, true);
    app.assertHistory();
  });

  test('failed in-progress cleanup clears local intent so unloaded error can be retried', async () => {
    const app = await settled();
    const release = app.byId('memory-release'); assert(release);
    app.server = catalog({state: 'releasing', phase: 'unloading'});
    app.post = () => app.server;
    release.click(); await app.flush();
    app.server = catalog({state: 'error', loaded: false, error: 'vision cleanup failed'});
    await app.models.refresh(); await app.flush();
    assert.equal(release.disabled, false, 'GET error+loaded=false is a partial cleanup failure: clear pending/posting release flags BEFORE controls() so cleanup can be retried.');
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 0, 'Partial cleanup failure must never announce successful RAM/VRAM release.');
    release.click(); await app.flush();
    assert.equal(app.calls.filter(call => call.url === 'strata/memory/release' && call.method === 'POST').length, 2);
    app.assertHistory();
  });

  test('unloading phase uses memory-release status and does not announce a model switch', async () => {
    const app = await settled();
    app.server = catalog({state: 'releasing', phase: 'unloading'});
    await app.models.refresh(); await app.flush();
    assert.match(app.byId('models-status').textContent, /メモリ|解放|RAM|VRAM/);
    assert.doesNotMatch(app.byId('models-current').textContent, /に切り替え中/);
    app.server = catalog({loaded: false});
    await app.models.refresh(); await app.flush();
    assert.equal(app.notifications.some(item => item[0] === 'success' && /モデルを切り替え/.test(item[1])), false);
    assert.equal(app.byId('send-btn').disabled, false);
    app.assertHistory();
  });

  test('lost POST response recovers by GET without duplicate POST or false success', async () => {
    const app = await settled();
    const release = app.byId('memory-release'); assert(release);
    app.post = () => { const error = new Error('simulated timeout'); error.name = 'AbortError'; return Promise.reject(error); };
    app.server = catalog({state: 'releasing', generation: 1});
    await release.click(); await app.flush();
    assert.equal(app.byId('send-btn').disabled, true);
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 0);
    await app.models.refresh(); await app.flush();
    app.server = catalog({loaded: false, generation: 1});
    await app.models.refresh(); await app.flush();
    assert.equal(app.byId('send-btn').disabled, false, 'After lost POST, GET ready+loaded=false resolves the intent: clear release flags before controls() so send unlocks on this GET.');
    assert.equal(app.byId('models-button').disabled, false, 'After lost POST, authoritative GET completion must unlock selector immediately.');
    assert.equal(app.calls.filter(call => call.method === 'POST').length, 1);
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 1);
    app.assertHistory();
  });

  test('release rejection leaves loaded model usable and does not announce success', async () => {
    const app = await settled();
    const release = app.byId('memory-release'); assert(release);
    app.post = () => ({response: {ok: false, status: 409, json: async () => ({error: {message: 'A request is active'}})}});
    await release.click(); await app.flush();
    assert.equal(app.calls.filter(call => call.url === 'strata/memory/release' && call.method === 'POST').length, 1);
    await app.models.refresh(); await app.flush();
    assert.equal(app.byId('send-btn').disabled, false, '409 POST followed by GET ready+loaded=true means release was rejected: clear intent before controls() and preserve model usability.');
    assert.equal(app.byId('models-button').disabled, false, '409 rejection must recover selector from authoritative GET without another refresh.');
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 0);
    app.assertHistory();
  });

  test('lost POST that never started release recovers loaded model from authoritative GET', async () => {
    const app = await settled();
    const release = app.byId('memory-release'); assert(release);
    app.post = () => { const error = new Error('simulated timeout'); error.name = 'AbortError'; return Promise.reject(error); };
    await release.click(); await app.flush();
    assert.equal(app.calls.filter(call => call.url === 'strata/memory/release' && call.method === 'POST').length, 1);
    await app.models.refresh(); await app.flush();
    assert.equal(app.byId('send-btn').disabled, false, 'Lost POST may never have started release: GET ready+loaded=true must clear intent before controls() and restore send without success toast.');
    assert.equal(app.byId('models-button').disabled, false, 'GET ready+loaded=true resolves an unstarted release and must restore selector.');
    assert.equal(release.disabled, false, 'GET ready+loaded=true after lost POST must permit retry instead of retaining local release intent forever.');
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 0);
    assert.equal(await app.models.prepare(), true);
    app.assertHistory();
  });

  test('pre-release in-flight catalog response cannot re-enable controls or announce success', async () => {
    const app = await settled();
    const release = app.byId('memory-release'); assert(release);
    const staleGet = deferred();
    let servedOld = false;
    app.get = () => { if (!servedOld) { servedOld = true; return staleGet.promise; } return app.server; };
    const oldRefresh = app.models.refresh(); await app.flush();
    app.post = () => app.server;
    app.server = catalog({state: 'releasing', generation: 1});
    const releasing = release.click(); await app.flush();
    staleGet.resolve(catalog());
    await oldRefresh; await releasing; await app.flush();
    assert.equal(app.models.ready, false, 'Pre-release GET is stale even if it finishes after POST: advance requestEpoch at release start and retain local release intent until a fresh GET confirms the outcome.');
    assert.equal(app.byId('send-btn').disabled, true);
    assert.equal(app.byId('models-button').disabled, true);
    assert.equal(app.byId('memory-release').disabled, true);
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 0);
    app.server = catalog({loaded: false, generation: 1});
    await app.models.refresh(); await app.flush();
    assert.equal(app.byId('send-btn').disabled, false);
    assert.equal(app.notifications.filter(item => item[0] === 'success').length, 1, 'Fresh GET ready+loaded=false must announce release; an older GET must never consume or clear the current release intent.');
    app.assertHistory();
  });
}

if (mode !== 'baseline') {
  test('desktop accent: valid purple creates style in head with correct selectors', async () => {
    const app = await settled(catalog({desktop_accent: {version: 1, native: 'purple', color: '#9141ac', light: '#b076c3'}}));
    const style = app.doc.head.querySelector('#strata-desktop-accent');
    assert(style, 'style#strata-desktop-accent must exist in head');
    assert.equal(style.tagName, 'STYLE');
    const css = style.textContent;
    assert(css.includes(':root{'), 'must include :root selector');
    assert(css.includes('[data-theme="dark"]'), 'must include dark theme selector');
    assert(css.includes('--st-accent:#b076c3'), 'light accent uses light hex');
    assert(css.includes('--st-accent:#9141ac'), 'dark accent uses color hex');
    assert(css.includes('--st-accent-hover:color-mix(in srgb,#b076c3 90%,white)'), 'light hover mixes with white');
    assert(css.includes('--st-accent-hover:color-mix(in srgb,#9141ac 90%,black)'), 'dark hover mixes color with black');
    assert(css.includes('--st-accent-ink:#1c1c1e'), 'light ink is dark');
    assert(css.includes('--st-accent-ink:white'), 'dark ink is white');
    assert(css.includes('--st-accent-tint:color-mix(in srgb,#9141ac 12%,transparent)'), 'tint uses color hex');
    assert(css.includes('--st-accent-text:color-mix(in srgb,#9141ac 60%,black)'), 'light text mixes color with black');
    assert(css.includes('--st-accent-text:color-mix(in srgb,#9141ac 65%,white)'), 'dark text mixes color with white');
    assert(css.includes('--st-focus:#9141ac'), 'focus uses color hex');
    app.assertHistory();
  });

  test('desktop accent: slate uses hex not enum in all CSS roles', async () => {
    const app = await settled(catalog({desktop_accent: {version: 1, native: 'slate', color: '#6f8396', light: '#a3b4c4'}}));
    const style = app.doc.head.querySelector('#strata-desktop-accent');
    assert(style, 'slate accent must create style');
    const css = style.textContent;
    assert(css.includes('--st-accent:#6f8396'), 'dark accent uses slate hex');
    assert(css.includes('--st-accent-hover:color-mix(in srgb,#6f8396 90%,black)'), 'dark hover uses slate hex');
    assert(css.includes('--st-accent-tint:color-mix(in srgb,#6f8396 12%,transparent)'), 'tint uses slate hex');
    assert(css.includes('--st-accent-text:color-mix(in srgb,#6f8396 60%,black)'), 'light text uses slate hex');
    assert(css.includes('--st-accent-text:color-mix(in srgb,#6f8396 65%,white)'), 'dark text uses slate hex');
    assert(css.includes('--st-focus:#6f8396'), 'focus uses slate hex');
    assert(!css.includes('slate'), 'must not contain literal slate enum');
    app.assertHistory();
  });

  test('desktop accent: second valid orange updates same style node', async () => {
    const app = await settled(catalog({desktop_accent: {version: 1, native: 'purple', color: '#9141ac', light: '#b076c3'}}));
    const style = app.doc.head.querySelector('#strata-desktop-accent');
    assert(style);
    const initialWrites = style._textContentWrites;
    app.server = catalog({desktop_accent: {version: 1, native: 'orange', color: '#ff8800', light: '#ffbb66'}});
    await app.models.refresh(); await app.flush();
    const style2 = app.doc.head.querySelector('#strata-desktop-accent');
    assert.equal(style2, style, 'must reuse same style node, not create a new one');
    assert(style.textContent.includes('#ffbb66'), 'updated to orange light');
    assert(style.textContent.includes('#ff8800'), 'updated to orange color hex');
    assert(!style.textContent.includes('orange'), 'must not contain orange enum');
    assert(style._textContentWrites > initialWrites, 'textContent must have been written');
    app.assertHistory();
  });

  test('desktop accent: repeated identical snapshot does not rewrite textContent', async () => {
    const accent = {version: 1, native: 'teal', color: '#008080', light: '#40c0c0'};
    const app = await settled(catalog({desktop_accent: accent}));
    const style = app.doc.head.querySelector('#strata-desktop-accent');
    assert(style);
    const writesAfterFirst = style._textContentWrites;
    app.server = catalog({desktop_accent: accent});
    await app.models.refresh(); await app.flush();
    await app.models.refresh(); await app.flush();
    assert.equal(style._textContentWrites, writesAfterFirst, 'identical palette must not trigger textContent write');
    app.assertHistory();
  });

  test('desktop accent: missing or invalid accent does not create style or throw', async () => {
    const app = await settled(catalog({desktop_accent: null}));
    assert.equal(app.doc.head.querySelector('#strata-desktop-accent'), null, 'null accent must not create style');
    app.server = catalog({desktop_accent: {version: 2, native: 'blue', color: '#0000ff', light: '#8888ff'}});
    await app.models.refresh(); await app.flush();
    assert.equal(app.doc.head.querySelector('#strata-desktop-accent'), null, 'invalid version must not create style');
    app.server = catalog({desktop_accent: {version: 1, native: 'magenta', color: '#0000ff', light: '#8888ff'}});
    await app.models.refresh(); await app.flush();
    assert.equal(app.doc.head.querySelector('#strata-desktop-accent'), null, 'invalid native must not create style');
    app.server = catalog({desktop_accent: {version: 1, native: 'blue', color: '#00ff', light: '#8888ff'}});
    await app.models.refresh(); await app.flush();
    assert.equal(app.doc.head.querySelector('#strata-desktop-accent'), null, 'invalid hex must not create style');
    assert.equal(app.byId('send-btn').disabled, false, 'catalog must remain functional despite invalid accent');
    app.assertHistory();
  });

  test('desktop accent: invalid color/light types and trailing newline preserve existing style', async () => {
    const app = await settled(catalog({desktop_accent: {version: 1, native: 'blue', color: '#0000ff', light: '#8888ff'}}));
    const style = app.doc.head.querySelector('#strata-desktop-accent');
    assert(style, 'initial valid accent must create style');
    const prevCss = style.textContent;
    const prevWrites = style._textContentWrites;
    // color as array
    app.server = catalog({desktop_accent: {version: 1, native: 'blue', color: ['#0000ff'], light: '#8888ff'}});
    await app.models.refresh(); await app.flush();
    assert.equal(style.textContent, prevCss, 'array color must not alter style');
    // light as object
    app.server = catalog({desktop_accent: {version: 1, native: 'blue', color: '#0000ff', light: {v: '#8888ff'}}});
    await app.models.refresh(); await app.flush();
    assert.equal(style.textContent, prevCss, 'object light must not alter style');
    // trailing newline in color
    app.server = catalog({desktop_accent: {version: 1, native: 'blue', color: '#0000ff\n', light: '#8888ff'}});
    await app.models.refresh(); await app.flush();
    assert.equal(style.textContent, prevCss, 'trailing newline color must not alter style');
    // trailing newline in light
    app.server = catalog({desktop_accent: {version: 1, native: 'blue', color: '#0000ff', light: '#8888ff\n'}});
    await app.models.refresh(); await app.flush();
    assert.equal(style.textContent, prevCss, 'trailing newline light must not alter style');
    // accent as array
    app.server = catalog({desktop_accent: [{version: 1}]});
    await app.models.refresh(); await app.flush();
    assert.equal(style.textContent, prevCss, 'array accent must not alter style');
    // accent as string
    app.server = catalog({desktop_accent: 'purple'});
    await app.models.refresh(); await app.flush();
    assert.equal(style.textContent, prevCss, 'string accent must not alter style');
    assert.equal(style._textContentWrites, prevWrites, 'no textContent writes for invalid payloads');
    assert.equal(app.byId('send-btn').disabled, false, 'send controls remain ready');
    app.assertHistory();
  });

  test('desktop accent: native allowlist rejects invalid, accepts all nine', async () => {
    const validNatives = ['blue','teal','green','yellow','orange','red','pink','purple','slate'];
    for (const native of validNatives) {
      const app = await settled(catalog({desktop_accent: {version: 1, native, color: '#aabbcc', light: '#ddeeff'}}));
      assert(app.doc.head.querySelector('#strata-desktop-accent'), `native ${native} must be accepted`);
    }
    for (const bad of ['magenta', 'cyan', 'lime', 'BLACK', '', 'blue ']) {
      const app = await settled(catalog({desktop_accent: {version: 1, native: bad, color: '#aabbcc', light: '#ddeeff'}}));
      assert.equal(app.doc.head.querySelector('#strata-desktop-accent'), null, `native '${bad}' must be rejected`);
    }
  });

  test('desktop accent: invalid hex patterns rejected', async () => {
    const badHexes = ['#000', '#0000000', '#gggggg', '000000', '#0000ff ', '#0000f', '#0000ff0'];
    for (const hex of badHexes) {
      const app = await settled(catalog({desktop_accent: {version: 1, native: 'blue', color: hex, light: '#8888ff'}}));
      assert.equal(app.doc.head.querySelector('#strata-desktop-accent'), null, `hex '${hex}' must be rejected`);
    }
  });

  test('desktop accent: does not alter documentElement dataset.theme', async () => {
    const app = await settled(catalog({desktop_accent: {version: 1, native: 'purple', color: '#9141ac', light: '#b076c3'}}));
    assert.equal(app.doc.documentElement.dataset.theme, undefined, 'must not set dataset.theme');
    app.server = catalog({desktop_accent: {version: 1, native: 'orange', color: '#ff8800', light: '#ffbb66'}});
    await app.models.refresh(); await app.flush();
    assert.equal(app.doc.documentElement.dataset.theme, undefined, 'must not set dataset.theme on update');
    app.assertHistory();
  });

  test('desktop accent: no additional fetch or timer beyond existing poll flow', async () => {
    const app = await settled(catalog({desktop_accent: {version: 1, native: 'purple', color: '#9141ac', light: '#b076c3'}}));
    const fetchCountBefore = app.calls.length;
    const timerCountBefore = app.timers.size;
    app.server = catalog({desktop_accent: {version: 1, native: 'teal', color: '#008080', light: '#40c0c0'}});
    await app.models.refresh(); await app.flush();
    const fetchCountAfter = app.calls.length;
    const timerCountAfter = app.timers.size;
    // Only the refresh GET itself; no extra fetch for accent
    assert(fetchCountAfter - fetchCountBefore <= 1, 'accent must not trigger additional fetches');
    assert.equal(timerCountAfter, timerCountBefore, 'accent must not create additional timers');
    app.assertHistory();
  });

  test('desktop accent: existing model state and conversation preserved after accent update', async () => {
    const app = await settled(catalog({desktop_accent: {version: 1, native: 'purple', color: '#9141ac', light: '#b076c3'}}));
    assert.equal(app.byId('models-current').textContent, 'IQ3 S');
    assert.equal(app.byId('send-btn').disabled, false);
    app.server = catalog({desktop_accent: {version: 1, native: 'green', color: '#008000', light: '#40c040'}});
    await app.models.refresh(); await app.flush();
    assert.equal(app.byId('models-current').textContent, 'IQ3 S');
    assert.equal(app.byId('send-btn').disabled, false);
    assert.equal(app.models.ready, true);
    app.assertHistory();
  });
}

(async () => {
  let failed = 0;
  for (const {name, fn} of tests) {
    try { await fn(); process.stdout.write(`PASS ${name}\n`); }
    catch (error) { failed++; process.stdout.write(`FAIL ${name}\n${error.stack}\n`); }
  }
  process.stdout.write(`${tests.length - failed}/${tests.length} scenarios passed\n`);
  process.exitCode = failed ? 1 : 0;
})();
