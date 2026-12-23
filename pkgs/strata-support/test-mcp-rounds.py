"""Test the round-limit extension against Strata's actual HTTP/mock/MCP stack.

Run with Strata's Python environment. STRATA_SOURCE may override ~/src/Strata.
No GPU or model weights are needed; upstream's mock engine and fake stdio MCP
server exercise the production parser, loop, streaming and cancellation.
"""

import copy
import importlib.util
import inspect
import os
from pathlib import Path
import sys
import unittest


SPEC = importlib.util.spec_from_file_location("mcp_rounds", Path(__file__).with_name("mcp-rounds.py"))
rounds = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(rounds)
SOURCE = Path(os.environ.get("STRATA_SOURCE", str(Path.home() / "src/Strata")))
sys.path.insert(0, str(SOURCE))
from serve import mcp, server, test_mcp as upstream  # noqa: E402

ORIGINAL_SETTINGS = mcp.settings_from
ORIGINAL_LOOP_SOURCE = inspect.getsource(server.run_with_mcp)
rounds.install(vars(server))


class SettingsTests(unittest.TestCase):
    def test_explicit_integer_zero_is_unlimited_without_mutating_config(self):
        cfg = {"mcp": {"max_rounds": 0, "timeout_s": 30, "max_result_chars": 1234,
                       "start_timeout_s": 90}, "unrelated": {"keep": True}}
        before = copy.deepcopy(cfg)
        self.assertEqual(mcp.settings_from(cfg), {"max_rounds": 0, "timeout_s": 30.0,
            "max_result_chars": 1234, "start_timeout_s": 90.0})
        self.assertEqual(cfg, before)

    def test_positive_and_default_settings_keep_upstream_behavior(self):
        for cfg in ({}, {"mcp": {}}, {"mcp": {"max_rounds": 12}},
                    {"mcp": {"max_rounds": 2.0, "timeout_s": 0.1}}):
            self.assertEqual(mcp.settings_from(cfg), ORIGINAL_SETTINGS(cfg))

    def test_invalid_round_counts_and_other_invalid_settings_still_fail(self):
        for value in (-1, 0.0, False, True, "0", None, 1.5):
            with self.subTest(value=value), self.assertRaises(SystemExit):
                mcp.settings_from({"mcp": {"max_rounds": value}})
        for field, value in (("timeout_s", 0), ("start_timeout_s", -1), ("max_result_chars", 0)):
            with self.subTest(field=field), self.assertRaises(SystemExit):
                mcp.settings_from({"mcp": {"max_rounds": 0, field: value}})

    def test_only_one_guard_changes_and_upstream_drift_fails_closed(self):
        restored = rounds.patch_loop(ORIGINAL_LOOP_SOURCE)
        for old, new in rounds.ROUND_GUARDS:
            restored = restored.replace(new, old)
        self.assertEqual(restored, ORIGINAL_LOOP_SOURCE)
        for old, new in rounds.ROUND_GUARDS:
            sample = f"def loop():\n    {old}\n        finish()\n"
            self.assertEqual(rounds.patch_loop(sample), sample.replace(old, new))
        for source in ("def run_with_mcp(): pass", ORIGINAL_LOOP_SOURCE + ORIGINAL_LOOP_SOURCE):
            with self.assertRaises(RuntimeError):
                rounds.patch_loop(source)

    def test_install_is_idempotent(self):
        first_loop, first_settings = server.run_with_mcp, mcp.settings_from
        self.assertIs(rounds.install(vars(server)), first_loop)
        self.assertIs(mcp.settings_from, first_settings)


class HttpLoopTests(unittest.TestCase):
    def setUp(self):
        self.fixture = upstream.ToolLoop()
        self.fixture.setUp()
        self.fixture.hub.settings.update(mcp.settings_from({"mcp": {"max_rounds": 0}}))

    def tearDown(self):
        self.fixture.tearDown()

    def events(self, text):
        return [chunk["strata_mcp"] for chunk in self.fixture.chunks(text) if "strata_mcp" in chunk]

    def test_twenty_one_tool_rounds_finish_with_an_answer(self):
        calls = [upstream.call_script("fake__echo", text=f"round-{number}") for number in range(1, 22)]
        self.fixture.start(*calls, "</think>\n\nAll twenty-one rounds finished.")
        self.fixture.engine.max_context = 32768
        code, text = self.fixture.post({"strata_mcp": True})
        self.assertEqual(code, 200, text)
        events = self.events(text)
        executed = [event for event in events if event["event"] == "call"]
        results = [event for event in events if event["event"] == "result"]
        self.assertEqual([event["round"] for event in executed], list(range(1, 22)))
        self.assertEqual(len(results), 21)
        self.assertTrue(all(event["ok"] for event in results))
        self.assertFalse(any(event["event"] == "limit" for event in events))
        self.assertEqual(len(self.fixture.engine.prompts), 22)
        content = "".join(chunk["choices"][0]["delta"].get("content", "")
                          for chunk in self.fixture.chunks(text))
        self.assertTrue(content.endswith("All twenty-one rounds finished."), content)
        self.assertEqual(self.fixture.chunks(text)[-1]["choices"][0]["finish_reason"], "stop")

    def test_explicit_positive_limit_still_stops_at_two_rounds(self):
        self.fixture.hub.settings["max_rounds"] = 2
        self.fixture.test_max_rounds()

    def test_stop_cancels_a_running_tool_in_unlimited_mode(self):
        self.fixture.test_stop_during_a_tool()

    def test_tool_result_size_limit_is_preserved(self):
        self.fixture.test_truncated_for_the_model()

    def test_tool_deadline_is_preserved_and_model_receives_the_error(self):
        self.fixture.hub.settings["timeout_s"] = 0.1
        self.fixture.start(upstream.call_script("fake__sleep", seconds=3), "</think>\n\nThe tool timed out.")
        code, text = self.fixture.post({"strata_mcp": True})
        self.assertEqual(code, 200, text)
        results = [event for event in self.events(text) if event["event"] == "result"]
        self.assertEqual(len(results), 1)
        self.assertFalse(results[0]["ok"])
        self.assertIn("timed out", results[0]["text"])
        self.assertEqual(len(self.fixture.engine.prompts), 2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
