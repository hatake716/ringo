"""Native exports: actual filesystem writes and authenticated HTTP requests."""

import base64
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
from pathlib import Path
import stat
import tempfile
import threading
import unittest


spec = importlib.util.spec_from_file_location("desktop_compat", Path(__file__).with_name("desktop-compat.py"))
desktop = importlib.util.module_from_spec(spec)
spec.loader.exec_module(desktop)


class ExportTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.directory = Path(self.temp.name) / "ダウンロード"

    def tearDown(self):
        self.temp.cleanup()

    def test_unicode_export_is_private_and_existing_export_is_never_replaced(self):
        payload = {"name": "日本語の会話.md", "data": base64.b64encode("保存した会話\n".encode()).decode()}
        first = desktop.save_download(payload, self.directory)
        second = desktop.save_download(payload, self.directory)
        self.assertEqual(Path(first["path"]).read_text(), "保存した会話\n")
        self.assertNotEqual(first["path"], second["path"])
        self.assertEqual(stat.S_IMODE(Path(first["path"]).stat().st_mode), 0o600)

    def test_symlink_collision_is_not_followed_or_overwritten(self):
        self.directory.mkdir()
        target = Path(self.temp.name) / "keep"
        target.write_text("original")
        (self.directory / "chat.json").symlink_to(target)
        result = desktop.save_download({"name": "chat.json", "data": "e30="}, self.directory)
        self.assertEqual(target.read_text(), "original")
        self.assertEqual(Path(result["path"]).name, "chat (1).json")

    def test_invalid_filenames_payloads_and_base64_create_nothing(self):
        for payload in ({"name": "../outside.json", "data": "e30="},
                        {"name": "/absolute.json", "data": "e30="},
                        {"name": "..\\outside.json", "data": "e30="},
                        {"name": ".hidden.json", "data": "e30="},
                        {"name": "run.sh", "data": "e30="},
                        {"name": "bad\n.json", "data": "e30="},
                        {"name": "chat.json", "data": "not base64!"},
                        {"name": "chat.json", "data": "e30=", "path": "/tmp"}):
            with self.subTest(payload=payload), self.assertRaises(ValueError):
                desktop.save_download(payload, self.directory)
        self.assertFalse(self.directory.exists())


class BaseHandler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def _json(self, status, payload):
        raw = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def _authorized(self):
        if self.headers.get("Authorization") == "Bearer test-key":
            return True
        self._json(401, {"error": {"message": "unauthorized"}})
        return False

    def _own_page(self, _):
        if not self.headers.get("Content-Type", "").startswith("application/json"):
            self._json(415, {"error": {"message": "JSON required"}})
            return False
        if self.headers.get("Origin") not in (None, "http://" + self.headers.get("Host")):
            self._json(403, {"error": {"message": "foreign origin"}})
            return False
        return True

    def do_POST(self):
        self._json(418, {"upstream": True})


class HttpTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.directory = Path(self.temp.name)
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), desktop.wrap_handler(BaseHandler, self.directory))
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()
        self.temp.cleanup()

    def request(self, body=None, headers=None, route="/desktop/download"):
        connection = http.client.HTTPConnection(*self.server.server_address, timeout=3)
        all_headers = {"Authorization": "Bearer test-key", "Content-Type": "application/json", **(headers or {})}
        connection.request("POST", route, body=json.dumps(body or {"name": "chat.json", "data": "e30="}), headers=all_headers)
        response = connection.getresponse()
        result = response.status, json.loads(response.read())
        connection.close()
        return result

    def test_authorized_same_origin_export_writes_exact_bytes(self):
        code, data = self.request()
        self.assertEqual(code, 200)
        self.assertTrue(data["saved"])
        self.assertEqual(Path(data["path"]).read_bytes(), b"{}")

    def test_key_origin_content_type_and_oversize_refuse_before_any_write(self):
        for headers, expected in (({"Authorization": "wrong"}, 401),
                                  ({"Origin": "https://foreign.test"}, 403),
                                  ({"Content-Type": "text/plain"}, 415),
                                  ({"Content-Length": str(desktop.MAX_BODY + 1)}, 413)):
            with self.subTest(headers=headers):
                self.assertEqual(self.request(headers=headers)[0], expected)
        self.assertEqual(list(self.directory.iterdir()), [])

    def test_other_routes_remain_upstream_and_bad_data_does_not_write(self):
        self.assertEqual(self.request(route="/v1/chat/completions")[0], 418)
        self.assertEqual(self.request({"name": "../bad.json", "data": "e30="})[0], 400)
        self.assertEqual(list(self.directory.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
