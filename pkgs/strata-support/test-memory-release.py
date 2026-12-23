"""Memory-release regressions: python -m unittest discover -p 'test-memory-release.py'."""

import importlib.util
import io
import json
import threading
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

_spec = importlib.util.spec_from_file_location(
    "fixtures", Path(__file__).with_name("test-model-switching.py")
)
fixtures = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(fixtures)
switching = fixtures.switching


class Vision:
    def __init__(self, events, name="vision"):
        self.events, self.name, self.running = events, name, True
        self.fail_unload = False
        self._strata_switch_log = None

    def alive(self):
        return self.running

    def unload(self):
        self.events.append("unload:" + self.name)
        if self.fail_unload:
            raise RuntimeError("vision unload failed")
        self.running = False

    def shutdown(self):
        self.events.append("shutdown:" + self.name)
        self.running = False


def _fixture(test):
    """Create a Lifecycle fixture without inheriting its test methods."""
    f = fixtures.Lifecycle(methodName="test_same_model_is_noop")
    f.setUp()
    test.addCleanup(f.doCleanups)
    return f


def _make_release_handler(path="/strata/memory/release", origin=False, authorized=True,
                          content_type="application/json", body=b"{}", chunked=False,
                          content_length=None, connection=None):
    """Build a handler wired for the release endpoint."""
    events = []

    class Base:
        def _authorized(self):
            events.append("auth")
            return authorized

        def _foreign_origin(self):
            return origin

        def _own_page(self, what):
            if origin:
                self.send_response(403)
                self.end_headers()
                return False
            if self.headers.get("Content-Type") != "application/json":
                self.send_response(415)
                self.end_headers()
                return False
            return True

        def do_POST(self):
            events.append("base")

        def send_response(self, status):
            self.status = status

        def send_header(self, key, value):
            pass

        def end_headers(self):
            pass

        def _chunked(self):
            return chunked

        def _read_chunked(self, max_body):
            return b"{}"

    controller = mock.Mock()
    controller.release_memory.return_value = 202
    controller.snapshot.return_value = {"state": "ready"}

    handler = switching.wrap_handler(Base, controller, type("BadBody", (Exception,), {}))()
    handler.path = path
    handler.wfile = io.BytesIO()
    handler.headers = {"Content-Type": content_type}
    if content_length is not None:
        handler.headers["Content-Length"] = str(content_length)
    else:
        handler.headers["Content-Length"] = str(len(body))
    handler.rfile = io.BytesIO(body)
    handler.connection = connection or mock.Mock()
    handler.connection.gettimeout.return_value = None
    return handler, controller, events


class TestReleaseMemory(unittest.TestCase):
    """Core release_memory contract tests."""

    def test_release_returns_202_even_when_not_loaded(self):
        """Intended contract: release is always accepted with 202+worker."""
        f = _fixture(self)
        f.svc.loaded = lambda: False
        status = f.controller.release_memory()
        self.assertEqual(status, 202)
        self.assertIsNotNone(f.controller.worker)
        f.controller.worker.join(5)
        self.assertFalse(f.controller.worker.is_alive())

    def test_release_preserves_current_model_generation_and_selection(self):
        f = _fixture(self)
        f.controller.current = "qwen4_q4_k_s"
        f.controller.generation = 7
        switching.save_selection(f.controller.selected, "qwen4_q4_k_s")
        before_bytes = f.controller.selected.read_bytes()
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertEqual(f.controller.current, "qwen4_q4_k_s")
        self.assertEqual(f.controller.generation, 7)
        self.assertEqual(f.controller.selected.read_bytes(), before_bytes)
        self.assertEqual(f.svc.model, "old-model")

    def test_release_unloads_engine_and_vision(self):
        f = _fixture(self)
        vis = Vision(f.events)
        f.svc.vision = vis
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertIn("unload:previous", f.events)
        self.assertIn("unload:vision", f.events)
        self.assertFalse(f.old.running)
        self.assertFalse(vis.running)

    def test_release_vision_only_when_engine_dead(self):
        """Even if engine is not alive, vision must still be unloaded."""
        f = _fixture(self)
        f.old.running = False
        vis = Vision(f.events)
        f.svc.vision = vis
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertIn("unload:vision", f.events)
        self.assertFalse(vis.running)

    def test_active_requests_block_release(self):
        """controller.active > 0 blocks release even if engine not alive."""
        f = _fixture(self)
        f.old.running = False
        f.controller.active = 1
        with self.assertRaises(switching.SwitchError) as ctx:
            f.controller.release_memory()
        self.assertEqual(ctx.exception.status, 409)
        self.assertIsNone(f.controller.worker)

    def test_busy_queued_fifo_reject_release(self):
        f = _fixture(self)
        for key in ("busy", "queued"):
            f.svc.status[key] = 1
            with self.assertRaises(switching.SwitchError) as ctx:
                f.controller.release_memory()
            self.assertEqual(ctx.exception.status, 409)
            f.svc.status[key] = 0
        with f.svc.fifo:
            with self.assertRaises(switching.SwitchError) as ctx:
                f.controller.release_memory()
            self.assertEqual(ctx.exception.status, 409)

    def test_switching_or_releasing_state_rejects_release(self):
        f = _fixture(self)
        for state in ("switching", "releasing"):
            f.controller.state = state
            with self.assertRaises(switching.SwitchError) as ctx:
                f.controller.release_memory()
            self.assertEqual(ctx.exception.status, 409)
        f.controller.state = "ready"

    def test_stopping_rejects_release(self):
        f = _fixture(self)
        f.controller.stopping.set()
        with self.assertRaises(switching.SwitchError) as ctx:
            f.controller.release_memory()
        self.assertEqual(ctx.exception.status, 503)

    def test_snapshot_during_release_shows_releasing_busy(self):
        f = _fixture(self)
        f.entered.clear()
        f.release.clear()
        # Block the worker inside stop_runtime by making unload wait.
        original_unload = f.old.unload
        def blocking_unload():
            f.entered.set()
            f.release.wait(5)
            original_unload()
        f.old.unload = blocking_unload
        f.controller.release_memory()
        self.assertTrue(f.entered.wait(2))
        snap = f.controller.snapshot()
        self.assertEqual(snap["state"], "releasing")
        self.assertTrue(snap["busy"])
        f.release.set()
        f.controller.worker.join(5)

    def test_release_blocks_admission_and_switch(self):
        f = _fixture(self)
        f.entered.clear()
        f.release.clear()
        original_unload = f.old.unload
        def blocking_unload():
            f.entered.set()
            f.release.wait(5)
            original_unload()
        f.old.unload = blocking_unload
        f.controller.release_memory()
        self.assertTrue(f.entered.wait(2))
        with self.assertRaises(switching.SwitchError) as ctx:
            with f.controller.admission():
                pass
        self.assertEqual(ctx.exception.status, 503)
        with self.assertRaises(switching.SwitchError) as ctx:
            f.controller.switch("qwen4_q4_k_s")
        self.assertEqual(ctx.exception.status, 409)
        f.release.set()
        f.controller.worker.join(5)

    def test_second_release_rejected_during_first(self):
        f = _fixture(self)
        f.entered.clear()
        f.release.clear()
        original_unload = f.old.unload
        def blocking_unload():
            f.entered.set()
            f.release.wait(5)
            original_unload()
        f.old.unload = blocking_unload
        f.controller.release_memory()
        self.assertTrue(f.entered.wait(2))
        with self.assertRaises(switching.SwitchError) as ctx:
            f.controller.release_memory()
        self.assertEqual(ctx.exception.status, 409)
        f.release.set()
        f.controller.worker.join(5)

    def test_release_failure_sets_error_releases_fifo_no_rollback(self):
        """Failure never starts another model or rollback; sets error; releases fifo."""
        f = _fixture(self)
        f.old.fail_unload = True
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertEqual(f.controller.state, "error")
        self.assertIsNotNone(f.controller.error)
        self.assertTrue(f.svc.fifo.acquire(blocking=False), "fifo must be released")
        f.svc.fifo.release()
        # No restart of old engine (no rollback)
        self.assertNotIn("restart:previous", f.events)

    def test_error_loaded_false_retry_release_works(self):
        """After error with loaded=false, a retry release succeeds."""
        f = _fixture(self)
        vis = Vision(f.events)
        vis.fail_unload = True
        f.svc.vision = vis
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertEqual(f.controller.state, "error")
        # The engine exited before vision failed. A retry must still clean vision.
        self.assertFalse(f.svc.loaded())
        self.assertTrue(vis.alive())
        vis.fail_unload = False
        status = f.controller.release_memory()
        self.assertEqual(status, 202)
        f.controller.worker.join(5)
        self.assertEqual(f.controller.state, "ready")
        self.assertIsNone(f.controller.error)
        self.assertFalse(f.svc.loaded())
        self.assertFalse(vis.alive())
        self.assertNotIn("restart:previous", f.events)

    def test_pending_failed_target_cleaned_before_current(self):
        """A separate pending failed-target runtime is cleaned before current."""
        f = _fixture(self)
        partial = fixtures.Engine("partial", f.events)
        f.controller.pending = (partial, None)
        f.controller.release_memory()
        f.controller.worker.join(5)
        # partial must be unloaded before current engine
        unload_indices = [i for i, e in enumerate(f.events) if e.startswith("unload:")]
        self.assertTrue(len(unload_indices) >= 2)
        partial_idx = next(i for i, e in enumerate(f.events) if e == "unload:partial")
        current_idx = next(i for i, e in enumerate(f.events) if e == "unload:previous")
        self.assertLess(partial_idx, current_idx)

    def test_pending_retained_when_cleanup_fails(self):
        """If pending cleanup fails, pending is retained for next attempt."""
        f = _fixture(self)
        partial = fixtures.Engine("partial", f.events)
        partial.fail_unload = True
        f.controller.pending = (partial, None)
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertEqual(f.controller.state, "error")
        # pending should still be set since cleanup failed
        self.assertIsNotNone(f.controller.pending)

    def test_worker_start_failure_restores_exact_state(self):
        """worker.start() exception restores state/phase/target/error and releases fifo."""
        f = _fixture(self)
        # Set up a non-trivial prior state to verify exact restoration
        f.controller.state = "error"
        f.controller.phase = "rollback"
        f.controller.target = "qwen4_q4_k_s"
        f.controller.error = "prior-error-sentinel"
        f.controller.worker = "worker-sentinel"
        saved = (f.controller.state, f.controller.phase, f.controller.target,
                 f.controller.error, f.controller.worker)
        def fail_start(self_thread, *a, **kw):
            raise OSError("cannot create thread")
        with mock.patch.object(threading.Thread, "start", fail_start):
            with self.assertRaises(switching.SwitchError) as ctx:
                f.controller.release_memory()
        self.assertEqual(ctx.exception.status, 503)
        self.assertEqual(f.controller.state, saved[0])
        self.assertEqual(f.controller.phase, saved[1])
        self.assertEqual(f.controller.target, saved[2])
        self.assertEqual(f.controller.error, saved[3])
        self.assertIs(f.controller.worker, saved[4])
        self.assertTrue(f.svc.fifo.acquire(blocking=False))
        f.svc.fifo.release()

    def test_thread_constructor_failure_restores_exact_state(self):
        """Thread() constructor raising OSError restores state and releases fifo."""
        f = _fixture(self)
        f.controller.state = "error"
        f.controller.phase = "rollback"
        f.controller.target = "qwen4_q4_k_s"
        f.controller.error = "ctor-error-sentinel"
        f.controller.worker = "worker-sentinel"
        saved = (f.controller.state, f.controller.phase, f.controller.target,
                 f.controller.error, f.controller.worker)
        with mock.patch.object(switching.threading, "Thread", side_effect=OSError("no threads")):
            with self.assertRaises(switching.SwitchError) as ctx:
                f.controller.release_memory()
        self.assertEqual(ctx.exception.status, 503)
        self.assertEqual(f.controller.state, saved[0])
        self.assertEqual(f.controller.phase, saved[1])
        self.assertEqual(f.controller.target, saved[2])
        self.assertEqual(f.controller.error, saved[3])
        self.assertIs(f.controller.worker, saved[4])
        self.assertTrue(f.svc.fifo.acquire(blocking=False))
        f.svc.fifo.release()

    def test_runtime_lacking_unload_close_is_error(self):
        """Engine without unload or close attribute causes an error."""
        f = _fixture(self)
        class BareEngine:
            def alive(self):
                return True
        f.svc.engine = BareEngine()
        f.svc.loaded = lambda: True
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertEqual(f.controller.state, "error")
        self.assertIsNotNone(f.controller.error)

    def test_proc_alive_after_unload_is_error(self):
        """If proc is still alive after unload, that is an error condition."""
        f = _fixture(self)
        proc = mock.Mock()
        proc.poll.return_value = None  # still alive
        proc.kill = mock.Mock()
        f.old.proc = proc
        # Make unload succeed but proc stays alive
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertIn("unload:previous", f.events)
        self.assertEqual(f.controller.state, "error")
        self.assertIsNotNone(f.controller.error)
        self.assertIsNone(proc.poll())
        self.assertIn(proc, f.controller._retained_procs)
        self.assertTrue(f.svc.fifo.acquire(blocking=False))
        f.svc.fifo.release()

    def test_shutdown_during_release_kills_proc_joins_worker(self):
        """Shutdown during release tracks/kills current proc, joins worker."""
        f = _fixture(self)
        proc = mock.Mock()
        proc.poll.return_value = None
        def _kill():
            proc.poll.return_value = 0
        proc.kill = mock.Mock(side_effect=_kill)
        proc.wait.return_value = 0
        f.old.proc = proc
        f.entered.clear()
        f.release.clear()
        original_unload = f.old.unload
        def blocking_unload():
            f.entered.set()
            f.release.wait(5)
            original_unload()
        f.old.unload = blocking_unload
        f.controller.release_memory()
        self.assertTrue(f.entered.wait(2))
        # Shutdown should kill the proc and join the worker
        def release_when_stopping():
            f.controller.stopping.wait(2)
            f.release.set()
        releaser = threading.Thread(target=release_when_stopping)
        releaser.start()
        f.controller.close()
        releaser.join(2)
        f.controller.worker.join(5)
        proc.kill.assert_called()
        self.assertFalse(f.controller.worker.is_alive())

    def test_no_simultaneous_unload_calls_during_shutdown(self):
        """Shutdown during release must serialize engine and vision unloads."""
        f = _fixture(self)
        vis = Vision(f.events)
        f.svc.vision = vis
        active = [0]
        max_active = [0]
        lock = threading.Lock()
        gate = threading.Event()
        worker_in_unload = threading.Event()
        original_engine_unload = f.old.unload
        original_vision_unload = vis.unload
        def tracked_engine_unload():
            with lock:
                active[0] += 1
                max_active[0] = max(max_active[0], active[0])
            worker_in_unload.set()
            gate.wait(5)
            try:
                original_engine_unload()
            finally:
                with lock:
                    active[0] -= 1
        def tracked_vision_unload():
            with lock:
                active[0] += 1
                max_active[0] = max(max_active[0], active[0])
            try:
                original_vision_unload()
            finally:
                with lock:
                    active[0] -= 1
        f.old.unload = tracked_engine_unload
        vis.unload = tracked_vision_unload
        # Make proc kill release the gate so shutdown can proceed
        proc = mock.Mock()
        proc.poll.return_value = None
        def _kill():
            proc.poll.return_value = 0
            gate.set()
        proc.kill = mock.Mock(side_effect=_kill)
        proc.wait.return_value = 0
        f.old.proc = proc
        f.controller.release_memory()
        # Wait for worker to enter engine unload
        self.assertTrue(worker_in_unload.wait(2))
        # Main thread calls close while worker is inside engine unload
        f.controller.close()
        # Worker must have been joined by close
        self.assertFalse(f.controller.worker.is_alive())
        # Engine and vision unloads must never overlap
        self.assertEqual(max_active[0], 1, "simultaneous unload detected")
        # State must not be ready after stopping
        self.assertNotEqual(f.controller.state, "ready")

    def test_vision_cache_preserved_on_release_unload_not_shutdown(self):
        """Release calls vision.unload, NOT vision.shutdown."""
        f = _fixture(self)
        vis = Vision(f.events)
        f.svc.vision = vis
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertIn("unload:vision", f.events)
        self.assertNotIn("shutdown:vision", f.events)

    def test_pending_equals_current_retry_releases_vision_normally(self):
        """pending==(current_engine, current_vision) retry unloads vision, no shutdown."""
        f = _fixture(self)
        vis = Vision(f.events)
        vis._strata_switch_log = io.StringIO()
        self.addCleanup(vis._strata_switch_log.close)
        f.svc.vision = vis
        # Simulate error state with pending pointing at current models
        f.controller.state = "error"
        f.controller.error = "prior-failure"
        f.svc.loaded = lambda: False
        f.controller.pending = (f.old, vis)
        status = f.controller.release_memory()
        self.assertEqual(status, 202)
        f.controller.worker.join(5)
        self.assertIn("unload:vision", f.events)
        self.assertNotIn("shutdown:vision", f.events)
        self.assertNotIn("shutdown:previous", f.events)
        self.assertEqual(f.controller.state, "ready")
        self.assertIsNone(f.controller.error)
        self.assertFalse(vis._strata_switch_log.closed)

    def test_vision_proc_reference_loss_first_release_errors(self):
        """Vision unload sets proc=None; first release must error, next must kill/wait original."""
        f = _fixture(self)
        original_proc = mock.Mock()
        original_proc.poll.return_value = None
        def _kill():
            original_proc.poll.return_value = 0
        original_proc.kill = mock.Mock(side_effect=_kill)
        original_proc.wait.return_value = 0
        vis = Vision(f.events)
        vis.proc = original_proc
        vis._strata_switch_log = io.StringIO()
        self.addCleanup(vis._strata_switch_log.close)
        # Make vision.unload lose the proc reference
        def unload_loses_proc():
            f.events.append("unload:" + vis.name)
            vis.proc = None
            vis.running = False
        vis.unload = unload_loses_proc
        f.svc.vision = vis
        # First release: vision unload succeeds but proc ref lost -> error
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertEqual(f.controller.state, "error")
        self.assertIsNotNone(f.controller.error)
        self.assertFalse(f.svc.loaded())
        self.assertIsNone(vis.proc)
        self.assertIsNone(original_proc.poll())
        # Second release: must kill/wait the tracked original proc before reporting ready
        status = f.controller.release_memory()
        self.assertEqual(status, 202)
        f.controller.worker.join(5)
        original_proc.kill.assert_called()
        original_proc.wait.assert_called()
        self.assertEqual(f.controller.state, "ready")
        self.assertIsNotNone(original_proc.poll())
        self.assertFalse(vis._strata_switch_log.closed)
        # Vision cache preserved (no shutdown called)
        self.assertNotIn("shutdown:vision", f.events)

    def test_vision_orphan_blocks_model_switch(self):
        """While an orphan vision proc is still running, model switch is rejected."""
        f = _fixture(self)
        orphan_proc = mock.Mock()
        orphan_proc.poll.return_value = None  # still alive
        def _kill():
            orphan_proc.poll.return_value = 0
        orphan_proc.kill = mock.Mock(side_effect=_kill)
        orphan_proc.wait.return_value = 0
        vis = Vision(f.events)
        vis.proc = orphan_proc
        f.svc.vision = vis
        def lose_proc():
            vis.proc = None
            vis.running = False
        vis.unload = lose_proc
        # Create the orphan through the real failure path, rather than assigning
        # an implementation-specific tracking attribute in the fixture.
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertEqual(f.controller.state, "error")
        self.assertIsNone(orphan_proc.poll())
        # Model switch must be rejected while orphan is running
        with self.assertRaises(switching.SwitchError) as ctx:
            f.controller.switch("qwen4_q4_k_s")
        self.assertIn(ctx.exception.status, (409, 503))
        self.assertFalse(f.entered.is_set())
        self.assertEqual(f.controller.release_memory(), 202)
        f.controller.worker.join(5)
        self.assertEqual(f.controller.state, "ready")
        self.assertIsNotNone(orphan_proc.poll())
        self.assertEqual(f.controller.switch("qwen4_q4_k_s"), 202)
        f.controller.worker.join(5)
        self.assertFalse(f.controller.worker.is_alive())
        self.assertEqual(f.controller.current, "qwen4_q4_k_s")

    def test_shutdown_reaps_retained_vision_after_release_worker_finished(self):
        """close must recover a lost process even when its worker already exited."""
        f = _fixture(self)
        proc = mock.Mock()
        proc.poll.return_value = None
        proc.kill.side_effect = lambda: setattr(proc.poll, "return_value", 0)
        proc.wait.return_value = 0
        vis = Vision(f.events)
        vis.proc = proc
        vis._strata_switch_log = io.StringIO()
        self.addCleanup(vis._strata_switch_log.close)
        def lose_proc():
            vis.proc = None
            vis.running = False
        vis.unload = lose_proc
        f.svc.vision = vis
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertFalse(f.controller.worker.is_alive())
        self.assertEqual(f.controller.state, "error")
        self.assertIsNone(proc.poll())
        f.controller.close()
        proc.kill.assert_called()
        proc.wait.assert_called()
        self.assertIsNotNone(proc.poll())
        self.assertEqual(f.controller._retained_procs, [])
        self.assertIn("shutdown:vision", f.events)
        self.assertTrue(vis._strata_switch_log.closed)

    def test_unload_that_returns_with_live_engine_is_not_success(self):
        f = _fixture(self)
        f.old.unload = lambda: None
        f.controller.release_memory()
        f.controller.worker.join(5)
        self.assertEqual(f.controller.state, "error")
        self.assertTrue(f.old.alive())


class TestReleaseHTTP(unittest.TestCase):
    """HTTP handler tests for /strata/memory/release."""

    def test_release_auth_reject(self):
        handler, controller, events = _make_release_handler(authorized=False)
        handler.do_POST()
        self.assertEqual(events, ["auth"])
        controller.release_memory.assert_not_called()

    def test_release_foreign_origin_reject(self):
        handler, controller, events = _make_release_handler(origin=True)
        handler.do_POST()
        controller.release_memory.assert_not_called()
        self.assertEqual(handler.status, 403)

    def test_release_wrong_content_type_reject(self):
        handler, controller, events = _make_release_handler(content_type="text/plain")
        handler.do_POST()
        controller.release_memory.assert_not_called()
        self.assertEqual(handler.status, 415)

    def test_release_nonempty_object_rejected(self):
        handler, controller, events = _make_release_handler(body=b'{"model":"qwen4_q4_k_s"}')
        handler.do_POST()
        controller.release_memory.assert_not_called()
        self.assertEqual(handler.status, 400)

    def test_release_array_rejected(self):
        handler, controller, events = _make_release_handler(body=b"[]")
        handler.do_POST()
        controller.release_memory.assert_not_called()
        self.assertEqual(handler.status, 400)

    def test_release_malformed_json_rejected(self):
        handler, controller, events = _make_release_handler(body=b"not json{{{")
        handler.do_POST()
        controller.release_memory.assert_not_called()
        self.assertEqual(handler.status, 400)

    def test_release_max_body_oversize_rejected(self):
        big = b"{" + b" " * (switching.MAX_BODY + 1) + b"}"
        handler, controller, events = _make_release_handler(body=big, content_length=len(big))
        handler.do_POST()
        controller.release_memory.assert_not_called()
        self.assertEqual(handler.status, 413)

    def test_release_truncated_body_rejected(self):
        body = b'{"a":1}'
        handler, controller, events = _make_release_handler(body=body, content_length=len(body) + 5)
        handler.do_POST()
        controller.release_memory.assert_not_called()
        self.assertEqual(handler.status, 400)

    def test_release_chunked_body_accepted(self):
        handler, controller, events = _make_release_handler(chunked=True, body=b"{}")
        handler.do_POST()
        controller.release_memory.assert_called_once()
        self.assertEqual(handler.status, 202)

    def test_release_connection_timeout_rejected(self):
        conn = mock.Mock()
        conn.gettimeout.return_value = None
        conn.settimeout = mock.Mock()
        handler, controller, events = _make_release_handler(connection=conn)
        # Simulate timeout by making rfile.read raise TimeoutError
        handler.rfile = mock.Mock()
        handler.rfile.read.side_effect = TimeoutError("timed out")
        handler.do_POST()
        controller.release_memory.assert_not_called()
        self.assertEqual(handler.status, 408)

    def test_release_no_admission_used(self):
        """Release must NOT go through controller.admission()."""
        handler, controller, events = _make_release_handler()
        admission_calls = []
        original_admission = controller.admission
        def track_admission():
            admission_calls.append("called")
            return original_admission()
        controller.admission = track_admission
        handler.do_POST()
        self.assertEqual(admission_calls, [], "release must not use admission")
        controller.release_memory.assert_called_once()

    def test_release_empty_object_accepted(self):
        handler, controller, events = _make_release_handler(body=b"{}")
        handler.do_POST()
        controller.release_memory.assert_called_once()
        self.assertEqual(handler.status, 202)


if __name__ == "__main__":
    unittest.main()
