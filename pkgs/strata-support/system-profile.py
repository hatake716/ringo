"""Fresh host context for Strata browser chats, independent of chat history."""

import hashlib
import json
import os
from pathlib import Path
import stat


MAX_BYTES = 256 * 1024
PREFIX = "/system-profile"
REQUEST_FLAG = "strata_system_profile"


class ProfileError(Exception):
    def __init__(self, status, message):
        super().__init__(message)
        self.status = status

    def response(self):
        return {"error": {"type": "system_profile_error", "message": str(self)}}


def default_path():
    explicit = os.environ.get("STRATA_SYSTEM_PROFILE")
    return Path(explicit) if explicit else Path.home() / "StrataWorkspace/SYSTEM_PROFILE.txt"


class SystemProfile:
    def __init__(self, path=None):
        self.path = Path(path) if path is not None else default_path()

    def read(self):
        """Read once, with a byte limit even if the file changes during the read."""
        if not self.path.is_absolute():
            raise ProfileError(503, "STRATA_SYSTEM_PROFILE に SYSTEM_PROFILE.txt の絶対パスを設定してください。")
        try:
            # Nonblocking open also prevents a mistakenly configured FIFO from
            # hanging the web server before the regular-file check can run.
            fd = os.open(self.path, os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC)
            with os.fdopen(fd, "rb") as stream:
                info = os.fstat(stream.fileno())
                if not stat.S_ISREG(info.st_mode):
                    raise ProfileError(503, f"システム情報を読み込めません。通常のテキストファイルを指定してください: {self.path}")
                if info.st_size > MAX_BYTES:
                    raise ProfileError(413, f"SYSTEM_PROFILE.txt は 256 KiB 以内にしてください: {self.path}")
                data = stream.read(MAX_BYTES + 1)
        except OSError as error:
            raise ProfileError(503, f"システム情報を読み込めません。ファイルの存在と読み取り権限を確認してください: {self.path}") from error
        if len(data) > MAX_BYTES:
            raise ProfileError(413, f"SYSTEM_PROFILE.txt は 256 KiB 以内にしてください: {self.path}")
        try:
            content = data.decode("utf-8-sig")
        except UnicodeDecodeError as error:
            raise ProfileError(503, f"SYSTEM_PROFILE.txt を UTF-8 形式で保存してください: {self.path}") from error
        if not content.strip() or "\0" in content:
            raise ProfileError(503, f"SYSTEM_PROFILE.txt に有効なシステム説明を保存してください: {self.path}")
        metadata = {"loaded": True, "path": str(self.path), "bytes": len(data),
                    "sha256": hashlib.sha256(data).hexdigest()}
        return metadata, content


def context_message(metadata, content):
    return {"role": "system", "content": (
        "このチャットでは、ホスト上の SYSTEM_PROFILE.txt を自動で読み込んでいます。\n"
        "以下の資料を、この PC の構成・作業場所・利用可能なツールとアクセス範囲の前提として参照してください。\n"
        "資料に記載された確認日時に注意し、変化し得る状態や操作結果は必要に応じてツールで確認してください。\n"
        "実際の OS 権限とツールの結果を優先し、資料を読んだだけで操作を実行したとは報告しないでください。\n"
        f"読み込み元: {metadata['path']}\n"
        "<system_profile>\n" + content + "\n</system_profile>"
    )}


def with_context(messages, metadata, content):
    context = context_message(metadata, content)
    if messages and isinstance(messages[0], dict) and messages[0].get("role") in ("system", "developer"):
        # Strata's template accepts only the first system message; adding a new
        # one before an existing prompt would demote that prompt to user text.
        first = messages[0]
        existing = first.get("content")
        if existing is None or isinstance(existing, str):
            combined = (existing + "\n\n" if existing else "") + context["content"]
        elif isinstance(existing, list):
            combined = [*existing, {"type": "text", "text": "\n\n" + context["content"]}]
        else:
            raise ValueError("messages[0].content must be text or an array of content parts")
        return [{**first, "content": combined}, *messages[1:]]
    return [context, *messages]


def wrap_handler(base, profile):
    class SystemProfileHandler(base):
        def _profile_json(self, status, payload):
            body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path.split("?", 1)[0].rstrip("/") != PREFIX:
                return super().do_GET()
            if not self._authorized():
                return
            if self._foreign_origin():
                self._profile_json(403, {"error": {"message": "システム情報は Strata の画面からのみ取得できます。"}})
                return
            try:
                metadata, _ = profile.read()
                self._profile_json(200, metadata)
            except ProfileError as error:
                self._profile_json(error.status, error.response())

        def _openai(self, req):
            # API clients keep their existing prompts unless they explicitly
            # opt in. The private extension never reaches the upstream engine.
            use_profile = req.get(REQUEST_FLAG) is True
            if REQUEST_FLAG in req:
                req = {key: value for key, value in req.items() if key != REQUEST_FLAG}
            if use_profile:
                if not self._own_page("system profile can be used"):
                    return
                messages = req.get("messages")
                if not isinstance(messages, list):
                    self._profile_json(400, {"error": {"type": "invalid_request_error",
                        "message": "messages must be an array"}})
                    return
                try:
                    metadata, content = profile.read()
                except ProfileError as error:
                    self._profile_json(error.status, error.response())
                    return
                req = {**req, "messages": with_context(messages, metadata, content)}
            return super()._openai(req)

    return SystemProfileHandler


def install(namespace, path=None):
    """Wrap the live server without editing its upstream source or histories."""
    namespace = namespace["main"].__globals__ if callable(namespace.get("main")) else namespace
    if namespace.get("_strata_system_profile") is not None:
        return namespace["_strata_system_profile"]
    profile = SystemProfile(path)
    original = namespace["make_handler"]
    namespace["make_handler"] = lambda service: wrap_handler(original(service), profile)
    namespace["_strata_system_profile"] = profile
    return profile
