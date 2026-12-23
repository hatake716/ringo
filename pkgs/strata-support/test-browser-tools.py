#!/usr/bin/env python3
"""Managed-browser lifecycle, policy boundaries and an opt-in real MCP roundtrip."""
import importlib.util
import http.client
from http.server import ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
import uuid

HERE = Path(__file__).parent
spec = importlib.util.spec_from_file_location("browser_tools_tested", HERE / "browser-tools.py")
browser = importlib.util.module_from_spec(spec)
spec.loader.exec_module(browser)
SOURCE = Path(os.environ.get("STRATA_TEST_SOURCE", os.environ.get("STRATA_SOURCE", str(Path.home() / "src/Strata"))))
sys.path.insert(0, str(SOURCE))
from serve.mcp import McpHub, McpServer, result_text


class FakeServer:
    fail = False
    def __init__(self, name, cfg, settings):
        self.name, self.cfg, self.settings = name, cfg, settings
        self.tools = [{"name": name, "inputSchema": {}} for name in sorted(browser.REQUIRED_TOOLS)]
        self.status = "idle"
        self.transport = SimpleNamespace(alive=lambda: self.status == "ready")
        self.calls = []
        self.closed = False

    def start(self):
        self.status = "ready"
        return True

    def call(self, tool, arguments, timeout, cancel=None):
        self.calls.append((tool, arguments))
        return {"isError": self.fail, "content": [{"type": "text", "text": "ok"}]}

    def close(self):
        self.status, self.closed = "stopped", True


class ManagedBrowserTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.command = self.root / "browser-mcp"
        self.command.write_text("#!/bin/sh\nexit 0\n")
        self.command.chmod(0o700)
        self.path = self.root / "browser-tool.json"
        self.manager = browser.BrowserTools(FakeServer, command=str(self.command), path=self.path)
        self.hub = McpHub({"workspace": {"command": "/existing/workspace"}})
        self.workspace = self.hub.servers["workspace"]
        self.manager.attach(self.hub)

    def tearDown(self):
        self.temporary.cleanup()

    def test_default_is_off_and_does_not_start_a_browser(self):
        state = self.manager.view()
        self.assertFalse(state["enabled"])
        self.assertTrue(state["found"])
        self.assertFalse(state["ready"])
        self.assertIsNone(self.manager.server)
        self.assertEqual(list(self.hub.servers), ["workspace"])
        self.assertFalse(self.path.exists())

    def test_enable_checks_browser_launch_then_advertises_real_tools_and_preserves_workspace(self):
        self.manager.configure(True)
        self.assertEqual(self.manager.server.calls, [("browser_tabs", {"action": "list"}), ("browser_close", {})])
        self.assertTrue(self.manager.view()["ready"])
        self.assertIs(self.hub.servers["workspace"], self.workspace)
        self.assertEqual(self.workspace.cfg, {"command": "/existing/workspace"})
        self.assertIn("strata-browser__browser_navigate", self.hub.routes())
        self.assertEqual(json.loads(self.path.read_text()), {"enabled": True})
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)

    def test_disable_closes_only_managed_server_and_rejects_prepared_old_calls(self):
        self.manager.configure(True)
        managed = self.manager.server
        self.hub.routes()
        self.manager.configure(False)
        self.assertTrue(managed.closed)
        self.assertFalse(self.hub.call("strata-browser__browser_navigate", {"url": "http://localhost/"})["ok"])
        self.assertEqual(len(managed.calls), 2)
        self.assertNotIn("strata-browser__browser_navigate", self.hub.routes())
        self.assertIs(self.hub.servers["workspace"], self.workspace)
        self.assertEqual(json.loads(self.path.read_text()), {"enabled": False})

    def test_failed_launch_never_exposes_or_persists_tools(self):
        class FailedServer(FakeServer):
            fail = True
        self.manager.server_type = FailedServer
        with self.assertRaises(browser.BrowserToolsError) as raised:
            self.manager.configure(True)
        self.assertEqual(raised.exception.status, 503)
        self.assertFalse(self.manager.view()["enabled"])
        self.assertFalse(self.manager.view()["ready"])
        self.assertNotIn(browser.SERVER_NAME, self.hub.servers)
        self.assertFalse(self.path.exists())

    def test_missing_tools_or_executable_cannot_be_mistaken_for_ready(self):
        class IncompleteServer(FakeServer):
            def start(self):
                self.tools = [{"name": "browser_snapshot"}]
                return super().start()
        self.manager.server_type = IncompleteServer
        with self.assertRaises(browser.BrowserToolsError):
            self.manager.configure(True)
        self.command.unlink()
        self.assertFalse(self.manager.view()["found"])
        with self.assertRaises(browser.BrowserToolsError):
            self.manager.configure(True)

    def test_restarts_restore_saved_switch_and_recheck_browser(self):
        self.manager.configure(True)
        again = browser.BrowserTools(FakeServer, command=str(self.command), path=self.path)
        hub = again.attach(McpHub({}))
        self.assertFalse(again.view()["ready"])
        hub.start(wait=True)
        self.assertTrue(again.view()["ready"])
        self.assertEqual(len(again.server.calls), 2)

    def test_process_death_is_shown_and_explicit_enable_reconnects(self):
        self.manager.configure(True)
        previous = self.manager.server
        previous.status = "stopped"
        self.assertFalse(self.manager.view()["ready"])
        self.assertIsNotNone(self.manager.view()["error"])
        self.manager.configure(True)
        self.assertIsNot(self.manager.server, previous)
        self.assertTrue(previous.closed)

    def handler(self, payload, *, authorized=True, own=True, reserved=0):
        class Base:
            def _authorized(self): return authorized
            def _own_page(self, why): return own
            def _json(self, status, data): self.reply = (status, data)
        service = SimpleNamespace(admission_changed=threading.Condition(), admission_reserved=reserved, active_cancels=set())
        cls = browser.wrap_handler(Base, service, self.manager)
        handler = cls()
        raw = json.dumps(payload).encode()
        handler.path = "/browser-tool"
        handler.connection = SimpleNamespace(gettimeout=lambda: None, settimeout=lambda value: None)
        handler.headers = {"Content-Length": str(len(raw))}
        handler.rfile = io.BytesIO(raw)
        handler.reply = None
        handler.do_PUT()
        return handler.reply

    def test_mutation_requires_authentication_and_own_origin(self):
        self.assertIsNone(self.handler({"enabled": True}, authorized=False))
        self.assertIsNone(self.handler({"enabled": True}, own=False))
        self.assertFalse(self.path.exists())

    def test_active_model_request_returns_conflict_without_touching_tools(self):
        self.assertEqual(self.handler({"enabled": True}, reserved=1)[0], 409)
        self.assertFalse(self.path.exists())
        self.assertIsNone(self.manager.server)

    def test_only_boolean_switch_is_accepted_and_cannot_change_command(self):
        for payload in [{"enabled": 1}, {"enabled": "true"}, {"enabled": True, "command": "/other"}, []]:
            self.assertEqual(self.handler(payload)[0], 400)
        self.assertFalse(self.path.exists())


class BrowserArchiveRoutingTests(unittest.TestCase):
    """The last-installed browser wrapper must retain the archive's HTTP API."""

    def setUp(self):
        spec = importlib.util.spec_from_file_location("archive_routing_tested", HERE / "test-chat-history.py")
        archive = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(archive)
        self.temporary = tempfile.TemporaryDirectory()
        self.store = archive.history.ChatHistoryStore(Path(self.temporary.name) / "history.sqlite3")

        class Base(archive.TestHandler):
            def _foreign_origin(self):
                return self.headers.get("Origin", f"http://{self.headers['Host']}") != f"http://{self.headers['Host']}"

            def _json(self, status, payload):
                return self._history_json(status, payload)

        service = SimpleNamespace(admission_changed=threading.Condition(), admission_reserved=0, active_cancels=set())
        manager = SimpleNamespace(view=lambda: {"enabled": False, "ready": False})
        handler = browser.wrap_handler(archive.history.wrap_handler(Base, self.store), service, manager)
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.upstream = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()
        self.temporary.cleanup()

    def request(self, method, path, payload=None, headers=None):
        connection = http.client.HTTPConnection(*self.server.server_address, timeout=5)
        body = json.dumps(payload).encode() if payload is not None else None
        connection.request(method, path, body=body, headers={
            "Authorization": "Bearer test-key", "Origin": self.upstream,
            "Content-Type": "application/json", **(headers or {}),
        })
        response = connection.getresponse()
        result = response.status, dict(response.getheaders()), response.read()
        connection.close()
        return result

    def test_archive_create_update_conflict_and_delete_work_under_browser_wrapper(self):
        identifier = str(uuid.uuid4())
        path = f"/chat-history/{identifier}"
        payload = {"title": "作業履歴", "revision": 0, "messages": [{"role": "user", "text": "依頼を保持"}]}
        status, headers, body = self.request("PUT", path, payload)
        self.assertEqual(status, 200)
        self.assertTrue(headers["Content-Type"].startswith("application/json"))
        self.assertEqual(json.loads(body)["revision"], 1)
        self.assertEqual(self.store.get(identifier)["messages"], payload["messages"])
        status, _, body = self.request("PUT", path, {**payload, "revision": 1, "title": "変更後"})
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body)["revision"], 2)
        status, _, body = self.request("PUT", path, payload)
        self.assertEqual(status, 409)
        self.assertEqual(json.loads(body)["current"]["title"], "変更後")
        self.assertEqual(self.request("GET", path)[0], 200)
        self.assertEqual(self.request("DELETE", path, {"revision": 2})[0], 200)
        self.assertEqual(self.request("GET", path)[0], 404)
        self.assertEqual(self.request("GET", "/browser-tool")[0], 200)

    def test_delegated_archive_put_retains_auth_origin_and_content_type_checks(self):
        path = f"/chat-history/{uuid.uuid4()}"
        payload = {"title": "保持", "revision": 0, "messages": []}
        for headers, expected in (({"Authorization": ""}, 401),
                                  ({"Origin": "https://foreign.example"}, 403),
                                  ({"Content-Type": "text/plain"}, 415)):
            with self.subTest(headers=headers):
                self.assertEqual(self.request("PUT", path, payload, headers)[0], expected)
        self.assertEqual(self.store.list(), [])

@unittest.skipUnless(os.environ.get("STRATA_TEST_BROWSER_COMMAND"), "Set STRATA_TEST_BROWSER_COMMAND for an isolated real Chromium MCP roundtrip")
class RealBrowserTests(unittest.TestCase):
    def test_actual_mcp_model_routes_navigate_read_type_click_and_disable(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        class Page(BaseHTTPRequestHandler):
            def log_message(self, *args): pass
            def do_GET(self):
                body = b'<!doctype html><title>Strata isolated browser check</title><label>Name<input aria-label="Name"></label><button onclick="this.textContent=\'Clicked\'">Press me</button><h1>Local browser ready</h1>'
                self.send_response(200)
                self.send_header("Content-Type", "text/html")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
        page = ThreadingHTTPServer(("127.0.0.1", 0), Page)
        thread = threading.Thread(target=page.serve_forever, daemon=True)
        thread.start()
        hub = McpHub({})
        try:
            with tempfile.TemporaryDirectory() as temporary:
                manager = browser.BrowserTools(McpServer, command=os.environ["STRATA_TEST_BROWSER_COMMAND"], path=Path(temporary) / "browser.json")
                manager.attach(hub)
                manager.configure(True)
                self.assertTrue(manager.view()["ready"])
                self.assertIn("strata-browser__browser_navigate", hub.routes())
                def call(tool, args):
                    result = hub.call("strata-browser__" + tool, args)
                    self.assertTrue(result["ok"], result["text"])
                    return result["text"]
                opened = call("browser_navigate", {"url": f"http://127.0.0.1:{page.server_port}/"})
                self.assertIn("Strata isolated browser check", opened)
                opened = call("browser_snapshot", {})
                self.assertIn("Local browser ready", opened)
                textbox = re.search(r'textbox "Name" \[ref=([^\]]+)\]', opened).group(1)
                schemas = {tool["name"]: tool["inputSchema"] for tool in manager.server.tools}
                type_target = "target" if "target" in schemas["browser_type"]["properties"] else "ref"
                click_target = "target" if "target" in schemas["browser_click"]["properties"] else "ref"
                call("browser_type", {"element": "Name", type_target: textbox, "text": "Strata roundtrip"})
                typed = call("browser_snapshot", {})
                button = re.search(r'button "Press me" \[ref=([^\]]+)\]', typed).group(1)
                call("browser_click", {"element": "Press me", click_target: button})
                snapshot = call("browser_snapshot", {})
                self.assertIn("Strata roundtrip", snapshot)
                self.assertIn("Clicked", snapshot)
                manager.configure(False)
                self.assertFalse(hub.call("strata-browser__browser_snapshot", {})["ok"])
                self.assertEqual(hub.routes(), {})
        finally:
            hub.close()
            page.shutdown()
            page.server_close()


if __name__ == "__main__":
    unittest.main()
