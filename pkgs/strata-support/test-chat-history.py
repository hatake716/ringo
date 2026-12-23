"""Archive durability, lost-update prevention, body limits and HTTP access tests."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
from pathlib import Path
import sqlite3
import stat
import tempfile
import threading
import unittest
import uuid


SPEC = importlib.util.spec_from_file_location("chat_history", Path(__file__).with_name("chat-history.py"))
history = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(history)


class ArchiveTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.path = Path(self.directory.name) / "archive" / "chat-history.sqlite3"
        self.store = history.ChatHistoryStore(self.path)
        self.identifier = str(uuid.uuid4())

    def tearDown(self):
        self.directory.cleanup()

    def payload(self, **changes):
        return {"title": "日本語の会話", "revision": 0,
                "messages": [{"role": "user", "text": "こんにちは"}], **changes}

    def assertError(self, status, operation):
        with self.assertRaises(history.HistoryError) as caught:
            operation()
        self.assertEqual(caught.exception.status, status)
        return caught.exception

    def test_reopen_preserves_unicode_images_and_complete_tool_chain(self):
        messages = [
            {"role": "user", "text": "この画像を確認して保存 🐈", "time": 1,
             "images": [{"name": "赤.png", "url": "data:image/png;base64,aGVsbG8="}],
             "files": [{"name": "資料.txt", "text": "資料の内容"}]},
            {"role": "assistant", "text": "保存しました。", "thinking": "確認します。",
             "api_messages": [
                 {"role": "assistant", "tool_calls": [{"id": "call-1", "type": "function",
                   "function": {"name": "write_file", "arguments": '{"path":"結果.txt"}'}}]},
                 {"role": "tool", "tool_call_id": "call-1", "content": "保存完了"}],
             "tools": [{"name": "write_file", "output": "保存完了", "elapsed": 0.4}]},
        ]
        saved = self.store.put(self.identifier, self.payload(messages=messages))
        self.assertEqual(saved["revision"], 1)
        reopened = history.ChatHistoryStore(self.path)
        self.assertEqual(reopened.get(self.identifier), saved)
        self.assertEqual(reopened.get(self.identifier)["messages"], messages)
        self.assertEqual(reopened.list()[0]["message_count"], 2)
        self.assertNotIn("messages", reopened.list()[0])

    def test_workspace_is_durable_for_empty_chats_and_missing_field_preserves_it(self):
        workspace = "/home/takeshi/作業フォルダー/removed-project"
        saved = self.store.put(self.identifier, self.payload(messages=[], workspace=workspace))
        self.assertEqual(saved["workspace"], workspace)
        reopened = history.ChatHistoryStore(self.path)
        self.assertEqual(reopened.get(self.identifier)["workspace"], workspace)
        self.assertEqual(reopened.list()[0]["workspace"], workspace)
        self.assertEqual(reopened.list()[0]["message_count"], 0)
        # A browser tab using the preceding API cannot clear a newer selection.
        saved = reopened.put(self.identifier, self.payload(revision=1))
        self.assertEqual(saved["workspace"], workspace)
        saved = reopened.put(self.identifier, self.payload(revision=2, workspace=None))
        self.assertIsNone(saved["workspace"])

    def test_workspace_conflicts_and_delete_protect_existing_selection(self):
        original = self.store.put(self.identifier, self.payload(workspace="/tmp/project-a"))
        conflict = self.assertError(409, lambda: self.store.put(
            self.identifier, self.payload(workspace="/tmp/project-b")))
        self.assertEqual(conflict.current["workspace"], "/tmp/project-a")
        self.assertEqual(self.store.get(self.identifier), original)
        self.store.delete(self.identifier, 1)
        with closing(sqlite3.connect(self.path)) as connection:
            self.assertIsNone(connection.execute("SELECT workspace FROM conversations WHERE id=?", (self.identifier,)).fetchone()[0])

    def test_workspace_validation_is_structural_and_does_not_require_existing_folder(self):
        for workspace in ("relative/project", "", "~/project", False, 123, [], {}, "/tmp/\0bad", "/" + "x" * 4096):
            self.assertError(400, lambda: self.store.put(self.identifier, self.payload(workspace=workspace)))
        self.assertEqual(self.store.list(), [])
        saved = self.store.put(self.identifier, self.payload(workspace="/nonexistent/history-only-folder"))
        self.assertEqual(saved["workspace"], "/nonexistent/history-only-folder")

    def test_v1_database_migrates_without_losing_messages_revisions_or_tombstones(self):
        path = Path(self.directory.name) / "legacy.sqlite3"
        deleted_id = str(uuid.uuid4())
        with closing(sqlite3.connect(path)) as connection, connection:
            connection.execute("""CREATE TABLE conversations (
                id TEXT PRIMARY KEY, title TEXT NOT NULL, messages TEXT NOT NULL,
                created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                revision INTEGER NOT NULL, message_count INTEGER NOT NULL,
                preview TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0)""")
            connection.execute("INSERT INTO conversations VALUES (?,?,?,?,?,?,?,?,?)",
                               (self.identifier, "以前の会話", json.dumps(self.payload()["messages"]), 10, 20, 7, 1, "こんにちは", 0))
            connection.execute("INSERT INTO conversations VALUES (?,?,?,?,?,?,?,?,?)",
                               (deleted_id, "", "[]", 1, 2, 3, 0, "", 1))
            connection.execute("PRAGMA user_version=1")
        migrated = history.ChatHistoryStore(path)
        old = migrated.get(self.identifier)
        self.assertEqual(old["messages"], self.payload()["messages"])
        self.assertEqual((old["created_at"], old["updated_at"], old["revision"]), (10, 20, 7))
        self.assertIsNone(old["workspace"])
        self.assertError(404, lambda: migrated.get(deleted_id))
        self.assertError(409, lambda: migrated.put(deleted_id, self.payload()))
        saved = migrated.put(self.identifier, self.payload(revision=7, workspace="/tmp/new-workspace"))
        self.assertEqual(history.ChatHistoryStore(path).get(self.identifier), saved)
        with closing(sqlite3.connect(path)) as connection:
            self.assertEqual(connection.execute("PRAGMA user_version").fetchone()[0], 2)

    def test_database_permissions_are_private_even_with_public_parent(self):
        self.path.parent.chmod(0o755)
        self.path.chmod(0o644)
        history.ChatHistoryStore(self.path)
        self.store.put(self.identifier, self.payload())
        for file in self.path.parent.iterdir():
            self.assertEqual(stat.S_IMODE(file.stat().st_mode), 0o600)

    def test_database_symlink_is_rejected_without_changing_target(self):
        target = self.path.parent / "unrelated"
        target.write_text("keep")
        target.chmod(0o644)
        linked = self.path.parent / "linked.sqlite3"
        linked.symlink_to(target)
        with self.assertRaises(ValueError):
            history.ChatHistoryStore(linked)
        self.assertEqual(target.read_text(), "keep")
        self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o644)

    def test_revision_conflicts_do_not_overwrite_existing_data(self):
        first = self.store.put(self.identifier, self.payload())
        second = self.store.put(self.identifier, self.payload(revision=1, title="変更後"))
        self.assertEqual(second["revision"], 2)
        self.assertEqual(second["created_at"], first["created_at"])
        self.assertGreater(second["updated_at"], first["updated_at"])
        conflict = self.assertError(409, lambda: self.store.put(
            self.identifier, self.payload(revision=1, title="古いタブ")))
        self.assertEqual(conflict.response()["current"], second)
        self.assertEqual(self.store.get(self.identifier), second)

    def test_concurrent_writes_accept_exactly_one_matching_revision(self):
        self.store.put(self.identifier, self.payload())
        barrier = threading.Barrier(6)

        def update(index):
            barrier.wait()
            try:
                self.store.put(self.identifier, self.payload(revision=1, title=f"writer {index}"))
                return 200
            except history.HistoryError as error:
                return error.status

        with ThreadPoolExecutor(max_workers=6) as pool:
            results = list(pool.map(update, range(6)))
        self.assertEqual(results.count(200), 1)
        self.assertEqual(results.count(409), 5)
        self.assertEqual(self.store.get(self.identifier)["revision"], 2)

    def test_delete_requires_current_revision_and_prevents_stale_resurrection(self):
        self.store.put(self.identifier, self.payload())
        self.assertError(409, lambda: self.store.delete(self.identifier, 0))
        self.assertEqual(self.store.delete(self.identifier, 1), {"deleted": True, "id": self.identifier})
        self.assertEqual(self.store.list(), [])
        self.assertError(404, lambda: self.store.get(self.identifier))
        self.assertError(404, lambda: self.store.delete(self.identifier, 1))
        for revision in (0, 1, 2):
            conflict = self.assertError(409, lambda: self.store.put(
                self.identifier, self.payload(revision=revision)))
            self.assertIsNone(conflict.current)
        self.assertError(404, lambda: history.ChatHistoryStore(self.path).get(self.identifier))

    def test_reject_invalid_ids_roles_titles_revisions_and_nonfinite_json(self):
        for identifier in ("../../elsewhere", "abc", self.identifier.upper(), self.identifier + "/x"):
            self.assertError(400, lambda: self.store.put(identifier, self.payload()))
        for changes in ({"revision": True}, {"revision": -1}, {"revision": "1"},
                        {"revision": 1 << 64}, {"title": ""}, {"title": "x" * 513},
                        {"messages": {}}, {"messages": ["text"]},
                        {"messages": [{"role": []}]}, {"messages": [{"role": "unknown"}]},
                        {"messages": [{"role": "user", "text": float("nan")}]},
                        {"messages": [{"role": "user", "text": "\ud800"}]},
                        {"created_at": "yesterday"}):
            self.assertError(400, lambda: self.store.put(self.identifier, self.payload(**changes)))
        self.assertEqual(self.store.list(), [])

    def test_body_size_limit_leaves_original_unchanged(self):
        original = self.store.put(self.identifier, self.payload())
        self.assertError(413, lambda: self.store.put(self.identifier, self.payload(
            revision=1, messages=[{"role": "user", "text": "x" * history.MAX_BODY}])))
        self.assertEqual(self.store.get(self.identifier), original)

    def test_list_order_and_original_created_date(self):
        other = str(uuid.uuid4())
        self.store.put(self.identifier, self.payload(created_at=1000))
        self.store.put(other, self.payload(title="別の会話"))
        self.store.put(self.identifier, self.payload(revision=1, title="名前変更", created_at=2000))
        self.assertEqual(self.store.get(self.identifier)["created_at"], 1000)
        self.assertEqual(self.store.list()[0]["id"], self.identifier)


class TestHandler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def _authorized(self):
        if self.headers.get("Authorization") == "Bearer test-key":
            return True
        self.send_error(401)
        return False

    def _foreign_origin(self):
        return self.headers.get("Origin", "http://strata.local") != "http://strata.local"

    def _own_page(self, _):
        if self._foreign_origin():
            self.send_error(403)
            return False
        if self.headers.get("Content-Type") != "application/json":
            self.send_error(415)
            return False
        return True

    def _chunked(self):
        return False

    def do_GET(self):
        self.send_error(418)

    def do_POST(self):
        self.send_error(418)


class HttpTests(unittest.TestCase):
    payload = ArchiveTests.payload

    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.path = Path(self.directory.name) / "archive" / "chat-history.sqlite3"
        self.store = history.ChatHistoryStore(self.path)
        self.identifier = str(uuid.uuid4())
        self.deleted_contexts = []
        self.cleanup_error = None

        def cleanup(identifier):
            if self.cleanup_error is not None:
                raise self.cleanup_error
            self.deleted_contexts.append(identifier)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), history.wrap_handler(TestHandler, self.store, on_delete=cleanup))
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()
        self.directory.cleanup()

    def request(self, method, path, payload=None, headers=None):
        connection = http.client.HTTPConnection(*self.server.server_address, timeout=5)
        given = {"Authorization": "Bearer test-key", "Content-Type": "application/json", **(headers or {})}
        body = json.dumps(payload).encode() if payload is not None else None
        connection.request(method, path, body=body, headers=given)
        response = connection.getresponse()
        result = response.status, dict(response.getheaders()), response.read()
        connection.close()
        return result

    def test_http_crud_and_cache_protection(self):
        path = history.PREFIX + "/" + self.identifier
        status, headers, body = self.request("PUT", path, self.payload())
        self.assertEqual(status, 200)
        self.assertEqual(headers["Cache-Control"], "no-store")
        self.assertEqual(json.loads(body)["revision"], 1)
        self.assertEqual(self.request("GET", path)[0], 200)
        summaries = json.loads(self.request("GET", history.PREFIX)[2])
        self.assertEqual(summaries["chats"][0]["id"], self.identifier)
        self.assertEqual(self.request("POST", path, self.payload(revision=1))[0], 200)
        self.assertEqual(self.request("PUT", path, self.payload(revision=1))[0], 409)
        self.assertEqual(self.request("DELETE", path, {"revision": 2})[0], 200)
        self.assertEqual(self.request("GET", path)[0], 404)
        self.assertEqual(self.deleted_contexts, [self.identifier])

    def test_http_workspace_persists_and_older_clients_preserve_it(self):
        path = history.PREFIX + "/" + self.identifier
        status, _, body = self.request("PUT", path, self.payload(messages=[], workspace="/tmp/選択した作業"))
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body)["workspace"], "/tmp/選択した作業")
        status, _, body = self.request("PUT", path, self.payload(revision=1))
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body)["workspace"], "/tmp/選択した作業")
        status, _, body = self.request("GET", history.PREFIX)
        self.assertEqual(json.loads(body)["chats"][0]["workspace"], "/tmp/選択した作業")
        status, _, body = self.request("PUT", path, self.payload(revision=2, workspace=None))
        self.assertEqual(status, 200)
        self.assertIsNone(json.loads(body)["workspace"])

    def test_context_cleanup_preserves_history_on_failure_and_checks_revision_first(self):
        path = history.PREFIX + "/" + self.identifier
        self.assertEqual(self.request("PUT", path, self.payload())[0], 200)
        self.assertEqual(self.request("DELETE", path, {"revision": 0})[0], 409)
        self.assertEqual(self.deleted_contexts, [])
        self.cleanup_error = PermissionError("cache is read-only")
        status, _, body = self.request("DELETE", path, {"revision": 1})
        self.assertEqual(status, 503)
        self.assertIn("会話は保持されています", json.loads(body)["error"]["message"])
        self.assertEqual(self.store.get(self.identifier)["messages"], self.payload()["messages"])
        self.cleanup_error = None
        self.assertEqual(self.request("DELETE", path, {"revision": 1})[0], 200)
        self.assertEqual(self.deleted_contexts, [self.identifier])

    def test_http_auth_origin_content_type_and_route_scope(self):
        path = history.PREFIX + "/" + self.identifier
        for method in ("GET", "PUT", "POST", "DELETE"):
            self.assertEqual(self.request(method, path, self.payload(), {"Authorization": ""})[0], 401)
            self.assertEqual(self.request(method, path, self.payload(), {"Origin": "https://foreign.example"})[0], 403)
        self.assertEqual(self.request("PUT", path, self.payload(), {"Content-Type": "text/plain"})[0], 415)
        self.assertEqual(self.request("GET", "/v1/models")[0], 418)
        self.assertEqual(self.request("POST", "/v1/chat/completions", {})[0], 418)
        self.assertEqual(self.request("GET", history.PREFIX + "/../../bad")[0], 400)

    def test_http_rejects_oversized_declared_body_before_reading(self):
        self.assertEqual(self.request("PUT", history.PREFIX + "/" + self.identifier,
                                     headers={"Content-Length": str(history.MAX_BODY + 1)})[0], 413)


if __name__ == "__main__":
    unittest.main(verbosity=2)
