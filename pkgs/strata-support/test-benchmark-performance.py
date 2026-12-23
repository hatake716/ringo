"""HTTP accounting and evidence tests; no model, GPU or service changes."""
import contextlib
import importlib.util
import io
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import tempfile
import threading
import unittest


SPEC = importlib.util.spec_from_file_location("benchmark", Path(__file__).with_name("benchmark-performance.py"))
B = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(B)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        recent = {"prompt_tokens": 100, "prompt_total": 100, "output_tokens": 77,
                  "engine_generated": 78, "hit_rate": 0.42, "file_mb": 0.0}
        data = json.dumps({"totals": {"requests": len(self.server.bodies)},
                           "requests": [recent] if self.server.bodies else [],
                           "engine": {"version": "fake"}}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.bodies.append(body)
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(b": keep-alive\n\n")

        def chunk(delta, **extra):
            data = {"id": "fake", "choices": [{"delta": delta, "finish_reason": None}], **extra}
            self.wfile.write(b"data: " + json.dumps(data).encode() + b"\n\n")

        chunk({"role": "assistant", "content": ""})
        # Three fragments carry seventy-seven model tokens. Counting fragments
        # would drastically understate throughput, especially for Japanese text.
        for text in ("冷蔵庫", "の", "説明"):
            chunk({"content": text})
        usage = {"prompt_tokens": 100, "completion_tokens": 77,
                 "prompt_tokens_details": {"cached_tokens": 20}}
        if self.server.mode == "missing_usage":
            usage = None
        chunk({}, usage=usage, timings={"prompt_n": 80, "prompt_per_second": 500,
              "predicted_per_second": 42.5, "predicted_n": 77})
        if self.server.mode != "truncated":
            self.wfile.write(b"data: [DONE]\n\n")


class BenchmarkTests(unittest.TestCase):
    def setUp(self):
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.bodies, self.server.mode = [], "normal"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.endpoint = f"http://127.0.0.1:{self.server.server_port}"

    def test_authoritative_tokens_and_engine_rates_with_coalesced_fragments(self):
        body = B.make_body("fixed prompt", 256)
        before = B.snapshot(self.endpoint, "")
        result = B.stream_request(self.endpoint, body)
        B.attach_metrics(result, before, B.snapshot(self.endpoint, ""))
        self.assertTrue(result["ok"])
        self.assertEqual(result["generated_tokens"], 77)
        self.assertEqual(result["decode_tps"], 42.5)
        self.assertAlmostEqual(result["end_to_end_tps"] * result["elapsed_s"], 77)
        self.assertEqual(result["cached_tokens"], 20)
        self.assertEqual(result["content"], "冷蔵庫の説明")
        self.assertEqual(result["output_sha256"], B.digest_text("冷蔵庫の説明"))
        self.assertTrue(result["isolated_request_count"])
        self.assertEqual(result["engine_stats"]["hit_rate"], 0.42)

    def test_missing_usage_never_falls_back_to_fragment_count(self):
        self.server.mode = "missing_usage"
        result = B.stream_request(self.endpoint, B.make_body("fixed", 256))
        self.assertFalse(result["ok"])
        self.assertIsNone(result["generated_tokens"])
        self.assertIsNone(result["end_to_end_tps"])

    def test_incomplete_stream_is_not_success(self):
        self.server.mode = "truncated"
        result = B.stream_request(self.endpoint, B.make_body("fixed", 256))
        self.assertFalse(result["ok"])
        self.assertFalse(result["done_received"])

    def test_paired_cli_writes_every_result_and_reuses_exact_prompt(self):
        with tempfile.TemporaryDirectory() as directory, contextlib.redirect_stdout(io.StringIO()):
            path = Path(directory) / "results.json"
            exit_code = B.main(["--endpoint", self.endpoint + "/v1", "--output", str(path),
                               "--label", "test", "--cases", "prose", "--repeats", "2",
                               "--nonce", "fixed", "--tune-json", '{"pcie_frac":0.5,"aux_cpus":1}'])
            report = json.loads(path.read_text())
        self.assertEqual(exit_code, 0)
        self.assertEqual(len(report["results"]), 4)
        bodies = self.server.bodies
        self.assertEqual(bodies[0], bodies[1])
        self.assertEqual(bodies[2], bodies[3])
        self.assertNotEqual(bodies[0]["messages"], bodies[2]["messages"])
        self.assertEqual(bodies[0]["strata_tune"], {"pcie_frac": 0.5, "aux_cpus": 1})
        self.assertIs(bodies[0]["strata_system_profile"], False)
        self.assertIs(bodies[0]["strata_mcp"], False)
        self.assertEqual(report["summary"]["prose/fresh_prefix"]["generated_tokens"]["median"], 77)
        self.assertEqual(report["summary"]["prose/repeat_prefix"]["decode_tps"]["n"], 2)

    def test_concurrent_requests_do_not_misattributed_metrics(self):
        result = {"generated_tokens": 77, "prompt_tokens": 100}
        B.attach_metrics(result, {"totals": {"requests": 1}},
                         {"totals": {"requests": 3}, "requests": [{"output_tokens": 77, "prompt_tokens": 100}]})
        self.assertFalse(result["isolated_request_count"])
        self.assertNotIn("engine_stats", result)


class LogTests(unittest.TestCase):
    def test_reads_only_new_engine_log_evidence_and_parses_rates(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "engine.log"
            path.write_text("old log\n")
            offset = B.log_position(path)
            with path.open("a") as log:
                log.write("strata serve: prompt 100 tokens = 20 reused + 80 read in 160 ms (500.0 tok/s), "
                          "78 generated in 1835 ms (42.5 tok/s), drafts accepted 2 of 3, 0 checkpoints\n")
            result = B.read_log(path, offset)
            self.assertNotIn("old log", result["excerpt"])
            self.assertEqual(result["request_summaries"][0]["decode_tps"], 42.5)
            self.assertEqual(result["request_summaries"][0]["generated_tokens"], 78)
            path.write_text("")
            self.assertIn("error", B.read_log(path, offset))


if __name__ == "__main__":
    unittest.main()
