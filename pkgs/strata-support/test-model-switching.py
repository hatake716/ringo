"""Lifecycle/admission regressions: run python test-model-switching.py directly."""

from contextlib import contextmanager, nullcontext
import importlib.util
import io
import json
import os
import runpy
import shutil
import subprocess
import sys
import urllib.request
import urllib.error
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location("switching", Path(__file__).with_name("model-switching.py"))
switching = importlib.util.module_from_spec(spec)
spec.loader.exec_module(switching)


def muse_glimmer_gguf_config(root):
    model_name, gguf_name, gguf_bytes = switching.MUSE_GLIMMER_GGUF_MODELS[switching.MUSE_GLIMMER_IQ3_S]
    with (root / gguf_name).open("wb") as stream:
        stream.write(b"GGUF")
        stream.truncate(gguf_bytes)
    for rel in ("engine/glimmer/strata-glimmer",
                "models/glimmer/dflash-Muse-Glimmer-1.5-30B-Q4_K.gguf",
                "models/glimmer/mmproj-Muse-Glimmer-1.5-30B-Q8_0.gguf",
                "glimmer-tok/vocab.json", "glimmer-tok/merges.txt", "glimmer-tok/token_type.json",
                "glimmer-tok/tokenizer.json", "glimmer-tok/chat_template.jinja"):
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"GGUFok" if rel.endswith(".gguf") else b"ok")
    return {
        "cwd": str(root),
        "exe": "engine/glimmer/strata-glimmer",
        "tokenizer": "glimmer-tok",
        "model_name": model_name,
        "arch": "muse-glimmer",
        "backend": "hip",
        "reasoning_effort": "xhigh",
        "args": [
            "--model", gguf_name,
            "--draft", "models/glimmer/dflash-Muse-Glimmer-1.5-30B-Q4_K.gguf",
            "--mmproj", "models/glimmer/mmproj-Muse-Glimmer-1.5-30B-Q8_0.gguf",
            "--ctx", "262144",
            "--parallel", "1",
        ],
    }


def qwen4_gguf_config(root, model):
    model_name, trunk_name, trunk_bytes = switching.QWEN4_GGUF_MODELS[model]
    ple = "Qwen4-35B-A3B-PLE-Q8_0.gguf"
    for name, size, magic in ((trunk_name, trunk_bytes, b"GGUF"),
                              (ple, 21_760_423_792, b"GGUF")):
        with (root / name).open("wb") as stream:
            stream.write(magic)
            stream.truncate(size)
    for rel in ("strata", "strata-vision", "mmproj.gguf",
                "tokenizer/vocab.json", "tokenizer/merges.txt", "tokenizer/token_type.json",
                "tokenizer/tokenizer.json", "tokenizer/chat_template.jinja",
                "pack/index.txt", "pack/dense.bin", "pack/native_experts.txt",
                "mtp/dense.bin", "mtp/dense.txt", "mtp/experts.bin", "mtp/experts.txt"):
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"ok")
    return {"cwd": str(root), "exe": "strata", "tokenizer": "tokenizer",
            "model_name": model_name, "arch": "qwen4exp_q4_lite",
            "qwen4_mtp": "mtp", "qwen4_mtp_mode": "auto", "qwen4_mtp_spec": 4,
            "vision": {"exe": "strata-vision", "mmproj": "mmproj.gguf", "model": trunk_name},
            "args": ["--pack", "pack", "--native", trunk_name, "--native-dense-gguf", trunk_name,
                     "--ple-gguf", ple, "--mtp", "mtp", "--spec", "4", "--max-context", "524288", "--vision"]}


class ShutdownPatch(unittest.TestCase):
    def source(self, wrapped, tight=False):
        # 0.2.14.1 wrote "closers = [" while 0.2.15's serve/server.py writes the
        # same statement as "closers =[" and calls svc.begin_drain() first.
        assign = "closers =[" if tight else "closers = ["
        source = f'''def main(httpd, engine, vision, hub, svc, cache_drop, ready):
    svc.begin_drain()
    {assign}httpd.shutdown, getattr(engine, "close", None), vision.shutdown if vision else None,
                   hub.close if hub is not None else None]
    for close in filter(None, closers):
        try:
            close()
        except KeyboardInterrupt:
            if getattr(engine, "proc", None):
                engine.proc.kill()
                cache_drop.drop_after_exit(engine)
'''
        if wrapped:
            before, body = source.split("    for close", 1)
            body = "    for close" + body
            source = before + "    try:\n" + "".join("    " + line for line in body.splitlines(True))
            source += "    finally:\n        ready.append('removed')\n"
        return source

    def check_shutdown(self, wrapped, tight=False):
        events, ready = [], []
        old = SimpleNamespace(proc=SimpleNamespace(kill=lambda: events.append("old killed")),
                              close=lambda: events.append("old closed"))
        current = SimpleNamespace(proc=SimpleNamespace(kill=lambda: events.append("current killed")))
        svc = SimpleNamespace(begin_drain=lambda: events.append("drained"), engine=current,
                              _strata_models=SimpleNamespace(close=lambda: events.append("controller closed")))
        def interrupt():
            raise KeyboardInterrupt
        ns = {}
        patched = switching.patch_shutdown(self.source(wrapped, tight))
        self.assertIn("svc.begin_drain()", patched, "upstream drain must survive the shutdown patch")
        self.assertLess(patched.index("svc.begin_drain()"), patched.index("svc.engine.proc.kill()"),
                        "upstream drain must stay before the selected engine's force stop")
        exec(compile(patched, "<shutdown test>", "exec"), ns)
        ns["main"](SimpleNamespace(shutdown=interrupt), old, None, None, svc,
                   SimpleNamespace(drop_after_exit=lambda engine: events.append("current dropped" if engine is current
                                                                               else "old dropped")), ready)
        # Drain happens first, then the force stop and cache release of the
        # engine actually in use, and finally the controller's own closer.
        self.assertEqual(events, ["drained", "current killed", "current dropped", "controller closed"])
        self.assertEqual(ready, ["removed"] if wrapped else [])

    def test_legacy_shutdown_uses_selected_engine(self):
        self.check_shutdown(False)

    def test_legacy_no_space_assignment_uses_selected_engine(self):
        self.check_shutdown(False, tight=True)

    def test_ready_file_cleanup_and_selected_engine_are_preserved(self):
        self.check_shutdown(True)

    def test_ready_file_cleanup_survives_no_space_assignment(self):
        self.check_shutdown(True, tight=True)

    def test_unknown_or_reordered_closers_fail_closed(self):
        base = self.source(True)
        for bad in (base.replace("hub.close if hub is not None else None]",
                                 "hub.close if hub is not None else None, telemetry.close]"),
                    base.replace('getattr(engine, "close", None), ', ''),
                    base.replace("closers = [httpd.shutdown", "closers = [svc._strata_models.close, httpd.shutdown")):
            with self.subTest(statement=[line for line in bad.splitlines() if "closers" in line]), \
                    self.assertRaisesRegex(RuntimeError, "shutdown changed upstream"):
                switching.patch_shutdown(bad)

    def test_duplicate_closers_in_mixed_whitespace_styles_fail_closed(self):
        for tight in (False, True):
            lines = self.source(False, tight=tight).splitlines(True)
            start = next(index for index, line in enumerate(lines) if "closers" in line)
            statement = "".join(lines[start:start + 2])
            with self.subTest(added_style="no space" if tight else "spaced"), \
                    self.assertRaisesRegex(RuntimeError, "shutdown changed upstream"):
                switching.patch_shutdown(self.source(True) + statement)

    def test_unknown_or_duplicate_force_stop_fails_closed(self):
        source = self.source(True)
        for bad in (source.replace("engine.proc.kill()", "engine.proc.terminate()"),
                    source + '    if getattr(engine, "proc", None):\n        engine.proc.kill()\n'):
            with self.subTest(source=bad), self.assertRaisesRegex(RuntimeError, "force stop changed upstream"):
                switching.patch_shutdown(bad)

    def test_duplicate_cache_release_fails_closed(self):
        source = self.source(True) + "    cache_drop.drop_after_exit(engine)\n"
        with self.assertRaisesRegex(RuntimeError, "cache release changed upstream"):
            switching.patch_shutdown(source)


class Engine:
    def __init__(self, name, events):
        self.name, self.events, self.running = name, events, True
        self.fail_restart = False
        self.fail_unload = False

    def alive(self):
        return self.running

    def unload(self):
        self.events.append("unload:" + self.name)
        if self.fail_unload:
            raise RuntimeError("cannot release memory")
        self.running = False

    def restart(self, tries=1):
        self.events.append("restart:" + self.name)
        if self.fail_restart:
            raise RuntimeError("restart failed")
        self.running = True


class Lifecycle(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.events = []
        # Baseline is a non-catalog running engine; switch targets qwen4_q4_k_s.
        self.old = Engine("previous", self.events)
        fields = {name: None for name in switching.MODEL_FIELDS}
        fields.update(engine=self.old, model="old-model", config_path=str(self.root / "strata-previous.json"))
        self.svc = SimpleNamespace(**fields, fifo=threading.Lock(), status_lock=threading.Lock(),
                                   status={"busy": False, "queued": 0}, rate=[], last_timings=None,
                                   _strata_context_compactor=object())
        self.svc.loaded = lambda: self.svc.engine.alive()
        self.entered, self.release = threading.Event(), threading.Event()
        self.release.set()
        self.fail_build = False
        self.controller = switching.ModelController(self.svc, {}, selected=self.root / "selected.json",
                                                    builder=self.build, validator=self.validate)

    def validate(self, source, model):
        path = switching.config_path(source, model)
        return path, {"model_name": "model-" + model}

    def build(self, path, config):
        self.assertFalse(self.old.running, "old engine must release VRAM before loading target")
        self.events.append("build:" + path.stem)
        self.entered.set()
        self.assertTrue(self.release.wait(5))
        if self.fail_build:
            raise RuntimeError("target failed")
        fields = {field: getattr(self.svc, field) for field in switching.MODEL_FIELDS}
        fields.update(engine=Engine(path.stem, self.events), model=config["model_name"], config_path=str(path),
                      tok=object(), template=object(), stop_ids={42})
        return fields

    def done(self):
        self.controller.worker.join(5)
        self.assertFalse(self.controller.worker.is_alive())

    def test_idle_policy_starts_after_adoption_and_restores_on_failed_selection(self):
        self.svc.idle_unload_s = 0
        self.svc.start_idle_unload = mock.Mock()
        original = self.controller.builder
        idle_values = iter((120, 0, 0))
        def builder(path, cfg):
            fields = original(path, cfg)
            fields["idle_unload_s"] = next(idle_values)
            return fields
        self.controller.builder = builder
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertEqual(self.svc.idle_unload_s, 120)
        self.svc.start_idle_unload.assert_called_once_with()
        self.controller.current = None
        with mock.patch.object(switching, "save_selection", side_effect=OSError("disk full")):
            self.controller.switch(switching.QWEN4_Q4_K_S)
            self.done()
        self.assertEqual(self.svc.idle_unload_s, 120)
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertEqual(self.svc.idle_unload_s, 0)
        self.svc.start_idle_unload.assert_called_once_with()

    def test_idle_worker_skips_disabled_policy_and_shutdown_but_manual_unload_remains(self):
        original = mock.Mock(return_value="unloaded")
        guarded = self.controller._idle_guard(original)
        self.svc.idle_unload_s = 0
        self.assertEqual(guarded(idle_for=0), "disabled")
        self.assertEqual(guarded(idle_for=120), "disabled")
        original.assert_not_called()
        self.assertEqual(guarded(), "unloaded")
        self.svc.idle_unload_s = 120
        self.assertEqual(guarded(idle_for=0), "unloaded")
        original.assert_called_with(idle_for=120)
        self.assertEqual(guarded(idle_for=600), "unloaded")
        original.assert_called_with(idle_for=120)
        self.controller.stopping.set()
        self.assertEqual(guarded(idle_for=120), "busy")
        self.assertEqual(original.call_count, 3)

    def test_success_is_persisted_only_after_ready_and_refreshes_metadata(self):
        self.release.clear()
        self.assertEqual(self.controller.switch(switching.QWEN4_Q4_K_S), 202)
        self.assertTrue(self.entered.wait(2))
        self.assertEqual(self.controller.snapshot()["state"], "switching")
        self.assertEqual(self.svc.model, "old-model")
        self.assertFalse(self.controller.selected.exists())
        with self.assertRaises(switching.SwitchError) as error:
            with self.controller.admission():
                pass
        self.assertEqual(error.exception.status, 503)
        self.assertFalse(self.svc.fifo.acquire(False), "idle unload must not enter during switch")
        self.release.set()
        self.done()
        snapshot = self.controller.snapshot()
        self.assertEqual((snapshot["current"], snapshot["state"], snapshot["generation"]),
                         (switching.QWEN4_Q4_K_S, "ready", 1))
        self.assertEqual(self.svc.model, "model-" + switching.QWEN4_Q4_K_S)
        self.assertEqual(self.svc.stop_ids, {42})
        self.assertFalse(hasattr(self.svc, "_strata_context_compactor"))
        self.assertEqual(json.loads(self.controller.selected.read_text()), {"model": switching.QWEN4_Q4_K_S})
        self.assertEqual(self.controller.selected.stat().st_mode & 0o777, 0o600)

    def test_failed_target_restores_ready_timeout_before_old_engine_restart(self):
        ns = self.controller.namespace
        ns["ENGINE_READY_S"] = 900.0
        ns["apply_ready_timeout"] = lambda cfg: ns.update(ENGINE_READY_S=cfg.get("engine_ready_s", 900.0))
        self.controller.validator = lambda source, model: (switching.config_path(source, model),
                                                          {"model_name": "qwen4-35b-a3b-gsq-rco-q4_k_s", "engine_ready_s": 3600})
        original_restart = self.old.restart
        restarted = []
        def restart(tries=1):
            restarted.append(ns["ENGINE_READY_S"])
            original_restart(tries)
        self.old.restart = restart
        def fail_target(path, cfg):
            self.assertEqual(ns["ENGINE_READY_S"], 3600)
            raise RuntimeError("Target startup failed")
        self.controller.builder = fail_target
        self.assertEqual(self.controller.switch(switching.QWEN4_Q4_K_S), 202)
        self.done()
        self.assertEqual(restarted, [900.0])
        self.assertEqual(ns["ENGINE_READY_S"], 900.0)
        self.assertEqual((self.controller.current, self.controller.state), (None, "ready"))

    def test_whole_request_gate_covers_tools_or_summaries_when_engine_idle(self):
        with self.controller.admission():
            with self.controller.admission():
                self.assertEqual(self.controller.snapshot()["active_requests"], 2)
                self.assertFalse(self.svc.status["busy"])
                with self.assertRaises(switching.SwitchError) as error:
                    self.controller.switch(switching.QWEN4_Q4_K_S)
                self.assertEqual(error.exception.status, 409)
        self.assertEqual(self.controller.active, 0)
        self.assertEqual(self.events, [])

    def test_engine_queue_and_fifo_also_reject_switch(self):
        for key in ("queued", "busy"):
            self.svc.status[key] = 1
            with self.assertRaises(switching.SwitchError):
                self.controller.switch(switching.QWEN4_Q4_K_S)
            self.svc.status[key] = 0
        with self.svc.fifo:
            with self.assertRaises(switching.SwitchError):
                self.controller.switch(switching.QWEN4_Q4_K_S)
        self.assertEqual(self.events, [])

    def test_second_switch_rejected_during_loading(self):
        self.release.clear()
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.assertTrue(self.entered.wait(2))
        with self.assertRaises(switching.SwitchError) as error:
            self.controller.switch(switching.QWEN4_Q4_K_S)
        self.assertEqual(error.exception.status, 409)
        self.release.set()
        self.done()

    def test_failed_target_restores_old_engine_without_saving(self):
        self.fail_build = True
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertTrue(self.old.running)
        self.assertIs(self.svc.engine, self.old)
        self.assertEqual(self.controller.state, "ready")
        self.assertIn("前のモデルに戻しました", self.controller.error)
        self.assertFalse(self.controller.selected.exists())

    def test_failed_switch_restores_previous_queue_and_slot_policy(self):
        self.svc.requested_slots, self.svc.max_queue, self.svc.queue_timeout_s = 3, 0, 30.0
        self.fail_build = True
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertEqual((self.svc.requested_slots, self.svc.max_queue, self.svc.queue_timeout_s), (3, 0, 30.0))
        self.assertIs(self.svc.engine, self.old)

    def test_failed_persistence_unloads_target_then_restores_previous(self):
        with mock.patch.object(switching, "save_selection", side_effect=OSError("disk full")):
            self.controller.switch(switching.QWEN4_Q4_K_S)
            self.done()
        self.assertEqual(self.events[-2:], ["unload:strata-qwen4-35b-a3b-gsq-rco-q4_k_s", "restart:previous"])
        self.assertIsNone(self.controller.current)
        self.assertEqual(self.controller.state, "ready")

    def test_failed_rollback_blocks_requests_but_allows_new_selection(self):
        self.fail_build, self.old.fail_restart = True, True
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertEqual(self.controller.state, "error")
        with self.assertRaises(switching.SwitchError):
            with self.controller.admission():
                pass
        self.fail_build = False
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertEqual(self.controller.current, switching.QWEN4_Q4_K_S)

    def test_cannot_unload_old_never_starts_target(self):
        self.old.fail_unload = True
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertFalse(self.entered.is_set())
        self.assertIs(self.svc.engine, self.old)

    def test_exception_in_request_releases_admission(self):
        with self.assertRaises(ValueError):
            with self.controller.admission():
                raise ValueError("tool failure")
        self.assertEqual(self.controller.active, 0)

    def test_shutdown_during_load_cancels_target_without_persisting_or_rollback(self):
        self.release.clear()
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.assertTrue(self.entered.wait(2))
        # The real builder exits when its tracked subprocess is killed. Our
        # process-free mock cooperates by observing the same stop flag.
        def release_when_stopping():
            self.controller.stopping.wait(2)
            self.release.set()
        releaser = threading.Thread(target=release_when_stopping)
        releaser.start()
        self.controller.close()
        releaser.join(2)
        self.done()
        self.assertFalse(self.controller.selected.exists())
        self.assertNotIn("restart:previous", self.events)
        self.assertFalse(self.old.running)

    def test_unreleasable_partial_target_prevents_rollback_overlap(self):
        partial = Engine("partial", self.events)
        partial.fail_unload = True
        def failed_builder(path, cfg):
            self.controller.track_pending(partial, None)
            raise RuntimeError("partial start failed")
        self.controller.builder = failed_builder
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertEqual(self.controller.state, "error")
        self.assertNotIn("restart:previous", self.events)
        self.assertFalse(self.old.running)
        # Retrying another target must not overlap with this unreleased process.
        self.controller.builder = self.build
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertFalse(self.entered.is_set())
        self.assertEqual(self.controller.state, "error")
        partial.fail_unload = False
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertEqual(self.controller.current, switching.QWEN4_Q4_K_S)

    def test_lazy_bootstrap_loads_asynchronously_and_gates_requests(self):
        self.old.running = False
        self.svc.config_path = str(switching.config_path(self.root, switching.QWEN4_Q4_K_S))
        self.controller.current = switching.QWEN4_Q4_K_S
        self.release.clear()
        self.controller.namespace["StrataEngine"] = Engine
        self.controller.bootstrap()
        self.assertTrue(self.entered.wait(2))
        self.assertEqual(self.controller.state, "switching")
        self.assertFalse(self.controller.selected.exists())
        with self.assertRaises(switching.SwitchError):
            with self.controller.admission():
                pass
        self.release.set()
        self.done()
        self.assertEqual(self.controller.current, switching.QWEN4_Q4_K_S)
        self.assertEqual(self.controller.state, "ready")
        self.assertTrue(self.svc.loaded())

    def test_lazy_bootstrap_failure_does_not_restart_failed_selection(self):
        self.old.running = False
        self.svc.config_path = str(switching.config_path(self.root, switching.QWEN4_Q4_K_S))
        self.controller.current = switching.QWEN4_Q4_K_S
        self.fail_build = True
        self.controller.namespace["StrataEngine"] = Engine
        switching.save_selection(self.controller.selected, switching.QWEN4_Q4_K_S)
        self.controller.bootstrap()
        self.done()
        self.assertEqual(self.controller.state, "error")
        self.assertNotIn("restart:previous", self.events)
        self.assertEqual(json.loads(self.controller.selected.read_text()), {"model": switching.QWEN4_Q4_K_S})
        # Catalog and admission-free UI routes remain available; reloading
        # the model can be triggered without restarting this HTTP service.
        self.assertEqual(self.controller.snapshot()["current"], switching.QWEN4_Q4_K_S)
        self.fail_build = False
        self.controller.current = None
        self.controller.switch(switching.QWEN4_Q4_K_S)
        self.done()
        self.assertEqual(self.controller.current, switching.QWEN4_Q4_K_S)
        self.assertEqual(self.controller.state, "ready")

    def test_loaded_bootstrap_and_non_strata_engines_do_not_start_workers(self):
        self.controller.namespace["StrataEngine"] = Engine
        self.controller.bootstrap()
        self.assertIsNone(self.controller.worker)
        self.old.running = False
        self.controller.namespace["StrataEngine"] = type("DifferentEngine", (), {})
        self.controller.bootstrap()
        self.assertIsNone(self.controller.worker)

    def test_unavailable_lazy_startup_remains_selectable(self):
        self.old.running = False
        self.svc.config_path = str(switching.config_path(self.root, switching.QWEN4_Q4_K_S))
        self.controller.current = switching.QWEN4_Q4_K_S
        self.controller.namespace["StrataEngine"] = Engine
        def missing(source, model):
            raise switching.SwitchError(503, "not installed")
        self.controller.validator = missing
        self.controller.bootstrap()
        self.assertEqual(self.controller.state, "error")
        self.assertEqual(self.events, [])
        self.assertTrue(all(not entry["installed"] for entry in self.controller.snapshot()["models"]))

    def test_same_model_is_noop(self):
        self.controller.current = switching.QWEN4_Q4_K_S
        self.assertEqual(self.controller.switch(switching.QWEN4_Q4_K_S), 200)
        self.assertEqual(self.events, [])

    def test_client_cannot_supply_filesystem_paths(self):
        for name in ("../evil", "/tmp/evil.json", None, [], "IQ4_XS_V31"):
            with self.assertRaises(switching.SwitchError) as error:
                self.controller.switch(name)
            self.assertEqual(error.exception.status, 400)
        self.assertEqual(self.events, [])

    def test_retired_ids_are_rejected_with_400(self):
        self.assertEqual(set(switching.MODELS), {switching.QWEN4_Q4_K_S, switching.QWEN4_ENPITSU_JA, switching.MUSE_GLIMMER_IQ3_S})
        for retired in ("iq2_xs", "iq3_xxs", "iq3_s", "iq4_xs", "iq4_xs_v31", "q4_k_xl",
                        "inkling_sq20", "glm53_maya_xs", "qwen4_compact", "qwen4_ultra", "qwen4_balanced"):
            with self.assertRaises(switching.SwitchError) as error:
                self.controller.switch(retired)
            self.assertEqual(error.exception.status, 400)
            with self.assertRaises(switching.SwitchError) as error:
                switching.config_path(self.root, retired)
            self.assertEqual(error.exception.status, 400)
        self.assertEqual(self.events, [])


class IdleStarter(unittest.TestCase):
    def test_existing_worker_starts_once_across_positive_and_zero_policies(self):
        class Service:
            idle_unload_s = 0
            starts = 0
            engine = SimpleNamespace(unload=lambda: None)
            def start_idle_unload(self):
                self.starts += 1
        switching.install_idle_unload_policy(Service)
        switching.install_idle_unload_policy(Service)
        service = Service()
        service.start_idle_unload()
        self.assertEqual(service.starts, 0)
        service.idle_unload_s = 120
        service.start_idle_unload()
        service.start_idle_unload()
        service.idle_unload_s = 0
        service.start_idle_unload()
        service.idle_unload_s = 60
        service.start_idle_unload()
        self.assertEqual(service.starts, 1)


class Config(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.cfg = qwen4_gguf_config(self.root, switching.QWEN4_Q4_K_S)
        self.path = switching.config_path(self.root, switching.QWEN4_Q4_K_S)
        self.path.write_text(json.dumps(self.cfg))

    def test_missing_model_is_unavailable(self):
        (self.root / "trunk40-GSQ-RCO-Q4_K_S.gguf").unlink()
        with self.assertRaises(switching.SwitchError) as error:
            switching.read_config(self.root, switching.QWEN4_Q4_K_S)
        self.assertEqual(error.exception.status, 503)

    def test_model_queue_policy_validates_and_resets_on_switch(self):
        self.assertEqual(switching.runtime_policy({}),
                         {"requested_slots": 1, "max_queue": None, "queue_timeout_s": None})
        self.assertEqual(switching.runtime_policy({"parallel": 4, "max_queue": 0, "queue_timeout": 30}),
                         {"requested_slots": 4, "max_queue": 0, "queue_timeout_s": 30.0})
        self.assertEqual(switching.runtime_policy({"args": ["--batch", "3"]})["requested_slots"], 3)
        self.assertEqual(switching.runtime_policy({"args": ["--parallel", "2"]})["requested_slots"], 2)
        for config in ({"parallel": True}, {"parallel": 0}, {"parallel": "3"},
                       {"max_queue": -1}, {"max_queue": True}, {"queue_timeout": 30},
                       {"max_queue": 0, "queue_timeout": float("nan")},
                       {"max_queue": 0, "queue_timeout": float("inf")}):
            with self.subTest(config=config), self.assertRaises(ValueError):
                switching.runtime_policy(config)

    def test_idle_policy_rejects_invalid_values_and_has_host_zero_default(self):
        self.assertEqual(switching.idle_unload_seconds({}), 0)
        self.assertEqual(switching.idle_unload_seconds({"idle_unload_s": 120}), 120)
        for value in (True, -1, "120", None, float("nan"), float("inf")):
            with self.subTest(value=value), self.assertRaises(ValueError):
                switching.idle_unload_seconds({"idle_unload_s": value})
        self.path.write_text(json.dumps({**self.cfg, "idle_unload_s": -1}))
        with self.assertRaises(switching.SwitchError):
            switching.read_config(self.root, switching.QWEN4_Q4_K_S)

    def test_saved_selection_restored_and_missing_selection_falls_back(self):
        selected = self.root / "selected.json"
        switching.save_selection(selected, switching.QWEN4_Q4_K_S)
        self.assertEqual(switching.choose_config(self.root, selected), self.path)
        trunk = self.root / "trunk40-GSQ-RCO-Q4_K_S.gguf"
        trunk.unlink()
        # Nothing is installed now: startup fails usefully instead of pointing
        # at an unvalidated hard-coded config.
        with self.assertRaises(switching.SwitchError) as error:
            switching.choose_config(self.root, selected)
        self.assertEqual(error.exception.status, 503)
        qwen4_gguf_config(self.root, switching.QWEN4_Q4_K_S)
        selected.write_text('{"model":"../../secret"}')
        self.assertEqual(switching.choose_config(self.root, selected), self.path)

    def test_retired_saved_selection_falls_back_to_first_installed(self):
        # An upgrade that retires legacy models must not break startup: the
        # stale selection falls back to Qwen4 GSQ-RCO-Q4_K_S.
        selected = self.root / "selected.json"
        for retired in ("iq2_xs", "iq3_xxs", "iq3_s", "iq4_xs", "iq4_xs_v31",
                        "q4_k_xl", "qwen4_compact", "qwen4_ultra", "qwen4_balanced"):
            switching.save_selection(selected, retired)
            self.assertEqual(switching.choose_config(self.root, selected), self.path)
            self.assertEqual(json.loads(selected.read_text()), {"model": retired},
                             "startup must not rewrite the selection before a load succeeds")
        # Malformed and unknown selections behave the same way.
        for junk in ('{"model": "nope"}', 'not json', '{}', '{"model": 42}'):
            selected.write_text(junk)
            self.assertEqual(switching.choose_config(self.root, selected), self.path)

    def test_valid_saved_retained_selection_is_preserved(self):
        # Each installed model retains its selection across restarts.
        selected = self.root / "selected.json"
        for model in switching.MODELS:
            config = switching.config_path(self.root, model)
            cfg = muse_glimmer_gguf_config(self.root) if model == switching.MUSE_GLIMMER_IQ3_S else qwen4_gguf_config(self.root, model)
            config.write_text(json.dumps(cfg))
            switching.save_selection(selected, model)
            self.assertEqual(switching.choose_config(self.root, selected), config)
            self.assertEqual(json.loads(selected.read_text()), {"model": model})

    def test_muse_glimmer_validation_snapshot_and_companions(self):
        cfg = muse_glimmer_gguf_config(self.root)
        path = switching.config_path(self.root, switching.MUSE_GLIMMER_IQ3_S)
        path.write_text(json.dumps(cfg))
        self.assertEqual(switching.read_config(self.root, switching.MUSE_GLIMMER_IQ3_S), (path, cfg))
        fields = {name: None for name in switching.MODEL_FIELDS}
        fields["config_path"] = str(path)
        fields["model"] = "x"
        svc = SimpleNamespace(**fields, status_lock=threading.Lock(),
                              status={"busy": False, "queued": 0}, loaded=lambda: False)
        controller = switching.ModelController(svc, {}, source=self.root)
        entry = next(m for m in controller.snapshot()["models"] if m["id"] == switching.MUSE_GLIMMER_IQ3_S)
        self.assertTrue(entry["installed"])
        self.assertEqual(entry["max_context"], 262144)
        self.assertEqual(entry["model_name"], "glimmer-gsq-rco-iq3_s")
        # Truncated main GGUF or invalid draft/mmproj header must fail cleanly.
        gguf = self.root / "Muse-Glimmer-1.5-30B-GSQ-RCO-IQ3_S.gguf"
        gguf.write_bytes(b"GGUF")
        with self.assertRaises(switching.SwitchError):
            switching.read_config(self.root, switching.MUSE_GLIMMER_IQ3_S)
        with gguf.open("wb") as stream:
            stream.write(b"GGUF")
            stream.truncate(13_442_362_880)
        draft = self.root / "models/glimmer/dflash-Muse-Glimmer-1.5-30B-Q4_K.gguf"
        draft.write_bytes(b"NOPE")
        with self.assertRaises(switching.SwitchError):
            switching.read_config(self.root, switching.MUSE_GLIMMER_IQ3_S)
        draft.write_bytes(b"GGUFok")
        self.assertEqual(switching.read_config(self.root, switching.MUSE_GLIMMER_IQ3_S), (path, cfg))

    def test_incomplete_enpitsu_ja_does_not_displace_working_q4_k_s(self):
        cfg = qwen4_gguf_config(self.root, switching.QWEN4_ENPITSU_JA)
        switching.config_path(self.root, switching.QWEN4_ENPITSU_JA).write_text(json.dumps(cfg))
        selected = self.root / "selected.json"
        switching.save_selection(selected, switching.QWEN4_ENPITSU_JA)
        self.assertEqual(switching.choose_config(self.root, selected), switching.config_path(self.root, switching.QWEN4_ENPITSU_JA))
        (self.root / "trunk40-Enpitsu-JA-v2.1-Q4_K_M.gguf").write_bytes(b"GGUF")
        with self.assertRaises(switching.SwitchError):
            switching.read_config(self.root, switching.QWEN4_ENPITSU_JA)
        self.assertEqual(switching.choose_config(self.root, selected), self.path)

    def test_choose_config_cli_reports_failure_and_exits_nonzero(self):
        # The startup CLI must print a concise message to stderr and exit
        # nonzero when no installed config validates.
        (self.root / "trunk40-GSQ-RCO-Q4_K_S.gguf").unlink()
        result = subprocess.run([sys.executable, str(Path(__file__).with_name("model-switching.py")),
                                 "--choose-config", str(self.root)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout.strip(), "")
        self.assertIn("利用可能なモデルがありません", result.stderr)

    def test_q4_k_s_has_independent_config_identity_and_fallback(self):
        path = switching.config_path(self.root, switching.QWEN4_Q4_K_S)
        self.assertEqual(path.name, "strata-qwen4-35b-a3b-gsq-rco-q4_k_s.json")
        self.assertEqual(switching.read_config(self.root, switching.QWEN4_Q4_K_S), (path, self.cfg))
        selected = self.root / "selected.json"
        self.assertEqual(switching.choose_config(self.root, selected), path)
        fields = {name: None for name in switching.MODEL_FIELDS}
        fields["config_path"] = str(path)
        self.assertEqual(switching.ModelController(SimpleNamespace(**fields), {}, source=self.root).current,
                         switching.QWEN4_Q4_K_S)
        path.write_text(json.dumps({**self.cfg, "model_name": "wrong-model"}))
        with self.assertRaisesRegex(switching.SwitchError, "q4-lite main engine"):
            switching.read_config(self.root, switching.QWEN4_Q4_K_S)

    def test_q4_k_s_rejects_missing_truncated_or_invalid_trunk_and_ple(self):
        path = switching.config_path(self.root, switching.QWEN4_Q4_K_S)
        for name, size in (("trunk40-GSQ-RCO-Q4_K_S.gguf", 20_437_597_504),
                           ("Qwen4-35B-A3B-PLE-Q8_0.gguf", 21_760_423_792)):
            asset = self.root / name
            for problem in ("missing", "truncated", "header"):
                with self.subTest(asset=name, problem=problem):
                    if problem == "missing":
                        asset.unlink()
                    else:
                        with asset.open("wb") as stream:
                            stream.write(b"nope" if problem == "header" else b"GGUF")
                            stream.truncate(size if problem == "header" else size - 1)
                    with self.assertRaises(switching.SwitchError):
                        switching.read_config(self.root, switching.QWEN4_Q4_K_S)
                    with asset.open("wb") as stream:
                        stream.write(b"GGUF")
                        stream.truncate(size)
        self.assertEqual(switching.read_config(self.root, switching.QWEN4_Q4_K_S), (path, self.cfg))
        (self.root / "pack/native_experts.txt").unlink()
        with self.assertRaises(switching.SwitchError):
            switching.read_config(self.root, switching.QWEN4_Q4_K_S)

    def test_q4_k_s_missing_config_is_unavailable_but_catalog_stays_safe(self):
        # No config file at all: read_config reports not-ready, and the catalog
        # still lists qwen4_q4_k_s without raising.
        self.path.unlink()
        with self.assertRaises(switching.SwitchError) as error:
            switching.read_config(self.root, switching.QWEN4_Q4_K_S)
        self.assertEqual(error.exception.status, 503)
        fields = {name: None for name in switching.MODEL_FIELDS}
        fields["config_path"] = str(switching.config_path(self.root, switching.QWEN4_Q4_K_S))
        fields["model"] = "x"
        svc = SimpleNamespace(**fields, status_lock=threading.Lock(),
                              status={"busy": False, "queued": 0}, loaded=lambda: False)
        controller = switching.ModelController(svc, {}, source=self.root)
        catalog = controller.snapshot()["models"]
        self.assertEqual({entry["id"] for entry in catalog}, set(switching.MODELS))
        self.assertFalse(any(entry["installed"] for entry in catalog))
        self.assertEqual(controller.current, switching.QWEN4_Q4_K_S)


class Handler(unittest.TestCase):
    def make(self, path, origin=False, authorized=True):
        events = []
        class Base:
            def _authorized(self):
                events.append("auth")
                return authorized
            def _foreign_origin(self):
                return origin
            def _own_page(self, what):
                return not origin and self.headers.get("Content-Type") == "application/json"
            def do_POST(self):
                events.append("base")
                self.assertion()
            def send_response(self, status):
                self.status = status
            def send_header(self, key, value):
                pass
            def end_headers(self):
                pass
            def _chunked(self):
                return False
        controller = mock.Mock()
        @contextmanager
        def admission(**kwargs):
            events.append("enter")
            try:
                yield
            finally:
                events.append("exit")
        controller.admission = admission
        controller.snapshot.return_value = {"state": "ready"}
        controller.switch.return_value = 202
        handler = switching.wrap_handler(Base, controller, type("BadBody", (Exception,), {}))()
        handler.path, handler.wfile = path, io.BytesIO()
        payload = b'{"model":"qwen4_q4_k_s"}'
        handler.headers = {"Content-Type": "application/json", "Content-Length": str(len(payload))}
        handler.rfile = io.BytesIO(payload)
        handler.connection = mock.Mock()
        handler.connection.gettimeout.return_value = None
        handler.assertion = lambda: events.append("request-tools-and-compaction")
        return handler, controller, events

    def test_stream_and_tools_stay_inside_gate(self):
        for path in ("/v1/chat/completions", "/v1/messages", "/v1/responses", "/config", "/unload", "/settings"):
            handler, _, events = self.make(path)
            handler.do_POST()
            self.assertEqual(events, ["auth", "enter", "base", "request-tools-and-compaction", "exit"])

    def test_upstream_anthropic_alias_counts_as_inference_but_token_counter_does_not(self):
        for path, inference in (("/v1/v1/messages/?beta=true", True),
                                ("/v1/v1/messages/count_tokens/?beta=true", False)):
            with self.subTest(path=path):
                handler, controller, _ = self.make(path)
                with mock.patch.object(controller, "admission", wraps=controller.admission) as admission:
                    handler.do_POST()
                    admission.assert_called_once_with(inference=inference)

    def test_history_and_workspace_remain_available_during_switch(self):
        for path in ("/history", "/workspace/validate"):
            handler, _, events = self.make(path)
            handler.do_POST()
            self.assertNotIn("enter", events)

    def test_foreign_origin_cannot_select_or_read_catalog(self):
        handler, controller, _ = self.make("/strata/models", origin=True)
        handler.do_POST()
        controller.switch.assert_not_called()
        handler.do_GET()
        self.assertEqual(handler.status, 403)
        controller.snapshot.assert_not_called()

    def test_unauthorized_request_never_enters_gate_or_catalog(self):
        for path in ("/strata/models", "/v1/chat/completions"):
            handler, controller, events = self.make(path, authorized=False)
            handler.do_POST()
            self.assertEqual(events, ["auth"])
            controller.switch.assert_not_called()

    def test_invalid_json_schema_is_400(self):
        handler, controller, _ = self.make("/strata/models")
        raw = b'{"model":"qwen4_q4_k_s","path":"evil"}'
        handler.rfile = io.BytesIO(raw)
        handler.headers["Content-Length"] = str(len(raw))
        handler.do_POST()
        self.assertEqual(handler.status, 400)
        controller.switch.assert_not_called()

    def test_retired_model_selection_is_400(self):
        # The HTTP layer must reject retired IDs with the config_path 400.
        for retired in ("iq2_xs", "iq3_xxs"):
            handler, controller, _ = self.make("/strata/models")
            raw = json.dumps({"model": retired}).encode()
            handler.rfile = io.BytesIO(raw)
            handler.headers["Content-Length"] = str(len(raw))
            def raise_on_retired(model):
                switching.config_path(Path("/unused"), model)
            controller.switch.side_effect = raise_on_retired
            handler.do_POST()
            self.assertEqual(handler.status, 400)


@unittest.skipUnless(os.environ.get("STRATA_TEST_SOURCE"), "set STRATA_TEST_SOURCE for upstream mock HTTP integration")
class UpstreamIntegration(unittest.TestCase):
    @staticmethod
    def load_tokenizer(directory):
        if os.environ.get("STRATA_TOKENIZER_LIB"):
            from native_tokenizer import load_pack
            return load_pack(directory)
        # These lifecycle tests also run against upstream and a tiny pack on its own.
        import strata_tokenizer as ST
        vocab = json.loads((directory / "vocab.json").read_text())
        return ST.Tokenizer(sorted(vocab, key=vocab.get), (directory / "merges.txt").read_text().splitlines(),
                            json.loads((directory / "token_type.json").read_text()))

    def config(self, source, root):
        import strata_tokenizer as ST
        cfg = qwen4_gguf_config(root, switching.QWEN4_Q4_K_S)
        tokenizer = root / "tokenizer"
        tokens = [ST.BYTE_TO_UNICODE[b] for b in range(256)] + [
            "<|im_start|>", "<|im_end|>", "<|endoftext|>",
            "<|vision_start|>", "<|image_pad|>", "<|vision_end|>", "he"]
        (tokenizer / "vocab.json").write_text(json.dumps({token: i for i, token in enumerate(tokens)}))
        (tokenizer / "token_type.json").write_text(json.dumps([1] * 256 + [3] * 6 + [1]))
        (tokenizer / "merges.txt").write_text("h e")
        (tokenizer / "tokenizer.json").write_text(json.dumps({"model": "gpt2", "pre": "qwen35",
                                                             "vocab_size": len(tokens), "n_merges": 1}))
        cfg["tokenizer"] = str(tokenizer)
        cfg["vision"] = None
        return cfg

    def test_lazy_startup_failure_keeps_http_and_allows_another_selection(self):
        source = Path(os.environ["STRATA_TEST_SOURCE"])
        sys.path.insert(0, str(source))
        loaded = runpy.run_path(str(source / "serve/server.py"), run_name="strata_lazy_start_test")
        ns = loaded["main"].__globals__
        class LazyMock(ns["MockEngine"]):
            running = False
            restarts = 0
            def alive(self):
                return self.running
            def unload(self):
                self.running = False
            def restart(self, tries=1):
                self.restarts += 1
                raise RuntimeError("startup model cannot load")
        ns["StrataEngine"] = LazyMock
        switching.install(ns, self.load_tokenizer)
        entered, release = threading.Event(), threading.Event()
        real_builder = switching.build_runtime
        def builder(*args):
            if not release.is_set():
                entered.set()
                if not release.wait(5):
                    raise RuntimeError("test startup timeout")
                raise RuntimeError("startup model cannot load")
            return real_builder(*args)
        with tempfile.TemporaryDirectory() as temporary, mock.patch.object(switching, "build_runtime", side_effect=builder):
            root = Path(temporary)
            cfg = self.config(source, root)
            switching.config_path(root, switching.QWEN4_Q4_K_S).write_text(json.dumps(cfg))
            tok = ns["ByteTokenizer"]()
            engine = LazyMock(tok, "hello")
            svc = ns["Service"](engine, tok, ns["ChatTemplate"](source / "serve/chat_template.jinja"),
                                model_name=cfg["model_name"])
            svc.config_path = str(root / switching.config_path(root, switching.QWEN4_Q4_K_S).name)
            httpd = ThreadingHTTPServer(("127.0.0.1", 0), ns["make_handler"](svc))
            svc._strata_models.selected = root / "selected.json"
            thread = threading.Thread(target=httpd.serve_forever, daemon=True)
            thread.start()
            url = f"http://127.0.0.1:{httpd.server_port}"
            try:
                self.assertTrue(entered.wait(2))
                with urllib.request.urlopen(url + "/health", timeout=3) as response:
                    self.assertEqual(response.status, 200)
                    self.assertFalse(json.load(response)["loaded"])
                with urllib.request.urlopen(url + "/strata/models", timeout=3) as response:
                    self.assertEqual(json.load(response)["state"], "switching")
                release.set()
                svc._strata_models.worker.join(5)
                with urllib.request.urlopen(url + "/strata/models", timeout=3) as response:
                    self.assertEqual(json.load(response)["state"], "error")
                self.assertEqual(engine.restarts, 0, "the failed startup model must not load again as rollback")
                self.assertFalse(svc._strata_models.selected.exists())
                request = urllib.request.Request(url + "/strata/models",
                                                 data=json.dumps({"model": switching.QWEN4_Q4_K_S}).encode(),
                                                 headers={"Content-Type": "application/json"})
                with urllib.request.urlopen(request, timeout=3) as response:
                    self.assertEqual(response.status, 202)
                svc._strata_models.worker.join(5)
                with urllib.request.urlopen(url + "/strata/models", timeout=3) as response:
                    state = json.load(response)
                    self.assertEqual((state["state"], state["current"]), ("ready", switching.QWEN4_Q4_K_S))
            finally:
                release.set()
                httpd.shutdown()
                httpd.server_close()
                svc._strata_models.close()
                thread.join(2)

    def test_failed_switch_preserves_encoder_and_policy(self):
        source = Path(os.environ["STRATA_TEST_SOURCE"])
        sys.path.insert(0, str(source))
        loaded = runpy.run_path(str(source / "serve/server.py"), run_name="strata_rollback_test")
        ns = loaded["main"].__globals__
        switching.install(ns, self.load_tokenizer)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            cfg = self.config(source, root)
            switching.config_path(root, switching.QWEN4_Q4_K_S).write_text(json.dumps(cfg))
            tok = ns["ByteTokenizer"]()
            svc = ns["Service"](ns["MockEngine"](tok, "hello"), tok,
                                ns["ChatTemplate"](source / "serve/chat_template.jinja"), model_name="test-previous")
            svc.config_path = str(root / "strata-previous.json")
            svc.model_arch = "qwen4exp"
            svc.answer_room = True
            httpd = ThreadingHTTPServer(("127.0.0.1", 0), ns["make_handler"](svc))
            svc._strata_models.selected = root / "selected.json"
            thread = threading.Thread(target=httpd.serve_forever, daemon=True)
            thread.start()
            url = f"http://127.0.0.1:{httpd.server_port}"
            def request(path, body=None):
                req = urllib.request.Request(url + path, data=json.dumps(body).encode() if body else None,
                                             headers={"Content-Type": "application/json"})
                with urllib.request.urlopen(req, timeout=5) as response:
                    return response.status, json.load(response)
            try:
                # First switch to iq4_xs_v31 succeeds (baseline is previous).
                code, _ = request("/strata/models", {"model": switching.QWEN4_Q4_K_S})
                self.assertEqual(code, 202)
                svc._strata_models.worker.join(5)
                _, state = request("/strata/models")
                self.assertEqual(state["state"], "ready")
                saved_prompts = svc.prompts
                saved_tok = svc.tok
                saved_arch = svc.model_arch
                saved_room = svc.answer_room
                self.assertIs(saved_prompts.tok, saved_tok)
                # Force a reload attempt that fails mid-switch and verify rollback preserves everything.
                svc._strata_models.current = None
                def failing_builder(*args):
                    raise RuntimeError("simulated target failure")
                with mock.patch.object(switching, "build_runtime", side_effect=failing_builder):
                    code, _ = request("/strata/models", {"model": switching.QWEN4_Q4_K_S})
                    self.assertEqual(code, 202)
                    svc._strata_models.worker.join(5)
                _, state = request("/strata/models")
                self.assertEqual(state["state"], "ready")
                self.assertIsNone(state["current"])
                # After rollback: encoder, tokenizer, arch and answer_room are the originals
                self.assertIs(svc.prompts, saved_prompts, "prompts must be the original encoder after rollback")
                self.assertIs(svc.prompts.tok, saved_tok, "prompts.tok must still be the saved tokenizer")
                self.assertIs(svc.tok, saved_tok)
                self.assertEqual(svc.model_arch, saved_arch)
                self.assertEqual(svc.answer_room, saved_room)
            finally:
                httpd.shutdown()
                httpd.server_close()
                svc._strata_models.close()
                thread.join(2)

    def test_qwen4_and_muse_glimmer_switch_isolates_family_and_shared_settings(self):
        import strata_tokenizer as ST
        source = Path(os.environ["STRATA_TEST_SOURCE"])
        sys.path.insert(0, str(source))
        loaded = runpy.run_path(str(source / "serve/server.py"), run_name="strata_glimmer_switch_test")
        ns = loaded["main"].__globals__
        switching.install(ns, self.load_tokenizer)
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            q_cfg = self.config(source, root)
            switching.config_path(root, switching.QWEN4_Q4_K_S).write_text(json.dumps(q_cfg))
            m_cfg = muse_glimmer_gguf_config(root)
            tok_dir = root / "glimmer-tok"
            tokens = [ST.BYTE_TO_UNICODE[b] for b in range(256)] + [
                "<|begin_of_text|>", "<|end_of_text|>", "<|eot|>", "<think>", "</think>", "he"]
            (tok_dir / "vocab.json").write_text(json.dumps({t: i for i, t in enumerate(tokens)}))
            (tok_dir / "token_type.json").write_text(json.dumps([1] * 256 + [3] * 5 + [1]))
            (tok_dir / "merges.txt").write_text("h e\n")
            (tok_dir / "tokenizer.json").write_text(json.dumps({
                "model": "gpt2", "pre": "llama4", "vocab_size": len(tokens),
                "special_ids": {"bos": 256, "eos": 257},
            }))
            (tok_dir / "chat_template.jinja").write_text((source / "serve/chat_template.jinja").read_text())
            switching.config_path(root, switching.MUSE_GLIMMER_IQ3_S).write_text(json.dumps(m_cfg))
            # clean_shared_defaults must accept muse=True with xhigh.
            self.assertEqual(ns["clean_shared_defaults"]({"reasoning_effort": "xhigh"}, muse=True),
                             {"reasoning_effort": "xhigh"})
            tok = ns["ByteTokenizer"]()
            svc = ns["Service"](ns["MockEngine"](tok, "hello"), tok,
                                ns["ChatTemplate"](source / "serve/chat_template.jinja"), model_name="init")
            svc.config_path = str(root / switching.config_path(root, switching.QWEN4_Q4_K_S).name)
            httpd = ThreadingHTTPServer(("127.0.0.1", 0), ns["make_handler"](svc))
            svc._strata_models.selected = root / "selected.json"
            thread = threading.Thread(target=httpd.serve_forever, daemon=True)
            thread.start()
            url = f"http://127.0.0.1:{httpd.server_port}"
            try:
                for target, exp_arch, exp_family, exp_muse in (
                    (switching.MUSE_GLIMMER_IQ3_S, "muse-glimmer", "muse", True),
                    (switching.QWEN4_Q4_K_S, "qwen4exp_q4_lite", "qwen4", False),
                    (switching.MUSE_GLIMMER_IQ3_S, "muse-glimmer", "muse", True),
                ):
                    req = urllib.request.Request(url + "/strata/models", data=json.dumps({"model": target}).encode(),
                                                 headers={"Content-Type": "application/json"})
                    with urllib.request.urlopen(req, timeout=5) as resp:
                        self.assertEqual(resp.status, 202)
                    svc._strata_models.worker.join(5)
                    with urllib.request.urlopen(url + "/strata/models", timeout=5) as resp:
                        state = json.load(resp)
                    self.assertEqual((state["state"], state["current"]), ("ready", target))
                    self.assertEqual(svc.model_arch, exp_arch)
                    self.assertEqual(svc.family, exp_family)
                    self.assertEqual(svc.muse, exp_muse)
                    self.assertEqual(svc.engine.muse_engine, exp_muse)
            finally:
                httpd.shutdown()
                httpd.server_close()
                svc._strata_models.close()
                thread.join(2)


class TestDesktopAccent(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.accent_dir = self.root / "ringo-appearance-apply"
        self.accent_dir.mkdir()
        self.accent_path = self.accent_dir / "accent.json"

    def write_accent(self, obj):
        self.accent_path.write_text(json.dumps(obj), encoding="utf-8")

    def test_valid_purple_with_extra_fields_filtered(self):
        self.write_accent({"version": 1, "native": "purple", "color": "#9141AC", "light": "#B076C3", "extra": "junk", "foo": 42})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            result = switching.read_desktop_accent()
        self.assertEqual(result, {"version": 1, "native": "purple", "color": "#9141ac", "light": "#b076c3"})

    def test_hex_normalized_lowercase(self):
        self.write_accent({"version": 1, "native": "teal", "color": "#AABBCC", "light": "#DDEEFF"})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            result = switching.read_desktop_accent()
        self.assertEqual(result["color"], "#aabbcc")
        self.assertEqual(result["light"], "#ddeeff")

    def test_missing_file_returns_none(self):
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_invalid_utf8_returns_none(self):
        self.accent_path.write_bytes(b"\xff\xfe\x00invalid")
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_invalid_json_returns_none(self):
        self.accent_path.write_text("not json{{{", encoding="utf-8")
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_nonobject_returns_none(self):
        self.accent_path.write_text('[1,2,3]', encoding="utf-8")
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_invalid_version_bool_rejected(self):
        self.write_accent({"version": True, "native": "blue", "color": "#0000ff", "light": "#8888ff"})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_invalid_version_float_rejected(self):
        self.write_accent({"version": 1.0, "native": "blue", "color": "#0000ff", "light": "#8888ff"})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_trailing_newline_color_and_light_rejected(self):
        for field in ("color", "light"):
            with self.subTest(field=field):
                payload = {"version": 1, "native": "blue", "color": "#0000ff", "light": "#8888ff"}
                payload[field] = payload[field] + "\n"
                self.write_accent(payload)
                with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
                    self.assertIsNone(switching.read_desktop_accent())

    def test_deeply_nested_json_rejected(self):
        accent_path = self.root / "ringo-appearance-apply" / "accent.json"
        accent_path.parent.mkdir(parents=True, exist_ok=True)
        accent_path.write_text("[" * 1500 + "0" + "]" * 1500)
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_invalid_version_wrong_int_rejected(self):
        self.write_accent({"version": 2, "native": "blue", "color": "#0000ff", "light": "#8888ff"})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_invalid_version_string_rejected(self):
        self.write_accent({"version": "1", "native": "blue", "color": "#0000ff", "light": "#8888ff"})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_invalid_native_rejected(self):
        self.write_accent({"version": 1, "native": "magenta", "color": "#0000ff", "light": "#8888ff"})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_invalid_hex_color_rejected(self):
        self.write_accent({"version": 1, "native": "blue", "color": "#00ff", "light": "#8888ff"})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_invalid_hex_light_rejected(self):
        self.write_accent({"version": 1, "native": "blue", "color": "#0000ff", "light": "notahex"})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_nonstring_color_rejected(self):
        self.write_accent({"version": 1, "native": "blue", "color": 123456, "light": "#8888ff"})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_oversize_file_rejected(self):
        # 4097 bytes of valid JSON padding
        padding = "x" * (4097 - len(json.dumps({"version": 1, "native": "blue", "color": "#0000ff", "light": "#8888ff"})))
        self.accent_path.write_text(json.dumps({"version": 1, "native": "blue", "color": "#0000ff", "light": "#8888ff", "pad": padding}), encoding="utf-8")
        self.assertGreater(self.accent_path.stat().st_size, 4096)
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            self.assertIsNone(switching.read_desktop_accent())

    def test_exactly_4096_bytes_accepted(self):
        obj = {"version": 1, "native": "blue", "color": "#0000ff", "light": "#8888ff"}
        base = json.dumps(obj)
        pad_len = 4096 - len(base)
        obj["pad"] = "x" * (pad_len - 10)
        text = json.dumps(obj)
        # Adjust to exactly 4096
        diff = 4096 - len(text)
        obj["pad"] = "x" * (len(obj["pad"]) + diff)
        text = json.dumps(obj)
        assert len(text) == 4096, f"got {len(text)}"
        self.accent_path.write_text(text, encoding="utf-8")
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            result = switching.read_desktop_accent()
        self.assertIsNotNone(result)
        self.assertEqual(result["native"], "blue")

    def test_absolute_xdg_override(self):
        self.write_accent({"version": 1, "native": "green", "color": "#00ff00", "light": "#88ff88"})
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
            result = switching.read_desktop_accent()
        self.assertEqual(result["native"], "green")

    def test_empty_xdg_falls_back_to_home(self):
        home_dir = self.root / "fakehome"
        state_dir = home_dir / ".local" / "state" / "ringo-appearance-apply"
        state_dir.mkdir(parents=True)
        (state_dir / "accent.json").write_text(json.dumps({"version": 1, "native": "orange", "color": "#ff8800", "light": "#ffbb66"}), encoding="utf-8")
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": ""}), mock.patch.object(Path, "home", return_value=home_dir):
            result = switching.read_desktop_accent()
        self.assertEqual(result["native"], "orange")

    def test_relative_xdg_falls_back_to_home(self):
        home_dir = self.root / "fakehome2"
        state_dir = home_dir / ".local" / "state" / "ringo-appearance-apply"
        state_dir.mkdir(parents=True)
        (state_dir / "accent.json").write_text(json.dumps({"version": 1, "native": "red", "color": "#ff0000", "light": "#ff8888"}), encoding="utf-8")
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": "relative/path"}), mock.patch.object(Path, "home", return_value=home_dir):
            result = switching.read_desktop_accent()
        self.assertEqual(result["native"], "red")

    def test_all_natives_accepted(self):
        for native in ("blue", "teal", "green", "yellow", "orange", "red", "pink", "purple", "slate"):
            self.write_accent({"version": 1, "native": native, "color": "#aabbcc", "light": "#ddeeff"})
            with mock.patch.dict(os.environ, {"XDG_STATE_HOME": str(self.root)}):
                result = switching.read_desktop_accent()
            self.assertIsNotNone(result, f"native {native} should be valid")
            self.assertEqual(result["native"], native)


class TestGetPayloadAccent(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)

    def _make_handler(self, controller):
        class FakeHandler:
            def _authorized(self): return True
            def _foreign_origin(self): return False
            def send_response(self, s): self.status = s
            def send_header(self, k, v): pass
            def end_headers(self): pass
        handler_cls = switching.wrap_handler(FakeHandler, controller, type("BadBody", (Exception,), {}))
        handler = handler_cls()
        handler.path = "/strata/models"
        handler.wfile = io.BytesIO()
        return handler

    def _decode_body(self, handler):
        return json.loads(handler.wfile.getvalue().decode("utf-8"))

    def test_get_models_includes_desktop_accent_outside_lock(self):
        """desktop_accent read happens after snapshot lock is released."""
        events = []
        lock = threading.Lock()
        baseline = {"models": [], "state": "ready", "current": "qwen4_q4_k_s", "generation": 0,
                    "phase": "idle", "target": None, "error": None, "busy": False,
                    "active_requests": 0, "loaded": True, "current_name": "x"}

        class FakeController:
            def snapshot(self):
                events.append("snapshot_enter")
                with lock:
                    events.append("snapshot_exit")
                return dict(baseline)

        accent_data = {"version": 1, "native": "purple", "color": "#9141ac", "light": "#b076c3"}
        accent_dir = Path(self.temporary.name) / "ringo-appearance-apply"
        accent_dir.mkdir()
        (accent_dir / "accent.json").write_text(json.dumps(accent_data), encoding="utf-8")

        real_reader = switching.read_desktop_accent

        def patched_reader():
            # Assert lock is free when reader is called
            acquired = lock.acquire(blocking=False)
            self.assertTrue(acquired, "lock must be released before accent read")
            lock.release()
            events.append("accent_read_start")
            return real_reader()

        handler = self._make_handler(FakeController())
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": self.temporary.name}), \
             mock.patch.object(switching, "read_desktop_accent", side_effect=patched_reader):
            handler.do_GET()

        body = self._decode_body(handler)
        self.assertEqual(handler.status, 200)
        self.assertEqual(body["desktop_accent"], accent_data)
        self.assertEqual(events, ["snapshot_enter", "snapshot_exit", "accent_read_start"])
        # Baseline unchanged
        self.assertEqual(body["state"], "ready")
        self.assertEqual(body["current"], "qwen4_q4_k_s")
        self.assertEqual({k: v for k, v in body.items() if k != "desktop_accent"}, baseline)
        self.assertNotIn("desktop_accent", baseline)

    def test_get_models_accent_none_when_file_missing(self):
        baseline = {"models": [], "state": "ready", "current": "qwen4_q4_k_s", "generation": 0,
                    "phase": "idle", "target": None, "error": None, "busy": False,
                    "active_requests": 0, "loaded": True, "current_name": "x"}

        class FakeController:
            def snapshot(self):
                return dict(baseline)

        handler = self._make_handler(FakeController())
        with mock.patch.dict(os.environ, {"XDG_STATE_HOME": "/nonexistent/path/xyz"}):
            handler.do_GET()

        body = self._decode_body(handler)
        self.assertEqual(handler.status, 200)
        self.assertIsNone(body["desktop_accent"])
        self.assertEqual(body["state"], "ready")


if __name__ == "__main__":
    unittest.main()
