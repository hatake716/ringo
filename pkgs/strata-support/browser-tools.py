"""The local service's isolated browser MCP and its truthful Settings switch.

Only this managed server is changed. User MCP configuration, workspaces, model
settings and browser profiles are never edited. A fresh browser must launch
successfully before its tools are advertised to the local model.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import tempfile
import threading
from types import MethodType

SERVER_NAME = "strata-browser"
REQUIRED_TOOLS = {"browser_navigate", "browser_snapshot", "browser_click", "browser_type", "browser_tabs", "browser_close"}


class BrowserToolsError(ValueError):
    def __init__(self, message, status=400):
        super().__init__(message)
        self.status = status


def settings_path():
    root = Path(os.environ.get("XDG_CONFIG_HOME", str(Path.home() / ".config")))
    if not root.is_absolute():
        raise ValueError("XDG_CONFIG_HOME must be an absolute directory")
    return root / "strata" / "browser-tool.json"


class BrowserTools:
    def __init__(self, server_type, *, command=None, path=None):
        self.server_type = server_type
        self.command = command if command is not None else os.environ.get("STRATA_BROWSER_MCP_COMMAND", "")
        self.path = Path(path) if path is not None else settings_path()
        self.lock = threading.RLock()
        self.hub = None
        self.server = None
        self.ready = False
        self.error = None
        self.enabled = False
        if self.path.exists():
            state = json.loads(self.path.read_text(encoding="utf-8"))
            if not isinstance(state, dict) or type(state.get("enabled")) is not bool:
                raise ValueError("ブラウザー設定を読み取れませんでした。")
            self.enabled = state["enabled"]

    def available(self):
        return bool(self.command and Path(self.command).is_absolute()
                    and Path(self.command).is_file() and os.access(self.command, os.X_OK))

    def view(self):
        with self.lock:
            ready = bool(self.ready and self.server and self.server.status == "ready"
                         and self.server.transport and self.server.transport.alive())
            found = self.available()
            return {"enabled": self.enabled, "found": found, "ready": ready,
                    "name": "Chromium", "isolated": True, "mode": "automatic",
                    "tools": len(self.server.tools) if ready else 0,
                    "missing": None if found else "component",
                    "error": self.error if self.error else
                    "ブラウザーツールとの接続が切れています。再度有効にしてください。" if self.enabled and not ready else None}

    def _save(self, enabled):
        self.path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        fd, temporary = tempfile.mkstemp(prefix=".browser-tool-", dir=self.path.parent)
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                json.dump({"enabled": enabled}, handle)
                handle.write("\n")
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary, self.path)
        finally:
            if os.path.exists(temporary):
                os.unlink(temporary)

    def attach(self, hub):
        if SERVER_NAME in hub.servers:
            raise ValueError("予約済みのブラウザーサーバー名が使用されています。")
        self.hub = hub
        original_routes, original_call, original_start = hub.routes, hub.call, hub.start
        manager = self

        def routes(_hub):
            rows = original_routes()
            if not (manager.enabled and manager.ready):
                rows = {name: row for name, row in rows.items() if row[0].name != SERVER_NAME}
                _hub._routes = rows
            return rows

        def call(_hub, name, arguments, cancel=None):
            # A previously prepared request may still carry an old tool name.
            if name.startswith(SERVER_NAME + "__") and not (manager.enabled and manager.ready):
                return {"server": SERVER_NAME, "tool": name.split("__", 1)[-1], "ok": False,
                        "text": "error: ブラウザーツールは無効です。", "chars": 0, "truncated": False, "ms": 0}
            return original_call(name, arguments, cancel)

        def start(_hub, wait=False):
            original_start(wait=wait)
            if manager.enabled:
                try:
                    manager.configure(True, persist=False)
                except BrowserToolsError:
                    # Failed browser startup does not prevent normal chats.
                    pass

        hub.routes = MethodType(routes, hub)
        hub.call = MethodType(call, hub)
        hub.start = MethodType(start, hub)
        return hub

    def configure(self, enabled, *, persist=True):
        if type(enabled) is not bool:
            raise BrowserToolsError("ブラウザーを使うかどうかを指定してください。")
        with self.lock:
            if not self.hub:
                raise BrowserToolsError("ツールサービスを準備できませんでした。", 503)
            if enabled and not self.available():
                raise BrowserToolsError("ブラウザーツールがこのインストールに含まれていません。", 503)
            previous = self.server
            if enabled and not self.view()["ready"]:
                server = self.server_type(SERVER_NAME, {"command": self.command, "args": []},
                                          {**self.hub.settings, "start_timeout_s": 20})
                try:
                    if not server.start() or not REQUIRED_TOOLS.issubset({t["name"] for t in server.tools}):
                        raise RuntimeError("required browser tools are unavailable")
                    probe = server.call("browser_tabs", {"action": "list"}, 20)
                    if probe.get("isError"):
                        raise RuntimeError("the isolated browser could not be opened")
                    # The readiness check opens no network page and leaves no tab.
                    closed = server.call("browser_close", {}, 10)
                    if closed.get("isError"):
                        raise RuntimeError("the readiness browser could not be closed")
                    if persist:
                        self._save(True)
                except Exception as error:
                    server.close()
                    self.error = "ブラウザーを起動できませんでした。インストールと実行環境を確認してください。"
                    raise BrowserToolsError(self.error, 503) from error
                self.server, self.ready, self.error = server, True, None
                self.hub.servers = {**self.hub.servers, SERVER_NAME: server}
            elif persist:
                self._save(enabled)
            self.enabled = enabled
            if not enabled:
                self.ready, self.server, self.error = False, None, None
                self.hub.servers = {name: server for name, server in self.hub.servers.items() if name != SERVER_NAME}
                self.hub._routes = {name: row for name, row in self.hub._routes.items() if row[0].name != SERVER_NAME}
            if previous and previous is not self.server:
                previous.close()
            return self.view()


def wrap_handler(base, service, manager):
    class BrowserToolsHandler(base):
        def do_GET(self):
            if self.path.split("?", 1)[0].rstrip("/") != "/browser-tool":
                return super().do_GET()
            if self._authorized():
                self._json(200, manager.view())

        def do_PUT(self):
            if self.path.split("?", 1)[0].rstrip("/") != "/browser-tool":
                # Other wrappers own routes such as the revision-checked chat
                # archive. Keep their PUT handling and authorization intact.
                inherited = getattr(super(), "do_PUT", None)
                return inherited() if inherited else self.send_error(405)
            if not self._authorized() or not self._own_page("browser tools can be changed"):
                return
            timeout = self.connection.gettimeout()
            self.body_read = True
            try:
                self.connection.settimeout(15)
                if self.headers.get("Transfer-Encoding"):
                    raise BrowserToolsError("Content-Length が必要です。")
                length = int(self.headers.get("Content-Length", "0"))
                if not 0 < length <= 128:
                    raise BrowserToolsError("ブラウザー設定の形式が不正です。")
                raw = self.rfile.read(length)
                if len(raw) != length:
                    raise BrowserToolsError("設定を最後まで読み取れませんでした。")
                change = json.loads(raw)
                if not isinstance(change, dict) or set(change) != {"enabled"} or type(change["enabled"]) is not bool:
                    raise BrowserToolsError("ブラウザーを使うかどうかだけを指定してください。")
                # Hold admission while the browser is checked so a new model
                # request cannot begin with half of the old tool inventory.
                with service.admission_changed:
                    if service.admission_reserved or service.active_cancels:
                        raise BrowserToolsError("実行中の応答が完了してからブラウザー設定を変更してください。", 409)
                    result = manager.configure(change["enabled"])
                self._json(200, result)
            except BrowserToolsError as error:
                self._json(error.status, {"error": {"message": str(error)}})
            except (OSError, ValueError, UnicodeError):
                self._json(400, {"error": {"message": "ブラウザー設定を保存できませんでした。"}})
            finally:
                self.connection.settimeout(timeout)

    return BrowserToolsHandler


def install(namespace):
    if namespace.get("_strata_browser_tools"):
        return namespace["_strata_browser_tools"]
    original_factory = namespace["hub_from_config"]
    globals_ = original_factory.__globals__
    manager = BrowserTools(globals_["McpServer"])

    def hub_from_config(*args, **kwargs):
        hub = original_factory(*args, **kwargs)
        if hub is None:
            hub = globals_["McpHub"]({}, globals_["settings_from"](args[0] if args else {}))
        return manager.attach(hub)

    original_handler = namespace["make_handler"]
    namespace["hub_from_config"] = hub_from_config
    namespace["make_handler"] = lambda service: wrap_handler(original_handler(service), service, manager)
    namespace["_strata_browser_tools"] = manager
    return manager
