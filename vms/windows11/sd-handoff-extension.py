"""WebUI の生成ロックを、Windows へ GPU を渡す間だけ保持する拡張。"""

import json
import os
from pathlib import Path
import socket
import stat
import struct
import threading

PROTOCOL = "win11-sd-handoff-v1"


def read_line(connection):
    data = bytearray()
    while len(data) < 1024:
        chunk = connection.recv(1)
        if not chunk:
            raise ValueError("incomplete request")
        if chunk == b"\n":
            return json.loads(data)
        data.extend(chunk)
    raise ValueError("request too large")


class HandoffServer:
    def __init__(self, path, queue_lock, shared, progress):
        self.path = Path(path)
        self.queue_lock, self.shared, self.progress = queue_lock, shared, progress
        self.listener = None

    def idle(self):
        # 状態の欠落・未知の型も停止の許可にしない。
        state = self.shared.state
        return (state.job == "" and type(state.job_count) is int and state.job_count == 0
                and self.progress.current_task is None
                and isinstance(self.progress.pending_tasks, dict)
                and not self.progress.pending_tasks
                and not self.queue_lock._pending_threads)

    def handle(self, connection):
        held = False
        with connection:
            try:
                connection.settimeout(5)
                _, uid, _ = struct.unpack("3i", connection.getsockopt(
                    socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i")))
                if uid not in (0, os.getuid()):
                    raise ValueError("unexpected peer")
                request = read_line(connection)
                if request != {"protocol": PROTOCOL, "command": "hold"}:
                    raise ValueError("invalid request")
                held = self.queue_lock.acquire(blocking=False)
                status = "held" if held and self.idle() else "busy"
                connection.sendall((json.dumps({"protocol": PROTOCOL, "status": status}) + "\n").encode())
                if status == "held":
                    # タイマーで解放すると Docker の停止中に生成が始まり得る。
                    # ホスト側はコンテナ停止を確認するまでこの接続を保持する。
                    connection.settimeout(None)
                    while connection.recv(1):
                        pass
            except (OSError, ValueError, AttributeError, TypeError):
                try:
                    connection.sendall((json.dumps({"protocol": PROTOCOL, "status": "error"}) + "\n").encode())
                except OSError:
                    pass
            finally:
                if held:
                    self.queue_lock.release()

    def start(self):
        if self.listener is not None:
            return
        try:
            existing = self.path.lstat()
        except FileNotFoundError:
            pass
        else:
            if not stat.S_ISSOCK(existing.st_mode):
                raise RuntimeError("win11-handoff: socket path is not a socket")
            with socket.socket(socket.AF_UNIX) as probe:
                probe.settimeout(1)
                try:
                    probe.connect(str(self.path))
                except ConnectionRefusedError:
                    if self.path.lstat().st_ino != existing.st_ino:
                        raise RuntimeError("win11-handoff: socket changed")
                    self.path.unlink()
                else:
                    raise RuntimeError("win11-handoff: server already running")
        listener = socket.socket(socket.AF_UNIX)
        try:
            listener.bind(str(self.path))
            os.chmod(self.path, 0o600)
            listener.listen(4)
        except Exception:
            listener.close()
            raise
        self.listener = listener
        threading.Thread(target=self.serve, daemon=True, name="win11-handoff").start()

    def serve(self):
        while True:
            try:
                connection, _ = self.listener.accept()
            except OSError:
                return
            threading.Thread(target=self.handle, args=(connection,), daemon=True).start()


def register():
    from modules import call_queue, progress, script_callbacks, shared

    def started(_demo, _app):
        # WebUI の UI 再読み込みでも同じサーバーを使う。
        if getattr(shared, "_win11_handoff_server", None) is None:
            server = HandoffServer(Path(shared.cmd_opts.data_dir) / "win11-handoff.sock",
                                   call_queue.queue_lock, shared, progress)
            server.start()
            shared._win11_handoff_server = server

    script_callbacks.on_app_started(started)


if __name__ != "__main__":
    register()
