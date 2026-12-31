"""Exercise the packaged mobile interaction patch with Node, without a model."""

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import unittest


HERE = Path(__file__).parent
SOURCE = Path(os.environ.get("STRATA_SOURCE", str(Path.home() / "src/Strata")))
spec = importlib.util.spec_from_file_location("mobile_web_launcher", HERE / "web-launch.py")
launcher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(launcher)
launcher.ASSETS = HERE

RUN_JS = r"""
const assert = require('node:assert/strict'), vm = require('node:vm');
const input = JSON.parse(require('node:fs').readFileSync(0, 'utf8'));
const nodes = new Map(), notices = [], created = [];
class Element {
  constructor(tag) { this.tagName = tag; this.children = []; this.events = {}; this.style = {}; this.value = ''; this.dataset = {}; this.hidden = false; }
  append(...nodes) { this.children.push(...nodes); }
  appendChild(node) { this.children.push(node); }
  remove() { this.removed = true; }
  focus() { this.focused = true; }
  select() { this.selected = true; }
  setSelectionRange(start, end) { this.selection = [start, end]; }
  setAttribute(name, value) { this[name] = value; }
  addEventListener(name, fn) { this.events[name] = fn; }
  showModal() { this.open = true; }
  close() { this.open = false; this.events.close?.(); }
}
const get = id => { if (!nodes.has(id)) nodes.set(id, new Element('div')); return nodes.get(id); };
const context = {
  matchMedia: () => ({matches: input.coarse}),
  navigator: input.clipboard === 'available' ? {clipboard: {writeText: async text => { context.copied = text; }}} :
    input.clipboard === 'denied' ? {clipboard: {writeText: async () => { throw new Error('denied'); }}} : {},
  document: {createElement: tag => { const node = new Element(tag); created.push(node); return node; },
    body: new Element('body'), execCommand: () => { context.legacyCalled = true; return !!input.legacy; },
    activeElement: null, querySelectorAll: () => []},
  $: get, toast: (...args) => notices.push(args), SPRITE: 'web/sprite.svg', setTimeout: () => {},
  send: () => { context.sends = (context.sends || 0) + 1; },
  window: {}, tab: 'chat', requestedView: 'chat', lastMetrics: null, health: {}, busy: null, panel: null, pending: null,
  location: {hash: '', pathname: '/', search: ''}, history: {replaceState() {}},
  loadMcp() {}, loadConfig() {}, render() {}, refreshMetrics() {}, placeToasts() {}, connectExperts() {},
  showDrop() {}, openDrawer() {}, setSidebar() {}, autosize() {}, scrollDown() {}, StrataExperts: {start() {}, stop() {}}
};
vm.createContext(context); vm.runInContext(input.functions, context);
(async () => {
  if (input.action === 'copy') {
    const result = await context.copyText('日本語\ncopy me');
    const dialog = created.find(node => node.tagName === 'dialog');
    if (input.clipboard === 'available') {
      assert.equal(result, true); assert.equal(context.copied, '日本語\ncopy me'); assert.equal(context.legacyCalled, undefined);
    } else if (input.legacy) {
      assert.equal(result, true); assert.equal(context.legacyCalled, true);
    } else {
      assert.equal(result, false); assert.equal(notices.length, 0); assert.equal(dialog.open, true);
      const area = dialog.children.find(node => node.tagName === 'textarea');
      assert.equal(area.value, '日本語\ncopy me'); assert.equal(area.readOnly, true);
      const actions = dialog.children.at(-1);
      actions.children[0].onclick(); assert.equal(area.selected, true); assert.deepEqual(area.selection, [0, area.value.length]);
      actions.children[1].onclick(); assert.equal(dialog.removed, true);
    }
    if (result) { assert.equal(notices[0][0], 'success'); assert.equal(dialog, undefined); }
    for (const area of created.filter(node => node.tagName === 'textarea' && node.style.cssText)) assert.equal(area.removed, true);
  } else if (input.action === 'keyboard') {
    if (input.imeSource) vm.runInContext(input.imeSource, context);
    vm.runInContext(input.keybindings, context);
    const field = get('input');
    const press = options => {
      let prevented = false;
      field.events.keydown({key: 'Enter', shiftKey: false, isComposing: false, keyCode: 13, timeStamp: 103,
        ...options, preventDefault() { prevented = true; }});
      return prevented;
    };
    assert.equal(press({}), !input.coarse);
    assert.equal(context.sends || 0, input.coarse ? 0 : 1);
    assert.equal(press({ctrlKey: true}), true);
    assert.equal(press({metaKey: true}), true);
    const prior = context.sends;
    assert.equal(press({shiftKey: true}), false);
    assert.equal(press({isComposing: true}), false);
    assert.equal(press({keyCode: 229}), false);
    field.events.compositionstart();
    assert.equal(press({ctrlKey: true, isComposing: !!input.imeSource}), false);
    field.events.compositionend({timeStamp: 100});
    if (input.imeSource) assert.equal(press({ctrlKey: true}), false);
    assert.equal(context.sends, prior);
  } else if (input.action === 'tabs') {
    vm.runInContext(input.tabFunction, context); context.showTab('chat');
    if (input.tabFunction.includes('$("input").focus()')) assert.equal(!!get('input').focused, !input.coarse);
    else assert.equal(!!get('input').focused, false);
    context.showTab('monitor'); assert.equal(get('view-monitor').hidden, false);
    context.showTab('about'); assert.equal(get('view-about').hidden, false);
  }
})().catch(error => { process.stderr.write(error.stack); process.exitCode = 1; });
"""

RUN_WORKSPACE_JS = r"""
const assert = require('node:assert/strict'), vm = require('node:vm');
const source = JSON.parse(require('node:fs').readFileSync(0, 'utf8'));
const start = source.indexOf('async function strataPrepareReply() {');
const end = source.indexOf('// an answer for the messages as they are', start);
assert.ok(start >= 0 && end > start);
async function check(phase) {
  let releaseModel, releaseWorkspace;
  const model = new Promise(resolve => { releaseModel = resolve; });
  const workspace = new Promise(resolve => { releaseWorkspace = resolve; });
  const field = {value: 'Keep my draft'}, generated = [];
  let workspaceCalled = false;
  const context = {
    window: {strataHistory: {ready: true, currentId: 'first-chat'},
      strataModels: {prepare: () => model},
      strataWorkspace: {prepare: () => { workspaceCalled = true; return workspace; }}},
    busy: null, panel: null, attachments: [], messages: [], chatsLoading: false, imageMode: false,
    pending: null, submitting: null, health: {images: true}, H: {newChat: () => ({id: 'turn-1'})},
    $: () => field, readingFiles: () => false, hasFileIssue: () => false,
    composerPayload: () => ({text: field.value, images: [], files: []}),
    clearUndo() {}, renderAttachments() {}, autosize() {},
    generateReply({prepared}) { generated.push(prepared); context.busy = {}; },
  };
  vm.createContext(context); vm.runInContext(source.slice(start, end), context);
  const sending = context.send();
  if (phase === 'model') context.window.strataHistory.currentId = 'other-chat';
  releaseModel(true);
  while (phase !== 'model' && !workspaceCalled) await Promise.resolve();
  if (phase === 'workspace') context.window.strataHistory.currentId = 'other-chat';
  releaseWorkspace('/tmp/the-workspace');
  await sending;
  if (phase !== 'valid') {
    assert.equal(context.messages.length, 0); assert.equal(generated.length, 0);
    assert.equal(field.value, 'Keep my draft');
  } else {
    assert.equal(context.messages.length, 1); assert.equal(generated.length, 1);
    assert.equal(generated[0].chat, 'first-chat');
    assert.equal(generated[0].path, '/tmp/the-workspace');
  }
}
(async () => { for (const phase of ['model', 'workspace', 'valid']) await check(phase); })()
  .catch(error => { process.stderr.write(error.stack); process.exitCode = 1; });
"""


class Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.original = (SOURCE / "serve/web/app.js").read_text()
        cls.app = launcher.web_assets(SOURCE)["/web/app.js"][1].decode()
        start = cls.app.index("function strataTouchInput() {")
        end = cls.app.index("\n// ------------------------------------------------------------------ theme and tabs", start)
        cls.functions = cls.app[start:end]
        upstream_ime = 'const composerIme = StrataIme.watch'
        cls.ime_source = ""
        if upstream_ime in cls.app:
            start = cls.app.index(upstream_ime)
            cls.ime_source = (SOURCE / "serve/web/ime.js").read_text()
        else:
            start = cls.app.index("let strataComposing = false;")
        end = cls.app.index("\nfunction autosize()", start)
        cls.keybindings = cls.app[start:end]
        start = cls.app.index("function showTab(name) {")
        end = cls.app.index("\nfor (const b of document.querySelectorAll", start)
        cls.tab_function = cls.app[start:end]

    def run_js(self, **options):
        subprocess.run([os.environ.get("STRATA_TEST_NODE", "node"), "-e", RUN_JS],
            input=json.dumps({"functions": self.functions, "keybindings": self.keybindings,
                             "imeSource": self.ime_source, "tabFunction": self.tab_function, **options}),
            text=True, capture_output=True, check=True)

    def test_http_clipboard_copy_reports_only_actual_success(self):
        for clipboard, legacy in (("available", False), ("missing", True), ("missing", False), ("denied", True), ("denied", False)):
            with self.subTest(clipboard=clipboard, legacy=legacy):
                self.run_js(action="copy", clipboard=clipboard, legacy=legacy)

    def test_touch_keyboard_newlines_and_desktop_shortcuts_protect_ime(self):
        for coarse in (True, False):
            with self.subTest(coarse=coarse):
                self.run_js(action="keyboard", coarse=coarse)

    def test_touch_tabs_keep_all_views_available_without_opening_keyboard(self):
        for coarse in (True, False):
            with self.subTest(coarse=coarse):
                self.run_js(action="tabs", coarse=coarse)

    def test_upstream_keyboard_change_fails_before_assets_are_served(self):
        changed = self.original.replace('composerIme(e)', 'composerImeChanged(e)') if self.ime_source else (
            self.original.replace('!e.isComposing', '!e.composing'))
        with self.assertRaisesRegex(RuntimeError, "touch keyboard submit changed upstream"):
            launcher.mobile_interactions(changed)

    def test_new_chat_module_saves_to_existing_history_without_a_second_store(self):
        assets = launcher.web_assets(SOURCE)
        if "/web/chats-ui.js" not in assets:
            self.skipTest("0.2.6 keeps saveChat in app.js")
        source = assets["/web/chats-ui.js"][1].decode()
        start, end = source.index("function saveChat("), source.index("\nfunction stillWriting()")
        subprocess.run([os.environ.get("STRATA_TEST_NODE", "node"), "-e", '''
const assert = require('node:assert/strict'), vm = require('node:vm');
const source = JSON.parse(require('node:fs').readFileSync(0, 'utf8'));
let saved = 0;
const context = {window: {strataHistory: {changed(immediate) { assert.equal(immediate, true); saved++; }}}};
vm.createContext(context); vm.runInContext(source, context); assert.equal(context.saveChat(), true); assert.equal(saved, 1);
'''], input=json.dumps(source[start:end]), text=True, capture_output=True, check=True)
        self.assertIn('aria-labelledby="g-chats" hidden>', assets[""][1].decode())
        self.assertIn('chatList: false, chatEdit: false, whileBusy: "wait"', self.app)

    def test_chat_switch_during_prepare_cannot_write_into_another_conversation(self):
        if "async function strataPrepareReply() {" not in self.app:
            self.skipTest("0.2.6 guards workspace preparation inside send")
        subprocess.run([os.environ.get("STRATA_TEST_NODE", "node"), "-e", RUN_WORKSPACE_JS],
            input=json.dumps(self.app), text=True, capture_output=True, check=True)


if __name__ == "__main__":
    unittest.main()
