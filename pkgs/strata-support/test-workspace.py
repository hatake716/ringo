"""Workspace browsing and the real HTTP -> worker -> stdio MCP tool chain."""

from concurrent.futures import ThreadPoolExecutor
import copy
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch
import urllib.error
import urllib.parse
import urllib.request
import uuid


HERE = Path(__file__).parent
SOURCE = Path(os.environ.get("STRATA_SOURCE", str(Path.home() / "src/Strata")))
sys.path.insert(0, str(SOURCE))
from serve import server, test_mcp as upstream
from serve.mcp import McpHub


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, HERE / filename)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


workspace = load("test_workspace_module", "workspace.py")
integration = load("test_workspace_context", "context-integration.py")
history = load("test_workspace_history", "chat-history.py")
profile = load("test_workspace_profile", "system-profile.py")
rounds = load("test_workspace_rounds", "mcp-rounds.py")


class PassthroughCompactor:
    def __init__(self, svc, prepare):
        self.messages = []

    def compact(self, messages, tools, kwargs, cancel, **_):
        self.messages.append(copy.deepcopy(messages))
        if False:
            yield
        return messages


class CommandTimeoutTests(unittest.TestCase):
    def test_run_command_timeout_is_extended_only_for_local_strata_agent(self):
        def server(name="strata-workspace", kind="stdio"):
            return type("Server", (), {"kind": kind, "info": {"name": name}})()
        args = {"command": "sleep 1", "timeout_seconds": 180}
        self.assertEqual(workspace.command_timeout(server(), "run_command", args, 150), 185)
        self.assertEqual(workspace.command_timeout(server(), "run_command", args, 500), 500)
        self.assertEqual(args, {"command": "sleep 1", "timeout_seconds": 180})
        for name, kind, tool, arguments in (("other", "stdio", "run_command", args),
                                            ("strata-workspace", "http", "run_command", args),
                                            ("strata-workspace", "stdio", "other", args)):
            self.assertEqual(workspace.command_timeout(server(name, kind), tool, copy.deepcopy(arguments), 150), 150)
        for value in (None, True, False, "180", 0, -1, 3601, float("nan"), float("inf"), 10**100):
            self.assertEqual(workspace.command_timeout(server(), "run_command", {"command": "x", "timeout_seconds": value}, 150), 150)
        self.assertEqual(workspace.command_timeout(server(), "run_command", {"command": "x"}, 150), 150)


class PathTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)

    def tearDown(self):
        self.temp.cleanup()

    def test_validation_canonicalizes_existing_dirs_without_creating_anything(self):
        (self.root / "日本語の作業").mkdir()
        (self.root / "link").symlink_to(self.root / "日本語の作業", target_is_directory=True)
        self.assertEqual(workspace.validate_path(str(self.root / "link/..")), str(self.root))
        self.assertEqual(workspace.validate_path(str(self.root / "link")), str(self.root / "日本語の作業"))
        with patch.dict(os.environ, {"HOME": str(self.root)}):
            self.assertEqual(workspace.validate_path("~/日本語の作業"), str(self.root / "日本語の作業"))
        (self.root / "file").write_text("ordinary file")
        for value in ("relative", "", None, 42, "x\0y", "x" * 4097, str(self.root / "file"), str(self.root / "missing")):
            with self.subTest(value=str(value)[:60]), self.assertRaises(workspace.WorkspaceError):
                workspace.validate_path(value)
        self.assertFalse((self.root / "missing").exists())
        with patch.object(workspace.os, "access", return_value=False), self.assertRaises(workspace.WorkspaceError) as raised:
            workspace.validate_path(str(self.root))
        self.assertEqual(raised.exception.status, 403)

    def test_browse_sort_pagination_filter_hidden_and_bounded_scan(self):
        for name in ("Zoo", "alpha", "beta", ".hidden", "日本語"):
            (self.root / name).mkdir()
        (self.root / "file").touch()
        browser = workspace.WorkspaceBrowser(lambda: str(self.root))
        first = browser.browse({"limit": ["2"]})
        self.assertEqual([item["name"] for item in first["directories"]], ["alpha", "beta"])
        self.assertEqual(first["next_offset"], 2)
        second = browser.browse({"limit": ["2"], "offset": ["2"]})
        self.assertEqual([item["name"] for item in second["directories"]], ["Zoo", "日本語"])
        self.assertFalse(second["has_more"])
        self.assertEqual(browser.browse({"q": ["ALP"]})["directories"][0]["name"], "alpha")
        self.assertEqual(browser.browse({"hidden": ["true"]})["directories"][0]["name"], ".hidden")
        with patch.object(workspace, "MAX_SCAN", 2):
            self.assertTrue(browser.browse({})["truncated"])
        for query in ({"limit": ["0"]}, {"offset": ["-1"]}, {"limit": ["300"]}, {"hidden": ["perhaps"]}):
            with self.assertRaises(workspace.WorkspaceError):
                browser.browse(query)

    def test_current_context_preserves_original_system_and_content_parts(self):
        for content in ("Original system", [{"type": "text", "text": "Original system"}]):
            messages = [{"role": "system", "content": content}, {"role": "user", "content": "continue"}]
            before = copy.deepcopy(messages)
            updated = workspace.with_context(messages, str(self.root))
            self.assertEqual(messages, before)
            self.assertEqual(len(updated), 2)
            self.assertEqual(updated[1], before[1])
            self.assertIn("Original system", str(updated[0]))
            self.assertIn(str(self.root), str(updated[0]))
            self.assertIn("この指定を優先", str(updated[0]))

    def test_default_uses_agent_config_without_writing(self):
        config = self.root / "strata/agent.json"
        config.parent.mkdir()
        config.write_text(json.dumps({"workspace": str(self.root)}))
        before = config.read_bytes()
        with patch.dict(os.environ, {"XDG_CONFIG_HOME": str(self.root)}):
            with patch.object(workspace.os, "environ", {k: v for k, v in os.environ.items() if k != "STRATA_AGENT_WORKSPACE"}):
                self.assertEqual(workspace.configured_default(), str(self.root))
        self.assertEqual(config.read_bytes(), before)

    def test_deleted_default_allows_explicit_browsing_without_execution_fallback(self):
        deleted = str(self.root / "deleted-default")
        browser = workspace.WorkspaceBrowser(lambda: deleted)
        result = browser.browse({"path": [str(self.root)]})
        self.assertEqual(result["path"], str(self.root))
        self.assertEqual(result["default_path"], deleted)
        self.assertIn("default_error", result)
        result = browser.browse({})
        self.assertEqual(result["path"], str(Path.home().resolve()))
        self.assertEqual(result["default_path"], deleted)
        self.assertIn("default_error", result)
        with self.assertRaises(workspace.WorkspaceError):
            workspace.validate_path(result["default_path"])


class IntegrationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory()
        cls.base_path = Path(cls.temp.name)
        cls.default = cls.base_path / "default"
        cls.default.mkdir()
        cls.profile_path = cls.base_path / "SYSTEM_PROFILE.txt"
        cls.profile_path.write_text("TEST_PROFILE_STAYS: default=/previous-static-default")
        integration.install(vars(server), PassthroughCompactor)
        history.install(vars(server), db_path=cls.base_path / "history.sqlite3")
        profile.install(vars(server), path=cls.profile_path)
        rounds.install(vars(server))
        workspace.install(vars(server), default_provider=lambda: str(cls.default))

    @classmethod
    def tearDownClass(cls):
        cls.temp.cleanup()

    def test_outer_hub_timeout_can_be_lower_than_inner_request(self):
        self.start(upstream.call_script("workspace__run_command", command="sleep 0.2; printf done", timeout_seconds=1), '</think>Done')
        self.hub.settings["timeout_s"] = 0.05
        code, text = self.post(strata_workspace=str(self.selected), strata_mcp=True)
        self.assertEqual(code, 200, text)
        events = self.results(text)
        self.assertEqual(len(events), 1)
        event = events[0]
        data = json.loads(event["text"])
        self.assertTrue(event["ok"], event)
        self.assertEqual(data["exit_code"], 0, data)
        self.assertEqual(data["output"], "done", data)
        self.assertFalse(data["timed_out"], data)
        self.assertEqual(data["cwd"], str(self.selected), data)

    def test_inner_request_timeout_is_preserved_past_outer_default(self):
        self.start(upstream.call_script("workspace__run_command", command="sleep 2", timeout_seconds=.1), '</think>Done')
        self.hub.settings["timeout_s"] = 0.05
        code, text = self.post(strata_workspace=str(self.selected), strata_mcp=True)
        self.assertEqual(code, 200, text)
        events = self.results(text)
        self.assertEqual(len(events), 1)
        event = events[0]
        self.assertFalse(event["ok"], event)
        self.assertTrue(event["text"].startswith("error: "), event)
        data = json.loads(event["text"].removeprefix("error: "))
        self.assertTrue(data["timed_out"], data)
        self.assertEqual(data["cwd"], str(self.selected), data)

    def setUp(self):
        self.case = tempfile.TemporaryDirectory(dir=self.base_path)
        self.selected = Path(self.case.name) / "選択したフォルダー"
        self.selected.mkdir()
        agent_bin = shutil.which("strata-agent-mcp") or str(HERE.parent.parent / "apps/strata-rs/target/release/strata-agent-mcp")
        self.hub = McpHub({"workspace": {"command": agent_bin, "args": [],
                    "env": {"STRATA_AGENT_WORKSPACE": str(self.default)}}},
                    {"timeout_s": 10, "max_result_chars": 16000, "max_rounds": 0})
        self.hub.start(wait=True)
        self.httpd = None

    def tearDown(self):
        if self.httpd:
            self.httpd.shutdown()
            self.httpd.server_close()
        self.hub.close()
        self.case.cleanup()

    def start(self, *scripts):
        tok = upstream.ByteTokenizer()
        self.engine = upstream.ScriptedEngine(tok, list(scripts) or ["</think>answer"], max_context=32768)
        self.svc = upstream.Service(self.engine, tok, upstream.ChatTemplate(SOURCE / "serve/chat_template.jinja"))
        self.svc.mcp = self.hub
        self.httpd = server.serve(self.svc, port=0)
        self.base = f"http://127.0.0.1:{self.httpd.server_address[1]}"

    def request(self, route, payload=None, headers=None, raw=None):
        data = raw if raw is not None else json.dumps(payload).encode() if payload is not None else None
        req = urllib.request.Request(self.base + route, data=data,
            headers={**({"Content-Type": "application/json"} if data is not None else {}), **(headers or {})})
        try:
            with urllib.request.urlopen(req, timeout=20) as response:
                return response.status, response.read().decode()
        except urllib.error.HTTPError as response:
            return response.code, response.read().decode()

    def post(self, **fields):
        body = {"model": "test", "messages": [{"role": "user", "content": "Check this folder"}],
                "stream": True, **fields}
        return self.request("/v1/chat/completions", body)

    def results(self, text):
        return [c["strata_mcp"] for c in upstream.ToolLoop.chunks(text)
                if c.get("strata_mcp", {}).get("event") == "result"]

    def test_browse_validation_authentication_and_origin(self):
        self.start()
        (self.selected / "child").mkdir()
        code, text = self.request("/workspace?" + urllib.parse.urlencode({"path": str(self.selected)}))
        self.assertEqual(code, 200, text)
        result = json.loads(text)
        self.assertEqual(result["default_path"], str(self.default))
        self.assertEqual(result["directories"], [{"name": "child", "path": str(self.selected / "child")}])
        code, text = self.request("/workspace/validate", {"path": str(self.selected / "child/..")})
        self.assertEqual(code, 200, text)
        self.assertEqual(json.loads(text)["path"], str(self.selected))
        for route, data in (("/workspace", None), ("/workspace/validate", {"path": str(self.selected)})):
            code, text = self.request(route, data, headers={"Origin": "https://untrusted.example"})
            self.assertEqual(code, 403, text)
        code, text = self.request("/workspace/validate", {"path": str(self.selected)}, headers={"Content-Type": "text/plain"})
        self.assertEqual(code, 415, text)
        self.svc.api_key = "test-key"
        code, text = self.request("/workspace")
        self.assertEqual(code, 401, text)
        code, text = self.request("/workspace", headers={"Authorization": "Bearer test-key"})
        self.assertEqual(code, 200, text)

    def test_authenticated_lan_page_uses_host_folders_history_settings_and_tools(self):
        # Browsers opened at a LAN IP send that IP in Host and Origin, rather
        # than localhost. Exercise the actual handler stack with those headers;
        # the test transport stays on loopback and never exposes a listener.
        self.start(upstream.call_script("workspace__write_file", path="phone.txt", content="chosen on phone"),
                   upstream.call_script("workspace__read_file", path="phone.txt"),
                   upstream.call_script("workspace__run_command", command="pwd"), "</think>Complete")
        self.svc.api_key = "test-lan-key"
        headers = {"Host": "192.168.0.10:8080", "Origin": "http://192.168.0.10:8080",
                   "Authorization": "Bearer test-lan-key"}
        (self.selected / "host-child").mkdir()
        code, text = self.request("/workspace?" + urllib.parse.urlencode({"path": str(self.selected)}),
                                  headers=headers)
        self.assertEqual(code, 200, text)
        self.assertEqual(json.loads(text)["directories"],
                         [{"name": "host-child", "path": str(self.selected / "host-child")}])
        code, text = self.request("/workspace/validate", {"path": str(self.selected / "host-child/..")},
                                  headers=headers)
        self.assertEqual(code, 200, text)
        chosen = json.loads(text)["path"]
        self.assertEqual(chosen, str(self.selected))

        for route in ("/system-profile", "/mcp", "/settings", "/metrics", "/status", "/v1/models"):
            with self.subTest(route=route):
                code, text = self.request(route, headers=headers)
                self.assertEqual(code, 200, text)
        code, text = self.request("/settings", {"defaults": {"temperature": 0.6}}, headers=headers)
        self.assertEqual(code, 200, text)
        code, text = self.request("/settings", headers=headers)
        self.assertEqual(json.loads(text)["defaults"]["temperature"], 0.6)

        identifier = str(uuid.uuid4())
        payload = {"revision": 0, "title": "Phone-selected PC folder", "messages": [], "workspace": chosen}
        code, text = self.request("/chat-history/" + identifier, payload, headers=headers)
        self.assertEqual(code, 200, text)
        code, text = self.request("/chat-history/" + identifier, headers=headers)
        self.assertEqual(code, 200, text)
        self.assertEqual(json.loads(text)["workspace"], chosen)

        body = {"model": "test", "messages": [{"role": "user", "content": "Use the PC folder chosen on phone"}],
                "stream": True, "strata_workspace": chosen, "strata_mcp": True,
                "strata_system_profile": True, "strata_context_compaction": True, "strata_chat_id": identifier}
        code, text = self.request("/v1/chat/completions", body, headers=headers)
        self.assertEqual(code, 200, text)
        results = self.results(text)
        self.assertEqual(len(results), 3, text)
        self.assertTrue(all(result["ok"] for result in results), results)
        values = [json.loads(result["text"]) for result in results]
        self.assertEqual(values[1]["content"], "1: chosen on phone")
        self.assertEqual(values[2]["cwd"], chosen)
        self.assertEqual(values[2]["output"].strip(), chosen)
        self.assertEqual((self.selected / "phone.txt").read_text(), "chosen on phone")
        self.assertFalse((self.default / "phone.txt").exists())
        self.assertTrue(all("TEST_PROFILE_STAYS" in messages[0]["content"]
                            and chosen in messages[0]["content"]
                            for messages in self.svc._strata_context_compactor.messages))

    def test_lan_folder_and_tool_requests_still_require_key_and_same_origin(self):
        self.start(upstream.call_script("workspace__write_file", path="must-not-write.txt", content="oops"))
        self.svc.api_key = "test-lan-key"
        host_headers = {"Host": "192.168.0.10:8080", "Origin": "http://192.168.0.10:8080"}
        for route, payload in (("/workspace", None), ("/system-profile", None), ("/mcp", None),
                               ("/chat-history", None), ("/workspace/validate", {"path": str(self.selected)})):
            with self.subTest(route=route):
                code, text = self.request(route, payload, headers=host_headers)
                self.assertEqual(code, 401, text)
        headers = {**host_headers, "Authorization": "Bearer test-lan-key", "Origin": "http://foreign.example"}
        for route, payload in (("/workspace", None), ("/system-profile", None), ("/chat-history", None),
                               ("/workspace/validate", {"path": str(self.selected)}),
                               ("/v1/chat/completions", {"messages": [{"role": "user", "content": "hello"}],
                                                          "strata_mcp": True,
                                                          "strata_workspace": str(self.selected)})):
            with self.subTest(route=route):
                code, text = self.request(route, payload, headers=headers)
                self.assertEqual(code, 403, text)
        self.assertFalse(self.engine.prompts)
        self.assertFalse((self.selected / "must-not-write.txt").exists())

    def test_invalid_paths_and_bodies_fail_before_generation_or_writes(self):
        self.start()
        for value in (None, "", "relative", str(self.selected / "missing")):
            code, text = self.post(strata_workspace=value, strata_mcp=True)
            self.assertIn(code, (400, 404), text)
            self.assertEqual(json.loads(text)["error"]["type"], "workspace_error")
        code, text = self.request("/workspace/validate", raw=b"[")
        self.assertEqual(code, 400, text)
        code, text = self.request("/workspace/validate", raw=b"x" * (workspace.MAX_BODY + 1))
        self.assertEqual(code, 413, text)
        self.assertFalse(self.engine.prompts)
        self.assertFalse((self.selected / "missing").exists())

    def test_selected_directory_reaches_every_actual_mcp_round_with_all_integrations(self):
        self.start(upstream.call_script("workspace__workspace_info"),
                   upstream.call_script("workspace__write_file", path="relative.txt", content="selected value"),
                   upstream.call_script("workspace__read_file", path="relative.txt"),
                   upstream.call_script("workspace__run_command", command="pwd"), "</think>Complete")
        messages = [{"role": "system", "content": "ORIGINAL_SYSTEM"}, {"role": "user", "content": "Use chosen folder"}]
        code, text = self.post(strata_workspace=str(self.selected), strata_mcp=True, strata_system_profile=True,
                    strata_context_compaction=True, strata_chat_id=str(uuid.uuid4()), messages=messages)
        self.assertEqual(code, 200, text)
        results = self.results(text)
        self.assertEqual(len(results), 4, text)
        self.assertTrue(all(result["ok"] for result in results), results)
        values = [json.loads(result["text"]) for result in results]
        self.assertEqual(values[0]["workspace"], str(self.selected))
        self.assertEqual(values[2]["content"], "1: selected value")
        self.assertEqual(values[3]["cwd"], str(self.selected))
        self.assertEqual(values[3]["output"].strip(), str(self.selected))
        self.assertEqual((self.selected / "relative.txt").read_text(), "selected value")
        self.assertFalse((self.default / "relative.txt").exists())
        self.assertEqual(len(self.svc._strata_context_compactor.messages), 5)
        for captured in self.svc._strata_context_compactor.messages:
            first = captured[0]["content"]
            for keep in ("ORIGINAL_SYSTEM", "TEST_PROFILE_STAYS", str(self.selected), "この指定を優先"):
                self.assertIn(keep, first)
        self.assertEqual(self.hub.settings["max_rounds"], 0)

    def test_no_field_keeps_default_and_does_not_inject_workspace(self):
        self.start(upstream.call_script("workspace__workspace_info"), "</think>Done")
        code, text = self.post(strata_mcp=True)
        self.assertEqual(code, 200, text)
        self.assertEqual(json.loads(self.results(text)[0]["text"])["workspace"], str(self.default))
        self.assertNotIn("現在の作業フォルダー", self.engine.prompt_text(0))

    def test_parallel_calls_keep_each_selected_root_and_default(self):
        other = Path(self.case.name) / "second"
        other.mkdir()
        barrier = threading.Barrier(3)
        cancel = threading.Event()
        routes = self.hub.routes()
        self.assertIn("workspace__write_file", routes)
        before_cwd = os.getcwd()

        def use(path, marker):
            proxy = workspace.WorkspaceHub(self.hub, str(path)) if path else self.hub
            barrier.wait(timeout=5)
            response = proxy.call("workspace__run_command", {"command": "sleep 0.08; pwd"}, cancel)
            self.assertTrue(response["ok"], response)
            response = json.loads(response["text"])
            expected = path or self.default
            self.assertEqual(response["cwd"], str(expected))
            self.assertEqual(response["output"].strip(), str(expected))
            response = proxy.call("workspace__write_file", {"path": "concurrent.txt", "content": marker}, cancel)
            self.assertTrue(response["ok"], response)
            response = proxy.call("workspace__workspace_info", {}, cancel)
            self.assertEqual(json.loads(response["text"])["workspace"], str(expected))
            self.assertIsNone(workspace._current_workspace.get())

        with ThreadPoolExecutor(max_workers=3) as pool:
            futures = [pool.submit(use, path, marker) for path, marker in
                       ((self.selected, "first"), (other, "second"), (None, "default"))]
            for future in futures:
                future.result(timeout=15)
        self.assertEqual((self.selected / "concurrent.txt").read_text(), "first")
        self.assertEqual((other / "concurrent.txt").read_text(), "second")
        self.assertEqual((self.default / "concurrent.txt").read_text(), "default")
        (self.default / "concurrent.txt").unlink()
        self.assertEqual(os.getcwd(), before_cwd)

    def test_deleted_selected_path_fails_in_agent_without_default_fallback(self):
        self.hub.routes()
        selected = workspace.WorkspaceHub(self.hub, str(self.selected))
        self.selected.rmdir()
        response = selected.call("workspace__write_file", {"path": "must-not-write.txt", "content": "oops"})
        self.assertFalse(response["ok"], response)
        self.assertFalse((self.default / "must-not-write.txt").exists())

    def test_stale_agent_rejected_and_unrelated_servers_never_receive_metadata(self):
        self.hub.routes()
        selected = workspace.WorkspaceHub(self.hub, str(self.selected))
        agent = self.hub.servers["workspace"]
        agent.info["version"] = "2.0.0"
        response = selected.call("workspace__workspace_info", {})
        self.assertFalse(response["ok"], response)
        self.assertIn("再起動", response["text"])
        token = workspace._current_workspace.set(str(self.selected))
        try:
            agent.info["name"] = "another-server"
            self.assertNotIn("_meta", workspace.call_params(agent, "some-tool", {}))
            agent.info["name"], agent.info["version"], agent.kind = "strata-workspace", "2.1.0", "http"
            self.assertNotIn("_meta", workspace.call_params(agent, "some-tool", {}))
        finally:
            workspace._current_workspace.reset(token)

    def test_workspace_selection_has_same_origin_gate_even_without_tools(self):
        self.start()
        payload = {"messages": [{"role": "user", "content": "hello"}], "strata_workspace": str(self.selected)}
        code, text = self.request("/v1/chat/completions", payload, headers={"Origin": "https://untrusted.example"})
        self.assertEqual(code, 403, text)
        self.assertFalse(self.engine.prompts)


if __name__ == "__main__":
    unittest.main(verbosity=2)
