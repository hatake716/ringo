"""Model visibility changes persist without changing the running model."""

import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
from pathlib import Path
import stat
import threading
import unittest
from unittest import mock


spec = importlib.util.spec_from_file_location(
    "visibility_fixture", Path(__file__).with_name("test-model-switching.py"))
fixtures = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixtures)
switching = fixtures.switching


class VisibilityFixture(unittest.TestCase):
    def setUp(self):
        self.fixture = fixtures.Lifecycle()
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.controller = self.fixture.controller
        self.path = self.controller.selected.with_name("model-visibility.json")

    def visible(self, controller=None):
        return {model["id"]: model["visible"]
                for model in (controller or self.controller).snapshot()["models"]}

    def fresh_controller(self):
        return switching.ModelController(
            self.fixture.svc, {}, source=self.fixture.root,
            selected=self.controller.selected, validator=self.fixture.validate,
            builder=self.fixture.build)


class Visibility(VisibilityFixture):
    def test_initial_catalog_shows_every_model_without_writing_preferences(self):
        self.assertEqual(self.visible(), dict.fromkeys(switching.MODELS, True))
        self.assertFalse(self.path.exists())

    def test_hiding_current_model_preserves_selection_engine_and_generation(self):
        self.controller.current = switching.QWEN4_Q4_K_S
        self.controller.selected.write_text('{"model":"qwen4_q4_k_s"}\n')
        selected_before = self.controller.selected.read_bytes()
        snapshot_before = self.controller.snapshot()
        engine = self.fixture.svc.engine
        self.controller.set_visibility("qwen4_q4_k_s", False)
        after = self.controller.snapshot()
        self.assertFalse(self.visible()["qwen4_q4_k_s"])
        self.assertEqual({k: v for k, v in after.items() if k != "models"},
                         {k: v for k, v in snapshot_before.items() if k != "models"})
        self.assertIs(self.fixture.svc.engine, engine)
        self.assertTrue(self.fixture.svc.loaded())
        self.assertEqual(self.fixture.events, [])
        self.assertIsNone(self.controller.worker)
        self.assertEqual(self.controller.selected.read_bytes(), selected_before)

    def test_saved_hidden_models_survive_controller_restart_and_can_be_restored(self):
        self.controller.set_visibility("qwen4_q4_k_s", False)
        saved = json.loads(self.path.read_text())
        self.assertEqual(saved["version"], 1)
        self.assertEqual(set(saved["hidden"]), {"qwen4_q4_k_s"})
        self.assertEqual(stat.S_IMODE(self.path.stat().st_mode), 0o600)
        restarted = self.fresh_controller()
        self.assertEqual(self.visible(restarted), self.visible())
        restarted.set_visibility("qwen4_q4_k_s", True)
        self.assertTrue(self.visible(restarted)["qwen4_q4_k_s"])
        self.assertEqual(json.loads(self.path.read_text())["hidden"], [])
        self.assertEqual(self.visible(self.fresh_controller()), self.visible(restarted))

    def test_all_models_can_be_hidden_during_inference_without_blocking_it(self):
        self.controller.current = switching.QWEN4_Q4_K_S
        with self.controller.admission(inference=True):
            for model in switching.MODELS:
                self.controller.set_visibility(model, False)
            snapshot = self.controller.snapshot()
            self.assertTrue(all(not model["visible"] for model in snapshot["models"]))
            self.assertEqual(snapshot["active_inferences"], 1)
            self.assertEqual(snapshot["current"], "qwen4_q4_k_s")
            self.assertEqual(snapshot["generation"], 0)
            self.assertEqual(snapshot["state"], "ready")
            self.assertTrue(snapshot["loaded"])
        self.assertEqual(self.controller.active_inferences, 0)
        self.assertEqual(self.fixture.events, [])

    def test_invalid_model_or_visibility_values_never_write(self):
        for model, visible in (("unknown", False), ("iq3_s", False), (None, False), (["qwen4_q4_k_s"], False),
                               ("qwen4_q4_k_s", 0), ("qwen4_q4_k_s", 1), ("qwen4_q4_k_s", "false"),
                               ("qwen4_q4_k_s", None), ("qwen4_q4_k_s", [])):
            with self.subTest(model=model, visible=visible):
                with self.assertRaises(switching.SwitchError) as rejected:
                    self.controller.set_visibility(model, visible)
                self.assertEqual(rejected.exception.status, 400)
        self.assertFalse(self.path.exists())
        self.assertTrue(all(self.visible().values()))

    def test_atomic_replace_failure_preserves_file_and_visible_state(self):
        self.controller.set_visibility("qwen4_q4_k_s", False)
        before = self.path.read_bytes()
        with mock.patch.object(switching.os, "replace", side_effect=OSError("disk full")):
            with self.assertRaises(switching.SwitchError) as failed:
                self.controller.set_visibility("qwen4_q4_k_s", True)
        self.assertEqual(failed.exception.status, 500)
        self.assertEqual(self.path.read_bytes(), before)
        self.assertFalse(self.visible()["qwen4_q4_k_s"])
        self.assertEqual({p.name for p in self.path.parent.iterdir()}, {self.path.name})

    def test_malformed_saved_preferences_recover_to_all_models_visible(self):
        for raw in ('{', '[]', '{"version":2,"hidden":["qwen4_q4_k_s"]}',
                    '{"version":true,"hidden":["qwen4_q4_k_s"]}',
                    '{"version":1,"hidden":"qwen4_q4_k_s"}',
                    ' ' * (switching.MAX_BODY + 1)):
            with self.subTest(raw=raw):
                self.path.write_text(raw)
                self.assertTrue(all(self.visible(self.fresh_controller()).values()))
                self.assertEqual(self.path.read_text(), raw)

    def test_saved_unknown_models_do_not_hide_new_or_known_models_by_default(self):
        self.path.write_text(json.dumps({"version": 1, "hidden": ["retired-model", "qwen4_q4_k_s"]}))
        restarted = self.fresh_controller()
        self.assertFalse(self.visible(restarted)["qwen4_q4_k_s"])
        self.assertTrue(all(visible for model, visible in self.visible(restarted).items() if model != "qwen4_q4_k_s"))
        restarted.set_visibility("qwen4_q4_k_s", True)
        self.assertEqual(json.loads(self.path.read_text())["hidden"], [])

    def test_parallel_updates_preserve_each_models_preference(self):
        barrier = threading.Barrier(len(switching.MODELS))
        failures = []

        def hide(model):
            try:
                barrier.wait(3)
                self.controller.set_visibility(model, False)
            except Exception as error:
                failures.append(error)

        workers = [threading.Thread(target=hide, args=(model,)) for model in switching.MODELS]
        for worker in workers:
            worker.start()
        for worker in workers:
            worker.join(5)
            self.assertFalse(worker.is_alive())
        self.assertEqual(failures, [])
        self.assertEqual(set(json.loads(self.path.read_text())["hidden"]), set(switching.MODELS))
        self.assertTrue(all(not visible for visible in self.visible().values()))


class VisibilityHttp(VisibilityFixture):
    """Exercise the route with real HTTP framing and a real controller."""

    def setUp(self):
        super().setUp()

        class Base(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_):
                pass

            def _respond(self, status, payload):
                raw = json.dumps(payload).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.send_header("Connection", "close")
                self.close_connection = True
                self.end_headers()
                self.wfile.write(raw)

            def _authorized(self):
                if self.headers.get("Authorization") == "Bearer visibility-test":
                    return True
                self._respond(401, {"error": {"message": "unauthorized"}})
                return False

            def _foreign_origin(self):
                return self.headers.get("Origin") not in (None, "http://" + self.headers["Host"])

            def _own_page(self, _):
                if self._foreign_origin():
                    self._respond(403, {"error": {"message": "foreign origin"}})
                    return False
                if self.headers.get("Content-Type") != "application/json":
                    self._respond(415, {"error": {"message": "JSON required"}})
                    return False
                return True

            def _chunked(self):
                return False

            def do_GET(self):
                self._respond(404, {"upstream": True})

            def do_POST(self):
                self._respond(404, {"upstream": True})

        handler = switching.wrap_handler(Base, self.controller, type("BadBody", (Exception,), {}))
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.addCleanup(self.stop_server)

    def stop_server(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(2)

    def request(self, payload=None, headers=None, path="/strata/models/visibility", method="POST", raw=None):
        connection = http.client.HTTPConnection(*self.server.server_address, timeout=3)
        self.addCleanup(connection.close)
        request_headers = {"Authorization": "Bearer visibility-test", "Content-Type": "application/json",
                           **(headers or {})}
        body = raw if raw is not None else json.dumps(payload or {}).encode() if method == "POST" else None
        connection.request(method, path, body=body, headers=request_headers)
        response = connection.getresponse()
        status, result = response.status, json.loads(response.read())
        connection.close()
        return status, result

    def test_http_update_returns_full_catalog_and_get_reflects_saved_preference(self):
        code, payload = self.request({"model": "qwen4_q4_k_s", "visible": False})
        self.assertEqual(code, 200)
        self.assertEqual({model["id"] for model in payload["models"]}, set(switching.MODELS))
        self.assertFalse(next(model for model in payload["models"] if model["id"] == "qwen4_q4_k_s")["visible"])
        code, payload = self.request(path="/strata/models", method="GET")
        self.assertEqual(code, 200)
        self.assertFalse(next(model for model in payload["models"] if model["id"] == "qwen4_q4_k_s")["visible"])
        self.assertIsNone(payload["current"])
        self.assertTrue(payload["loaded"])

    def test_http_rejects_bad_schemas_without_changing_preferences(self):
        for payload in ({}, {"model": "qwen4_q4_k_s"}, {"visible": False},
                        {"model": "qwen4_q4_k_s", "visible": False, "path": "/tmp/elsewhere"},
                        {"model": "unknown", "visible": False},
                        {"model": "iq3_s", "visible": False},
                        {"model": "qwen4_q4_k_s", "visible": "false"},
                        {"model": "qwen4_q4_k_s", "visible": 0}):
            with self.subTest(payload=payload):
                self.assertEqual(self.request(payload)[0], 400)
        for raw in (b"[]", b"null", b"{"):
            with self.subTest(raw=raw):
                self.assertEqual(self.request(raw=raw)[0], 400)
        self.assertFalse(self.path.exists())
        self.assertTrue(all(self.visible().values()))

    def test_http_requires_authentication_same_origin_and_json(self):
        for headers, status in (({"Authorization": "wrong"}, 401),
                                ({"Origin": "https://foreign.example"}, 403),
                                ({"Content-Type": "text/plain"}, 415)):
            with self.subTest(headers=headers):
                self.assertEqual(self.request({"model": "qwen4_q4_k_s", "visible": False}, headers)[0], status)
        self.assertFalse(self.path.exists())

    def test_http_persistence_failure_is_reported_without_hiding_model(self):
        with mock.patch.object(switching.os, "replace", side_effect=OSError("disk full")):
            code, payload = self.request({"model": "qwen4_q4_k_s", "visible": False})
        self.assertEqual(code, 500)
        self.assertIn("error", payload)
        self.assertFalse(self.path.exists())
        self.assertTrue(self.visible()["qwen4_q4_k_s"])


if __name__ == "__main__":
    unittest.main()
