"""Automatic profile context, live refresh, failure handling and HTTP access."""

import copy
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import os
from pathlib import Path
import tempfile
import threading
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("system_profile", Path(__file__).with_name("system-profile.py"))
profile_module = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(profile_module)


class TestHandler(BaseHTTPRequestHandler):
    """Minimal upstream contract; the wrapper itself serves real HTTP requests."""
    def log_message(self, *_):
        pass

    def _json(self, status, payload):
        body = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _authorized(self):
        if self.headers.get("Authorization") == "Bearer test-key":
            return True
        self._json(401, {"error": {"message": "unauthorized"}})
        return False

    def _foreign_origin(self):
        origin = self.headers.get("Origin", "")
        return bool(origin) and origin != "http://" + self.headers.get("Host", "")

    def _own_page(self, _):
        if not self.headers.get("Content-Type", "").startswith("application/json"):
            self._json(415, {"error": {"message": "send application/json"}})
            return False
        if self._foreign_origin():
            self._json(403, {"error": {"message": "foreign origin"}})
            return False
        return True

    def do_GET(self):
        self._json(418, {"upstream": True})

    def do_POST(self):
        if self._authorized():
            body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            self._openai(json.loads(body))

    def _openai(self, req):
        self._json(200, req)


class ProfileFixture:
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.path = Path(self.directory.name) / "SYSTEM_PROFILE.txt"
        self.path.write_text("CPU: テスト CPU\nアクセス: ホストユーザー", encoding="utf-8")
        self.profile = profile_module.SystemProfile(self.path)

    def tearDown(self):
        self.directory.cleanup()


class ProfileTests(ProfileFixture, unittest.TestCase):
    def test_default_path_and_absolute_override(self):
        with patch.dict(os.environ, {"STRATA_SYSTEM_PROFILE": str(self.path)}):
            self.assertEqual(profile_module.default_path(), self.path)
        with patch.dict(os.environ, {"STRATA_SYSTEM_PROFILE": ""}), \
             patch.object(Path, "home", return_value=Path("/example/home")):
            self.assertEqual(profile_module.default_path(), Path("/example/home/StrataWorkspace/SYSTEM_PROFILE.txt"))
        with self.assertRaises(profile_module.ProfileError):
            profile_module.SystemProfile("relative.txt").read()

    def test_reads_unicode_and_returns_metadata_without_contents(self):
        metadata, content = self.profile.read()
        self.assertEqual(content, self.path.read_text(encoding="utf-8"))
        self.assertEqual(metadata, {"loaded": True, "path": str(self.path),
            "bytes": len(self.path.read_bytes()), "sha256": hashlib.sha256(self.path.read_bytes()).hexdigest()})
        self.assertNotIn("テスト", json.dumps(metadata, ensure_ascii=False))

    def test_invalid_profiles_are_actionable_errors(self):
        for data, expected in ((b"", 503), (b" \n", 503), (b"\xff", 503),
                               (b"abc\0def", 503), (b"x" * (profile_module.MAX_BYTES + 1), 413)):
            with self.subTest(data_length=len(data)):
                self.path.write_bytes(data)
                with self.assertRaises(profile_module.ProfileError) as caught:
                    self.profile.read()
                self.assertEqual(caught.exception.status, expected)
                self.assertIn("SYSTEM_PROFILE.txt", str(caught.exception))
        self.path.unlink()
        with self.assertRaises(profile_module.ProfileError) as caught:
            self.profile.read()
        self.assertEqual(caught.exception.status, 503)

    def test_nonregular_files_are_rejected_without_blocking(self):
        self.path.unlink()
        os.mkfifo(self.path)
        with self.assertRaises(profile_module.ProfileError):
            self.profile.read()
        self.path.unlink()
        self.path.mkdir()
        with self.assertRaises(profile_module.ProfileError):
            self.profile.read()

    def test_injection_does_not_modify_original_request_and_keeps_system_prompt(self):
        captured = []

        class Capture:
            def _own_page(self, _):
                return True

            def _openai(self, req):
                captured.append(req)

        handler = profile_module.wrap_handler(Capture, self.profile)()
        req = {"strata_system_profile": True, "model": "local", "messages": [
            {"role": "system", "content": "既存の指示"}, {"role": "user", "content": "質問"}]}
        original = copy.deepcopy(req)
        handler._openai(req)
        handler._openai(req)
        self.assertEqual(req, original)
        for sent in captured:
            self.assertNotIn("strata_system_profile", sent)
            self.assertEqual(sent["messages"][1:], original["messages"][1:])
            self.assertEqual(sent["messages"][0]["role"], "system")
            self.assertTrue(sent["messages"][0]["content"].startswith("既存の指示\n\n"))
            self.assertIn(self.path.read_text(encoding="utf-8"), sent["messages"][0]["content"])
            self.assertEqual(len(sent["messages"]), 2)

    def test_existing_developer_text_parts_keep_their_role_and_contents(self):
        metadata, content = self.profile.read()
        messages = [{"role": "developer", "content": [{"type": "text", "text": "既存の指示"}]}]
        original = copy.deepcopy(messages)
        enriched = profile_module.with_context(messages, metadata, content)
        self.assertEqual(messages, original)
        self.assertEqual(len(enriched), 1)
        self.assertEqual(enriched[0]["role"], "developer")
        self.assertEqual(enriched[0]["content"][0], original[0]["content"][0])
        self.assertIn(content, enriched[0]["content"][1]["text"])

    def test_install_is_idempotent(self):
        namespace = {"make_handler": lambda _: TestHandler}
        installed = profile_module.install(namespace, self.path)
        first_handler_factory = namespace["make_handler"]
        self.assertIs(profile_module.install(namespace, self.path), installed)
        self.assertIs(namespace["make_handler"], first_handler_factory)
        self.assertTrue(issubclass(namespace["make_handler"](None), TestHandler))


class HttpTests(ProfileFixture, unittest.TestCase):
    def setUp(self):
        super().setUp()
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), profile_module.wrap_handler(TestHandler, self.profile))
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()
        super().tearDown()

    def request(self, method="GET", path="/system-profile", payload=None, headers=None):
        connection = http.client.HTTPConnection(*self.server.server_address, timeout=5)
        given = {"Authorization": "Bearer test-key", "Content-Type": "application/json", **(headers or {})}
        body = json.dumps(payload).encode() if payload is not None else None
        connection.request(method, path, body=body, headers=given)
        response = connection.getresponse()
        result = response.status, dict(response.getheaders()), json.loads(response.read())
        connection.close()
        return result

    def chat(self, **changes):
        return {"strata_system_profile": True, "messages": [{"role": "user", "content": "構成は？"}], **changes}

    def test_metadata_is_fresh_uncached_and_routes_other_gets_to_upstream(self):
        status, headers, first = self.request()
        self.assertEqual(status, 200)
        self.assertEqual(headers["Cache-Control"], "no-store")
        self.assertEqual(headers["X-Content-Type-Options"], "nosniff")
        self.path.write_text("構成変更: 新しい CPU", encoding="utf-8")
        second = self.request(path="/system-profile/?fresh=1")[2]
        self.assertNotEqual(first["sha256"], second["sha256"])
        self.assertEqual(self.request(path="/v1/models")[0], 418)
        self.assertEqual(self.request(path="/system-profile/private")[0], 418)

    def test_auth_and_origin_checks_happen_before_reading_local_data(self):
        with patch.object(self.profile, "read", side_effect=AssertionError("must not read")):
            for method, path, body in (("GET", "/system-profile", None),
                                        ("POST", "/v1/chat/completions", self.chat())):
                self.assertEqual(self.request(method, path, body, {"Authorization": ""})[0], 401)
                self.assertEqual(self.request(method, path, body, {"Origin": "https://foreign.example"})[0], 403)
            self.assertEqual(self.request("POST", "/v1/chat/completions", self.chat(),
                                         {"Content-Type": "text/plain"})[0], 415)

    def test_each_turn_reads_current_profile_including_after_atomic_replacement(self):
        first = self.request("POST", "/v1/chat/completions", self.chat())[2]
        replacement = self.path.with_suffix(".new")
        replacement.write_text("CPU: 更新後の CPU", encoding="utf-8")
        replacement.replace(self.path)
        second = self.request("POST", "/v1/chat/completions", self.chat())[2]
        self.assertIn("テスト CPU", first["messages"][0]["content"])
        self.assertIn("更新後の CPU", second["messages"][0]["content"])
        self.assertNotIn("テスト CPU", second["messages"][0]["content"])
        self.assertNotIn("strata_system_profile", second)

    def test_missing_profile_prevents_inference_and_retry_recovers(self):
        self.path.unlink()
        for method, path, body in (("GET", "/system-profile", None),
                                   ("POST", "/v1/chat/completions", self.chat())):
            status, headers, result = self.request(method, path, body)
            self.assertEqual(status, 503)
            self.assertEqual(headers["Cache-Control"], "no-store")
            self.assertEqual(result["error"]["type"], "system_profile_error")
        self.path.write_text("復旧した構成", encoding="utf-8")
        self.assertEqual(self.request("POST", "/v1/chat/completions", self.chat())[0], 200)

    def test_requests_without_boolean_opt_in_are_unchanged_and_need_no_file(self):
        self.path.unlink()
        request = {"messages": [{"role": "user", "content": "通常の API"}]}
        self.assertEqual(self.request("POST", "/v1/chat/completions", request)[2], request)
        for flag in (False, "true", 1, None):
            with self.subTest(flag=flag):
                result = self.request("POST", "/v1/chat/completions", {**request, "strata_system_profile": flag})
                self.assertEqual(result[0], 200)
                self.assertEqual(result[2], request)

    def test_malformed_messages_are_rejected(self):
        for messages in (None, "message", {}):
            self.assertEqual(self.request("POST", "/v1/chat/completions", self.chat(messages=messages))[0], 400)


if __name__ == "__main__":
    unittest.main(verbosity=2)
