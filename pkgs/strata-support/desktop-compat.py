"""Save explicit WebUI downloads from the native window into the Downloads folder.

WebKit's app window has no browser download manager. This endpoint accepts only
bounded, named user exports, never a destination path, and never replaces a file.
"""

import base64
import binascii
import json
import os
from pathlib import Path
import re
import subprocess


MAX_BYTES = 100 * 1024 * 1024
MAX_BODY = 4 * ((MAX_BYTES + 2) // 3) + 4096
EXTENSIONS = {".md", ".json", ".png", ".jpg", ".jpeg", ".webp"}


def downloads_directory():
    try:
        result = subprocess.run(["xdg-user-dir", "DOWNLOAD"], check=True, capture_output=True,
                                text=True, timeout=3)
        path = Path(result.stdout.strip())
        if path.is_absolute():
            return path
    except (OSError, subprocess.SubprocessError):
        pass
    return Path.home() / "Downloads"


def save_download(payload, directory=None):
    if not isinstance(payload, dict) or set(payload) != {"name", "data"}:
        raise ValueError("保存するファイル名とデータを指定してください。")
    name, encoded = payload["name"], payload["data"]
    if (not isinstance(name, str) or not 1 <= len(name) <= 180 or name in (".", "..")
            or re.search(r"[/\\\x00-\x1f\x7f]", name) or name.startswith(".")
            or Path(name).suffix.lower() not in EXTENSIONS):
        raise ValueError("保存するファイル名が不正です。")
    if not isinstance(encoded, str) or len(encoded) > MAX_BODY - 4096:
        raise ValueError("保存できるファイルは 100 MiB 以内です。")
    try:
        data = base64.b64decode(encoded, validate=True)
    except (ValueError, binascii.Error) as error:
        raise ValueError("保存データを読み取れませんでした。") from error
    if len(data) > MAX_BYTES:
        raise ValueError("保存できるファイルは 100 MiB 以内です。")
    root = Path(directory) if directory is not None else downloads_directory()
    root.mkdir(parents=True, exist_ok=True)
    # The directory is chosen by the OS; the client cannot name a path. O_EXCL
    # also refuses a pre-existing symbolic link and preserves prior exports.
    for index in range(10000):
        candidate = root / (name if not index else f"{Path(name).stem} ({index}){Path(name).suffix}")
        try:
            fd = os.open(candidate, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC, 0o600)
        except FileExistsError:
            continue
        try:
            with os.fdopen(fd, "wb") as stream:
                stream.write(data)
                stream.flush()
                os.fsync(stream.fileno())
        except BaseException:
            candidate.unlink(missing_ok=True)
            raise
        return {"saved": True, "path": str(candidate), "bytes": len(data)}
    raise OSError("保存先に同じ名前のファイルが多すぎます。")


def wrap_handler(base, directory=None):
    class DesktopDownloadHandler(base):
        def do_POST(self):
            if self.path.split("?", 1)[0].rstrip("/") != "/desktop/download":
                return super().do_POST()
            if not self._authorized() or not self._own_page("a download can be saved"):
                return
            timeout = self.connection.gettimeout()
            self.body_read = True
            try:
                self.connection.settimeout(30)
                # Native fetch supplies a length. Refuse other framing rather
                # than treating a chunked stream as an empty request.
                if self.headers.get("Transfer-Encoding"):
                    self.close_connection = True
                    return self._json(400, {"error": {"message": "Content-Length が必要です。"}})
                length = int(self.headers.get("Content-Length", "0"))
                if not 0 < length <= MAX_BODY:
                    self.close_connection = True
                    return self._json(413, {"error": {"message": "保存できるファイルは 100 MiB 以内です。"}})
                raw = self.rfile.read(length)
                if len(raw) != length:
                    raise ValueError("保存データを最後まで読み取れませんでした。")
                self._json(200, save_download(json.loads(raw), directory))
            except (ValueError, UnicodeError) as error:
                self._json(400, {"error": {"message": str(error)}})
            except (OSError, TimeoutError) as error:
                print(f"[strata] download could not be saved: {error}", flush=True)
                self._json(503, {"error": {"message": "ダウンロードフォルダーに保存できませんでした。空き容量と権限を確認してください。"}})
            finally:
                self.connection.settimeout(timeout)

    return DesktopDownloadHandler


def install(namespace):
    original = namespace["make_handler"]
    namespace["make_handler"] = lambda service: wrap_handler(original(service))
