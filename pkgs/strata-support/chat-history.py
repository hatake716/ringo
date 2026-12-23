"""Durable, private conversation archive for Strata's browser application.

The archive is independent of model/KV caches and has no expiry.  Every write
uses a revision supplied by the browser so a stale tab cannot overwrite a chat.
Message data and each conversation's workspace are stored; API credentials and
global browser settings are excluded.
"""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import sqlite3
import stat
import time
import uuid


MAX_BODY = 20 << 20
PREFIX = "/chat-history"
ROLES = {"system", "developer", "user", "assistant", "tool", "function"}


class HistoryError(Exception):
    def __init__(self, status, message, kind="invalid_request", current=None):
        super().__init__(message)
        self.status = status
        self.kind = kind
        self.current = current

    def response(self):
        result = {"error": {"type": self.kind, "message": str(self)}}
        if self.kind == "conflict":
            result["current"] = self.current
        return result


def conversation_id(value):
    try:
        if not isinstance(value, str) or str(uuid.UUID(value)) != value:
            raise ValueError()
    except (ValueError, AttributeError):
        raise HistoryError(400, "conversation id must be a canonical UUID") from None
    return value


def expected_revision(value):
    if type(value) is not int or not 0 <= value < (1 << 63) - 1:
        raise HistoryError(400, "revision must be a nonnegative integer")
    return value


def workspace_path(value):
    # History also restores chats whose folders have since moved or disappeared.
    # Filesystem existence/canonicalization belongs to the workspace API.
    if value is not None and (not isinstance(value, str) or not value.startswith("/")
                              or len(value) > 4096 or "\0" in value):
        raise HistoryError(400, "workspace must be null or an absolute directory path")
    return value


def default_path():
    explicit = os.environ.get("STRATA_HISTORY_DB")
    path = Path(explicit) if explicit else Path(
        os.environ.get("XDG_DATA_HOME", str(Path.home() / ".local/share"))
    ) / "strata/chat-history.sqlite3"
    if not path.is_absolute():
        raise ValueError("the chat history database path must be absolute")
    return path


def _json_bytes(value):
    try:
        data = json.dumps(value, ensure_ascii=False, allow_nan=False,
                          separators=(",", ":")).encode("utf-8")
    except (ValueError, TypeError, UnicodeError, RecursionError):
        raise HistoryError(400, "conversation must contain valid JSON") from None
    if len(data) > MAX_BODY:
        raise HistoryError(413, "conversation exceeds the 20 MiB storage limit")
    return data


def _preview(messages):
    for message in messages:
        if message.get("role") != "user":
            continue
        text = message.get("text", message.get("content", ""))
        if isinstance(text, list):
            text = " ".join(part.get("text", "") for part in text
                            if isinstance(part, dict) and isinstance(part.get("text"), str))
        if isinstance(text, str) and text.strip():
            return " ".join(text.split())[:160]
    return ""


class ChatHistoryStore:
    def __init__(self, path=None):
        self.path = Path(path) if path is not None else default_path()
        self.path.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
        # Create with private permissions before SQLite opens it.  Reject links
        # rather than changing permissions on an unrelated file through one.
        try:
            fd = os.open(self.path, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
        except FileExistsError:
            info = self.path.lstat()
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_nlink != 1:
                raise ValueError("chat history must be a regular file owned by the current user") from None
        else:
            os.close(fd)
        self.path.chmod(0o600)
        for suffix in ("-wal", "-shm", "-journal"):
            sidecar = Path(str(self.path) + suffix)
            if sidecar.exists() or sidecar.is_symlink():
                info = sidecar.lstat()
                if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid() or info.st_nlink != 1:
                    raise ValueError("chat history sidecar must be a regular file owned by the current user")
                sidecar.chmod(0o600)
        with self._connection() as connection:
            version = connection.execute("PRAGMA user_version").fetchone()[0]
            if version not in (0, 1, 2):
                raise ValueError("unsupported chat history database version")
            connection.execute("PRAGMA journal_mode=WAL")
            connection.execute("""CREATE TABLE IF NOT EXISTS conversations (
                id TEXT PRIMARY KEY, title TEXT NOT NULL, messages TEXT NOT NULL,
                created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                revision INTEGER NOT NULL, message_count INTEGER NOT NULL,
                preview TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0,
                workspace TEXT
            )""")
            columns = {row[1] for row in connection.execute("PRAGMA table_info(conversations)")}
            if "workspace" not in columns:
                connection.execute("ALTER TABLE conversations ADD COLUMN workspace TEXT")
            connection.execute("CREATE INDEX IF NOT EXISTS chats_updated ON conversations(deleted, updated_at DESC)")
            connection.execute("PRAGMA user_version=2")

    @contextmanager
    def _connection(self):
        connection = sqlite3.connect(str(self.path), timeout=10)
        connection.row_factory = sqlite3.Row
        try:
            connection.execute("PRAGMA synchronous=FULL")
            yield connection
            connection.commit()
        except BaseException:
            connection.rollback()
            raise
        finally:
            connection.close()

    @staticmethod
    def _document(row):
        if row is None or row["deleted"]:
            return None
        result = dict(row)
        result.pop("deleted")
        result["messages"] = json.loads(result["messages"])
        return result

    def list(self):
        with self._connection() as connection:
            rows = connection.execute("""SELECT id, title, created_at, updated_at, revision,
                message_count, preview, workspace FROM conversations WHERE deleted=0
                ORDER BY updated_at DESC, id""").fetchall()
        return [dict(row) for row in rows]

    def get(self, identifier):
        identifier = conversation_id(identifier)
        with self._connection() as connection:
            row = connection.execute("SELECT * FROM conversations WHERE id=?", (identifier,)).fetchone()
        result = self._document(row)
        if result is None:
            raise HistoryError(404, "conversation not found", "not_found")
        return result

    def put(self, identifier, payload):
        identifier = conversation_id(identifier)
        if not isinstance(payload, dict):
            raise HistoryError(400, "request body must be a JSON object")
        revision = expected_revision(payload.get("revision"))
        title = payload.get("title", "新しいチャット")
        if not isinstance(title, str) or not title.strip() or len(title) > 512:
            raise HistoryError(400, "title must contain between 1 and 512 characters")
        messages = payload.get("messages")
        if not isinstance(messages, list) or any(
            not isinstance(message, dict) or not isinstance(message.get("role"), str)
            or message["role"] not in ROLES for message in messages
        ):
            raise HistoryError(400, "messages must be an array of message objects with valid roles")
        _json_bytes(payload)
        encoded = _json_bytes(messages).decode("utf-8")
        workspace = workspace_path(payload.get("workspace"))
        now = time.time_ns() // 1_000_000
        created = payload.get("created_at", now)
        if type(created) is not int or not 0 <= created <= now + 300_000:
            raise HistoryError(400, "created_at must be a valid Unix timestamp in milliseconds")
        with self._connection() as connection:
            connection.execute("BEGIN IMMEDIATE")
            previous = connection.execute("SELECT * FROM conversations WHERE id=?", (identifier,)).fetchone()
            if (previous is None and revision != 0) or (previous is not None and (
                previous["deleted"] or previous["revision"] != revision
            )):
                raise HistoryError(409, "conversation changed in another tab; reload or save a copy",
                                   "conflict", self._document(previous))
            if previous is not None:
                created = previous["created_at"]
                if "workspace" not in payload:
                    workspace = previous["workspace"]
            # Millisecond ties otherwise make the recently edited chat appear
            # behind a different conversation, depending on its random UUID.
            latest = connection.execute("SELECT MAX(updated_at) FROM conversations").fetchone()[0]
            if latest is not None:
                now = max(now, latest + 1)
            connection.execute("""INSERT INTO conversations
                (id,title,messages,created_at,updated_at,revision,message_count,preview,workspace,deleted)
                VALUES (?,?,?,?,?,?,?,?,?,0) ON CONFLICT(id) DO UPDATE SET
                title=excluded.title, messages=excluded.messages, updated_at=excluded.updated_at,
                revision=excluded.revision, message_count=excluded.message_count, preview=excluded.preview,
                workspace=excluded.workspace""",
                (identifier, title, encoded, created, now, revision + 1, len(messages), _preview(messages), workspace))
            return self._document(connection.execute(
                "SELECT * FROM conversations WHERE id=?", (identifier,)).fetchone())

    def delete(self, identifier, revision):
        identifier = conversation_id(identifier)
        revision = expected_revision(revision)
        with self._connection() as connection:
            connection.execute("BEGIN IMMEDIATE")
            previous = connection.execute("SELECT * FROM conversations WHERE id=?", (identifier,)).fetchone()
            if previous is None or previous["deleted"]:
                raise HistoryError(404, "conversation not found", "not_found")
            if previous["revision"] != revision:
                raise HistoryError(409, "conversation changed in another tab; reload before deleting",
                                   "conflict", self._document(previous))
            # Keep an empty tombstone: a disconnected tab must not resurrect a
            # conversation after another tab deletes it.
            connection.execute("""UPDATE conversations SET title='', messages='[]', preview='',
                workspace=NULL, message_count=0, deleted=1, revision=revision+1, updated_at=? WHERE id=?""",
                (time.time_ns() // 1_000_000, identifier))
        return {"deleted": True, "id": identifier}


def wrap_handler(base, store, bad_body=(), on_delete=None):
    class HistoryHandler(base):
        def _history_json(self, status, payload):
            body = json.dumps(payload, ensure_ascii=False, allow_nan=False).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def _history_body(self):
            self.body_read = True
            timeout = self.connection.gettimeout()
            try:
                self.connection.settimeout(15)
                if self._chunked():
                    raw = self._read_chunked(MAX_BODY, deadline=time.monotonic() + 15)
                else:
                    try:
                        length = int(self.headers.get("Content-Length", "0"))
                    except ValueError:
                        raise HistoryError(400, "invalid Content-Length") from None
                    if length < 0:
                        raise HistoryError(400, "invalid Content-Length")
                    if length > MAX_BODY:
                        self.close_connection = True
                        raise HistoryError(413, "conversation exceeds the 20 MiB request limit")
                    raw = self.rfile.read(length)
                    if len(raw) != length:
                        raise HistoryError(400, "incomplete request body")
                def invalid_constant(_):
                    raise ValueError("nonfinite JSON number")
                value = json.loads(raw, parse_constant=invalid_constant)
                if not isinstance(value, dict):
                    raise HistoryError(400, "request body must be a JSON object")
                return value
            except (ValueError, UnicodeError, RecursionError):
                raise HistoryError(400, "request body must contain valid JSON") from None
            except TimeoutError:
                raise HistoryError(408, "chat history request timed out") from None
            finally:
                self.connection.settimeout(timeout)

        def _history(self, method):
            path = self.path.split("?", 1)[0].rstrip("/")
            if path != PREFIX and not path.startswith(PREFIX + "/"):
                return False
            if not self._authorized():
                return True
            if method == "GET":
                if self._foreign_origin():
                    self._history_json(403, {"error": {"message": "chat history is available only to Strata's own page"}})
                    return True
            elif not self._own_page("chat history can be changed"):
                return True
            try:
                if path == PREFIX:
                    if method != "GET":
                        raise HistoryError(405, "use a conversation UUID when modifying chat history")
                    result = {"chats": store.list(), "storage": "disk"}
                else:
                    identifier = conversation_id(path[len(PREFIX) + 1:])
                    if method == "GET":
                        result = store.get(identifier)
                    elif method in ("PUT", "POST"):
                        result = store.put(identifier, self._history_body())
                    else:
                        revision = expected_revision(self._history_body().get("revision"))
                        if on_delete is not None:
                            current = store.get(identifier)
                            if current["revision"] != revision:
                                raise HistoryError(409, "conversation changed in another tab; reload before deleting",
                                                   "conflict", current)
                            try:
                                on_delete(identifier)
                            except (OSError, sqlite3.Error) as error:
                                raise HistoryError(503, "要約データを削除できませんでした。会話は保持されています。再試行してください。",
                                                   "storage_error") from error
                        result = store.delete(identifier, revision)
                self._history_json(200, result)
            except HistoryError as error:
                self._history_json(error.status, error.response())
            except bad_body as error:
                self._history_json(error.status, {"error": {"message": str(error)}})
            except sqlite3.Error as error:
                print(f"[strata] chat history storage error: {error}", flush=True)
                self._history_json(503, {"error": {"type": "storage_error", "message":
                    "chat history storage is unavailable; this change has not been saved"}})
            return True

        def do_GET(self):
            if not self._history("GET"):
                return super().do_GET()

        def do_POST(self):
            if not self._history("POST"):
                return super().do_POST()

        def do_PUT(self):
            if not self._history("PUT"):
                inherited = getattr(super(), "do_PUT", None)
                return inherited() if inherited else self.send_error(405)

        def do_DELETE(self):
            if not self._history("DELETE"):
                inherited = getattr(super(), "do_DELETE", None)
                return inherited() if inherited else self.send_error(405)

    return HistoryHandler


def install(namespace, db_path=None, on_delete=None):
    """Wrap the live make_handler global without changing upstream source files."""
    namespace = namespace["main"].__globals__ if callable(namespace.get("main")) else namespace
    if namespace.get("_strata_chat_history_store") is not None:
        return namespace["_strata_chat_history_store"]
    store = ChatHistoryStore(db_path)
    original = namespace["make_handler"]
    namespace["make_handler"] = lambda service: wrap_handler(original(service), store, namespace.get("BadBody", ()), on_delete)
    namespace["_strata_chat_history_store"] = store
    return store
