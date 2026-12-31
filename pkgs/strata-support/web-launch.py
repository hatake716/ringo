"""Apply local chat history and system context without changing the upstream checkout."""

import importlib.util
from pathlib import Path
import runpy
import sys

ASSETS = Path("@assets@")


def replace_once(text, old, new, label):
    if text.count(old) != 1:
        raise RuntimeError(f"Strata history integration needs an update: {label} changed upstream")
    return text.replace(old, new, 1)


def preserve_chat_reasoning(app):
    """Round-trip stored reasoning so the next turn still matches the cached prompt.

    The stream records each tool's reasoning offset in `rat`. Only use those
    offsets when the complete sequence is valid; legacy histories without them
    keep their existing messages instead of assigning reasoning to a wrong turn.
    This changes API history only, not the visible answer or saved conversation.
    """
    start = app.index("function assistantMessages(m) {")
    end = app.index("\nfunction setBusy(on) {", start)
    original = app[start:end]
    modern_reasoning = '    if (m.reasoning && (!m.text || canReplayQwen4Reply(m))) msg.reasoning_content = m.reasoning;'
    legacy_reasoning = '    if (!m.text && m.reasoning) msg.reasoning_content = m.reasoning;'
    reasoning_anchor = modern_reasoning if modern_reasoning in original else legacy_reasoning
    patched = replace_once(original, reasoning_anchor,
        '    if (m.reasoning) msg.reasoning_content = m.reasoning;', "assistant reasoning")
    patched = replace_once(patched,
        '  let pos = 0;',
        '''  let pos = 0, reasoningPos = 0;
  const reasoning = typeof m.reasoning === "string" ? m.reasoning : "";
  const boundaries = [...new Set(ran.map((t) => t.round))].map((r) => ran.find((t) => t.round === r).rat);
  const hasReasoningOffsets = boundaries.every((at, i) => Number.isInteger(at) && at >= 0 &&
    at <= reasoning.length && (!i || at >= boundaries[i - 1]));''', "tool reasoning offsets")
    patched = replace_once(patched,
        '    out.push({role: "assistant", content: m.text.slice(pos, at).trim(),',
        '''    const thought = hasReasoningOffsets ? reasoning.slice(reasoningPos, calls[0].rat).trim() : "";
    out.push({role: "assistant", content: m.text.slice(pos, at).trim(),
              ...(thought ? {reasoning_content: thought} : {}),''', "tool reasoning history")
    patched = replace_once(patched,
        '    pos = at;',
        '    pos = at;\n    if (hasReasoningOffsets) reasoningPos = calls[0].rat;', "tool reasoning advance")
    patched = replace_once(patched,
        '  if (rest) out.push({role: "assistant", content: rest});',
        '''  const thought = hasReasoningOffsets ? reasoning.slice(reasoningPos).trim() : "";
  if (rest) out.push({role: "assistant", content: rest, ...(thought ? {reasoning_content: thought} : {})});''',
        "final reasoning history")
    return app[:start] + patched + app[end:]


def mobile_interactions(app):
    """Retain desktop shortcuts and support touch keyboards and LAN HTTP."""
    start = app.index("async function copyText(text, btn) {")
    end = app.index("\n// ------------------------------------------------------------------ theme and tabs", start)
    app = app[:start] + r'''function strataTouchInput() {
  return matchMedia("(hover: none) and (pointer: coarse)").matches;
}
function strataManualCopy(text) {
  const dialog = document.createElement("dialog");
  dialog.className = "mobile-copy-dialog";
  dialog.setAttribute("aria-labelledby", "mobile-copy-title");
  const heading = document.createElement("h2");
  heading.id = "mobile-copy-title"; heading.textContent = "テキストをコピー";
  const description = document.createElement("p");
  description.textContent = "下の文章を長押しし、表示されるメニューからコピーしてください。「全文を選択」でまとめて選択できます。";
  const area = document.createElement("textarea");
  area.value = text; area.readOnly = true; area.setAttribute("aria-label", "コピーするテキスト");
  const actions = document.createElement("div"); actions.className = "mobile-copy-actions";
  const select = document.createElement("button"), close = document.createElement("button");
  select.type = close.type = "button"; select.className = "st-btn st-btn--primary";
  select.textContent = "全文を選択";
  select.onclick = () => { area.focus(); area.select(); area.setSelectionRange(0, area.value.length); };
  close.className = "st-btn st-btn--secondary"; close.textContent = "閉じる"; close.autofocus = true;
  close.onclick = () => dialog.close();
  actions.append(select, close); dialog.append(heading, description, area, actions);
  dialog.addEventListener("close", () => dialog.remove());
  document.body.appendChild(dialog); dialog.showModal(); close.focus();
}
async function copyText(text, btn) {
  let copied = false;
  try {
    if (navigator.clipboard?.writeText) { await navigator.clipboard.writeText(text); copied = true; }
  } catch (_) { /* LAN HTTP and denied permissions use the selection path. */ }
  if (!copied) {
    const active = document.activeElement, area = document.createElement("textarea");
    area.value = text; area.readOnly = true;
    area.style.cssText = "position:fixed;left:0;top:0;width:1px;height:1px;opacity:0;font-size:16px";
    document.body.appendChild(area);
    try {
      area.focus(); area.select(); area.setSelectionRange(0, text.length);
      copied = document.execCommand("copy");
    } catch (_) { /* Browser menus still offer manual copy. */ }
    finally { area.remove(); if (active?.isConnected) active.focus({preventScroll: true}); }
  }
  if (!copied) { strataManualCopy(text); return false; }
  if (btn) {
    const use = btn.querySelector("use");
    if (use) {
      use.setAttribute("href", `${SPRITE}#i-check`);
      setTimeout(() => use.setAttribute("href", `${SPRITE}#i-copy`), 1500);
    }
  }
  toast("success", "Copied to clipboard", "", 1800);
  return true;
}
''' + app[end:]
    if focus := '  if (tab === "chat") $("input").focus();':
        if focus in app:
            app = replace_once(app, focus,
                '  if (tab === "chat" && !strataTouchInput()) $("input").focus();', "touch tab focus")
    if 'tr("composer.newline", "Shift+Enter: new line")' in app:
        app = replace_once(app, 'tr("composer.newline", "Shift+Enter: new line")',
            '(strataTouchInput() ? "Enter: 改行 · 送信ボタンで送信" : tr("composer.newline", "Shift+Enter: new line"))',
            "touch composer hint")
    else:
        app = replace_once(app, '  $("composer-hint").textContent = on ? "" : "Shift+Enter: new line";',
            '  $("composer-hint").textContent = on ? "" : strataTouchInput() ? "Enter: 改行 · 送信ボタンで送信" : "Shift+Enter: new line";',
            "touch composer hint")
    submit = '''$("input").addEventListener("keydown", (e) => {
  if (composerIme(e)) return;
  if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); send(); }
});'''
    if submit in app:
        return replace_once(app, submit, submit.replace(
            'e.key === "Enter" && !e.shiftKey',
            'e.key === "Enter" && !e.shiftKey && (!strataTouchInput() || e.ctrlKey || e.metaKey)'),
            "touch keyboard submit")
    app = replace_once(app, '''$("input").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(); }
});''', '''let strataComposing = false;
$("input").addEventListener("compositionstart", () => { strataComposing = true; });
$("input").addEventListener("compositionend", () => { strataComposing = false; });
$("input").addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey && !e.isComposing && !strataComposing && e.keyCode !== 229 &&
      (!strataTouchInput() || e.ctrlKey || e.metaKey)) { e.preventDefault(); send(); }
});''', "touch keyboard submit")
    return app


def web_assets(source):
    web = source / "serve" / "web"
    html = (web / "index.html").read_text()
    if 'viewport-fit=cover' not in html:
        html = replace_once(html, '<meta name="viewport" content="width=device-width, initial-scale=1">',
            '<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">',
            "HTML viewport")
    html = replace_once(html, '</head>',
        '<link rel="stylesheet" href="web/chat-history.css">\n'
        '<link rel="stylesheet" href="web/system-profile.css">\n'
        '<link rel="stylesheet" href="web/context-compaction.css">\n'
        '<link rel="stylesheet" href="web/workspace.css">\n'
        '<link rel="stylesheet" href="web/model-switching.css">\n'
        '<link rel="stylesheet" href="web/mobile.css">\n</head>', "HTML head")
    html = replace_once(html, '<script src="web/app.js"></script>',
        '<script>window.strataHistoryBoot = new Promise(resolve => { '
        'window.strataHistoryBootResolve = resolve; });</script>\n'
        '<script src="web/app.js"></script>\n'
        '<script src="web/system-profile.js"></script>\n'
        '<script src="web/context-compaction.js"></script>\n'
        '<script src="web/workspace.js"></script>\n'
        '<script src="web/chat-history.js"></script>\n'
        '<script src="web/model-switching.js"></script>\n'
        '<script src="web/mobile.js"></script>\n'
        '<script src="web/desktop-compat.js"></script>\n'
        '<script src="web/data-transfer.js"></script>', "HTML scripts")
    app = preserve_chat_reasoning((web / "app.js").read_text())
    reply_with_options = 'async function generateReply(opts = {}) {'
    reply_without_options = 'async function generateReply() {'
    has_reply_options = reply_with_options in app
    modern = has_reply_options or reply_without_options in app
    extra_assets = {}
    if modern:
        # 0.2.7 moved saveChat to a separate script and added browser-only
        # conversation IDs. Keep the existing server-backed history and its
        # workspace IDs authoritative; do not enable the competing store.
        raw_chats = (web / "chats-ui.js").read_text()
        save_sig = ('function saveChat({interrupted = false, reserve = false} = {}) {'
                    if 'function saveChat({interrupted = false, reserve = false} = {}) {' in raw_chats
                    else 'function saveChat() {')
        chats = replace_once(raw_chats, save_sig,
            save_sig + '\n  if (window.strataHistory) { window.strataHistory.changed(true); return true; }',
            "chat module saveChat")
        extra_assets["/web/chats-ui.js"] = ("text/javascript; charset=utf-8", chats.encode())
        html = replace_once(html, '<div class="drawer-group" role="group" aria-labelledby="g-chats">',
            '<div class="drawer-group" role="group" aria-labelledby="g-chats" hidden>', "local history settings")
        app = replace_once(app, 'let settings = {...DEFAULTS, ...store.get("sampling", {})};',
            'let settings = {...DEFAULTS, ...store.get("sampling", {}), chatList: false, chatEdit: false, whileBusy: "wait"};',
            "local history defaults")
        app = replace_once(app,
            '              chatList: locked ? !!prev.chatList : checked("s-list"), chatEdit: locked ? !!prev.chatEdit : checked("s-edit"),\n'
            '              whileBusy: segValue("s-busy") || "wait"};',
            '              chatList: false, chatEdit: false, whileBusy: "wait"};', "local history settings apply")
        prepare = '''async function strataPrepareReply() {
  if (!window.strataHistory?.ready || busy) return null;
  const workspaceChat = window.strataHistory.currentId;
  if (!await window.strataModels?.prepare()) return null;
  if (busy || !window.strataHistory.ready || workspaceChat !== window.strataHistory.currentId) return null;
  const workspacePath = await window.strataWorkspace.prepare();
  if (!workspacePath || busy || !window.strataHistory.ready || workspaceChat !== window.strataHistory.currentId) return null;
  return {path: workspacePath, chat: workspaceChat};
}
function strataReplyCurrent(prepared) {
  return !!prepared && !busy && window.strataHistory?.ready &&
    prepared.chat === window.strataHistory.currentId;
}
'''
        app = replace_once(app, 'async function send(payload) {', prepare + '''async function send(payload) {
  const prepared = await strataPrepareReply();
  if (!strataReplyCurrent(prepared)) return;''', "send guard")
        if '  return generateReply({user, own});' in app:
            app = replace_once(app, '  return generateReply({user, own});',
                '  return generateReply({user, own, prepared});', "send workspace")
        elif '  return generateReply({user});' in app:
            app = replace_once(app, '  return generateReply({user});',
                '  return generateReply({user, prepared});', "send workspace")
        else:
            app = replace_once(app, '  return generateReply();', '  return generateReply({prepared});', "send workspace")
        reply_anchor = reply_with_options if has_reply_options else reply_without_options
        app = replace_once(app, reply_anchor, '''async function generateReply(opts = {}) {
  const prepared = opts.prepared || await strataPrepareReply();
  if (!strataReplyCurrent(prepared)) return;
  const workspacePath = prepared.path;''', "reply workspace")
    reply_messages = 'finishing ? finishMessages(m) : apiMessages()' if has_reply_options else 'apiMessages()'
    request_start = f'  const body = {{model: health.model, messages: {reply_messages}, stream: true,'
    replacements = [
        ('function saveChat() {',
         'function saveChat() {\n  if (window.strataHistory) { window.strataHistory.changed(true); return; }',
         "saveChat"),
        ('function setBusy(on) {',
         'function setBusy(on) {\n  window.strataHistory?.busy(on);\n  window.strataContext?.busy(on);\n  window.strataWorkspace?.busy(on);\n  window.strataModels?.busy(on);\n  if (on) window.strataSystemProfile?.refresh();', "setBusy"),
        ('async function send() {',
         'async function send() {\n  if (!window.strataHistory?.ready || busy) return;\n'
         '  const workspaceChat = window.strataHistory.currentId;\n'
         '  if (!await window.strataModels?.prepare()) return;\n'
         '  if (busy || !window.strataHistory.ready || workspaceChat !== window.strataHistory.currentId) return;\n'
         '  const workspacePath = await window.strataWorkspace.prepare();\n'
         '  if (!workspacePath || busy || !window.strataHistory.ready || workspaceChat !== window.strataHistory.currentId) return;', "send guard"),
        ('  $("composer-hint").textContent = on ? "" : "Shift+Enter: new line";',
         '  $("composer-hint").textContent = on ? "" : "Shift+Enter: new line";\n'
         '  window.strataModels?.syncControls();', "model send controls"),
        ('  setBusy(true);', '  setBusy(true);\n  window.strataHistory?.changed(true);', "user turn save"),
        (request_start,
         request_start + ' strata_system_profile: true, strata_context_compaction: true, '
         'strata_chat_id: window.strataHistory.currentId, strata_workspace: workspacePath,',
         "system profile request"),
        ('        if (j.strata_mcp) onTool(m, j.strata_mcp);',
         '        if (j.strata_context) window.strataContext?.onEvent(m, j.strata_context);\n'
         '        if (j.strata_mcp) onTool(m, j.strata_mcp);', "context progress"),
        ('        if (!frame) frame = requestAnimationFrame(paint);',
         '        window.strataHistory?.changed();\n        if (!frame) frame = requestAnimationFrame(paint);',
         "stream save"),
        ('loadHealth().then(loadMcp).then(() => { if (startQuestion)',
         'loadHealth().then(loadMcp).then(async () => { await window.strataHistoryBoot; if (startQuestion)',
         "startup restore"),
    ]
    if modern:
        # These hooks moved or changed shape; the other anchors remain shared
        # with 0.2.6 and must still match exactly once.
        replacements = [(old, new, label) for old, new, label in replacements
                        if label not in ("saveChat", "send guard", "model send controls", "user turn save", "context progress",
                                         "startup restore")]  # 0.2.11: /?q= only fills the box, nothing to hold back
        turn_save_modern = ('  busy = {controller, msg: m, cut: false, cutAfterTool: false};\n'
                            '  setBusy(true);\n  paintLive();')
        turn_save_old = '  setBusy(true);\n  paintLive();'
        turn_save_anchor = turn_save_modern if turn_save_modern in app else turn_save_old
        replacements += [
            ('  if (settings.chatEdit) syncActions();',
             '  window.strataModels?.syncControls();\n  if (settings.chatEdit) syncActions();', "model send controls"),
            (turn_save_anchor,
             turn_save_anchor.replace('  setBusy(true);\n', '  setBusy(true);\n  window.strataHistory?.changed(true);\n', 1),
             "user turn save"),
            ('        if (j.strata_mcp) {',
             '        if (j.strata_context) window.strataContext?.onEvent(m, j.strata_context);\n        if (j.strata_mcp) {',
             "context progress"),
        ]
    for old, new, label in replacements:
        app = replace_once(app, old, new, label)
    app = mobile_interactions(app)
    return {
        **extra_assets,
        "": ("text/html; charset=utf-8", html.encode()),
        "/web/app.js": ("text/javascript; charset=utf-8", app.encode()),
        "/web/chat-history.js": ("text/javascript; charset=utf-8", (ASSETS / "chat-history.js").read_bytes()),
        "/web/chat-history.css": ("text/css; charset=utf-8", (ASSETS / "chat-history.css").read_bytes()),
        "/web/system-profile.js": ("text/javascript; charset=utf-8", (ASSETS / "system-profile.js").read_bytes()),
        "/web/system-profile.css": ("text/css; charset=utf-8", (ASSETS / "system-profile.css").read_bytes()),
        "/web/context-compaction.js": ("text/javascript; charset=utf-8", (ASSETS / "context-compaction.js").read_bytes()),
        "/web/context-compaction.css": ("text/css; charset=utf-8", (ASSETS / "context-compaction.css").read_bytes()),
        "/web/workspace.js": ("text/javascript; charset=utf-8", (ASSETS / "workspace.js").read_bytes()),
        "/web/workspace.css": ("text/css; charset=utf-8", (ASSETS / "workspace.css").read_bytes()),
        "/web/model-switching.js": ("text/javascript; charset=utf-8", (ASSETS / "model-switching.js").read_bytes()),
        "/web/model-switching.css": ("text/css; charset=utf-8", (ASSETS / "model-switching.css").read_bytes()),
        "/web/mobile.css": ("text/css; charset=utf-8", (ASSETS / "mobile.css").read_bytes()),
        "/web/mobile.js": ("text/javascript; charset=utf-8", (ASSETS / "mobile.js").read_bytes()),
        "/web/desktop-compat.js": ("text/javascript; charset=utf-8", (ASSETS / "desktop-compat.js").read_bytes()),
        "/web/data-transfer.js": ("text/javascript; charset=utf-8", (ASSETS / "data-transfer.js").read_bytes()),
    }


def install_assets(namespace, assets):
    original_factory = namespace["make_handler"]

    def make_handler(service):
        parent = original_factory(service)

        class HistoryWebHandler(parent):
            def do_GET(self):
                path = self.path.split("?", 1)[0].rstrip("/")
                if path not in assets:
                    return super().do_GET()
                content_type, body = assets[path]
                self.send_response(200)
                self.send_header("Content-Type", content_type)
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        return HistoryWebHandler

    namespace["make_handler"] = make_handler


def main():
    if len(sys.argv) < 2:
        raise SystemExit("Usage: strata-web-launch.py SOURCE_DIRECTORY [server arguments ...]")
    source = Path(sys.argv.pop(1)).resolve(strict=True)
    assets = web_assets(source)
    if sys.argv[1:] == ["--check-history-integration"]:
        print("Strata history integration: all upstream anchors and assets verified")
        return 0
    # The upstream module remains responsible for the engine, lifecycle and APIs.
    sys.path.insert(0, str(source))
    server = source / "serve" / "server.py"
    sys.argv[0] = str(server)
    loaded = runpy.run_path(str(server), run_name="strata_server")
    namespace = loaded["main"].__globals__
    spec = importlib.util.spec_from_file_location("strata_helper_topology", ASSETS / "helper-topology.py")
    helper_topology = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(helper_topology)
    helper_topology.install(namespace)
    spec = importlib.util.spec_from_file_location("strata_gpu_telemetry", ASSETS / "gpu-telemetry.py")
    gpu_telemetry = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(gpu_telemetry)
    gpu_telemetry.install(namespace)
    spec = importlib.util.spec_from_file_location("strata_win11_topology", ASSETS / "win11-topology.py")
    win11_topology = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(win11_topology)
    win11_topology.install(namespace)
    spec = importlib.util.spec_from_file_location("strata_context_compaction", ASSETS / "context-compaction.py")
    compaction = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = compaction
    spec.loader.exec_module(compaction)
    spec = importlib.util.spec_from_file_location("strata_context_integration", ASSETS / "context-integration.py")
    context_integration = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = context_integration
    spec.loader.exec_module(context_integration)
    # This must precede make_handler wrappers and the MCP round-limit patch.
    context_integration.install(namespace, compaction.Compactor)
    spec = importlib.util.spec_from_file_location("strata_local_history", ASSETS / "chat-history.py")
    history = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = history
    spec.loader.exec_module(history)
    history.install(namespace, on_delete=compaction.delete_chat)
    spec = importlib.util.spec_from_file_location("strata_system_profile", ASSETS / "system-profile.py")
    profile = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = profile
    spec.loader.exec_module(profile)
    profile.install(namespace)
    spec = importlib.util.spec_from_file_location("strata_mcp_rounds", ASSETS / "mcp-rounds.py")
    rounds = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = rounds
    spec.loader.exec_module(rounds)
    rounds.install(namespace)
    spec = importlib.util.spec_from_file_location("strata_workspace", ASSETS / "workspace.py")
    workspace = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = workspace
    spec.loader.exec_module(workspace)
    workspace.install(namespace)
    spec = importlib.util.spec_from_file_location("strata_model_switching", ASSETS / "model-switching.py")
    models = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = models
    spec.loader.exec_module(models)
    tokenizer_spec = importlib.util.spec_from_file_location("strata_native_tokenizer", ASSETS / "native_tokenizer.py")
    native_tokenizer = importlib.util.module_from_spec(tokenizer_spec)
    tokenizer_spec.loader.exec_module(native_tokenizer)
    models.install(namespace, native_tokenizer.load_pack)
    spec = importlib.util.spec_from_file_location("strata_desktop_compat", ASSETS / "desktop-compat.py")
    desktop_compat = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = desktop_compat
    spec.loader.exec_module(desktop_compat)
    desktop_compat.install(namespace)
    spec = importlib.util.spec_from_file_location("strata_browser_tools", ASSETS / "browser-tools.py")
    browser_tools = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = browser_tools
    spec.loader.exec_module(browser_tools)
    browser_tools.install(namespace)
    install_assets(namespace, assets)
    return namespace["main"]()


if __name__ == "__main__":
    raise SystemExit(main())
