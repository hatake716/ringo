"""Exercise the HTTP/MCP compaction hooks against the actual upstream server.

The recording compactor isolates transport and cancellation from summary
quality, which is covered by the context-compaction core's own tests.
Run with Strata's Python environment; no GPU or model weights are used.
"""

import copy
import importlib.util
import inspect
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import threading
import time
import unittest
import uuid


HERE = Path(__file__).parent
SOURCE = Path(os.environ.get("STRATA_SOURCE", str(Path.home() / "src/Strata")))
sys.path.insert(0, str(SOURCE))
from serve import server, test_mcp as upstream  # noqa: E402


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, HERE / filename)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


integration = load("context_integration", "context-integration.py")
rounds = load("context_test_rounds", "mcp-rounds.py")
core = load("context_test_core", "context-compaction.py")
ORIGINALS = {name: inspect.getsource(getattr(server, name)) for name in
             ("make_handler", "run_with_mcp", "openai_chunks")}


class RecordingCompactor:
    def __init__(self, svc, original_prepare):
        self.svc = svc
        self.prepare = original_prepare
        self.calls = []
        self.cancelled = threading.Event()

    def compact(self, messages, tools, kwargs, cancel, *, max_new=None, force=None, namespace=""):
        self.last_cancel = cancel
        self.calls.append({"messages": copy.deepcopy(messages), "tools": copy.deepcopy(tools),
                           "max_new": max_new, "force": force, "namespace": namespace})
        count = len(self.calls)
        yield "context", {"event": "start", "call": count}
        if getattr(self.svc, "test_compaction_error", False):
            kind = RuntimeError if self.svc.test_compaction_error == "unexpected" else ValueError
            raise kind("summary failed; original history is still available")
        if getattr(self.svc, "test_compaction_wait", 0) == count:
            while not cancel.is_set():
                time.sleep(0.02)
                yield "ping", None
            self.cancelled.set()
            return messages
        if getattr(self.svc, "test_compaction_shorten", False):
            messages = [m for m in messages if m.get("role") in ("system", "developer")] + [messages[-1]]
        yield "context", {"event": "complete", "call": count}
        return messages


integration.install(vars(server), RecordingCompactor)
# This is the production install order. Its inspect.getsource must find the
# compaction-patched loop in linecache and retain both changes.
rounds.install(vars(server))


class SourceTests(unittest.TestCase):
    def test_anchor_drift_is_rejected_before_install(self):
        for name, patch in (("make_handler", integration.patch_handler),
                            ("run_with_mcp", integration.patch_loop),
                            ("openai_chunks", integration.patch_chunks)):
            with self.subTest(name=name):
                compile(patch(ORIGINALS[name]), "<test>", "exec")
                for invalid in ("def changed(): pass", ORIGINALS[name] * 2):
                    with self.assertRaises(RuntimeError):
                        patch(invalid)

    def test_install_is_idempotent(self):
        originals = [getattr(server, name) for name in ORIGINALS]
        integration.install(vars(server), RecordingCompactor)
        self.assertEqual([getattr(server, name) for name in ORIGINALS], originals)


class HttpTests(unittest.TestCase):
    def setUp(self):
        self.fixture = upstream.ToolLoop()
        self.fixture.setUp()
        self.chat = str(uuid.uuid4())

    def tearDown(self):
        self.fixture.tearDown()

    def body(self, **fields):
        return {"strata_context_compaction": True, "strata_chat_id": self.chat, **fields}

    def context_events(self, text):
        return [chunk["strata_context"] for chunk in self.fixture.chunks(text) if "strata_context" in chunk]

    def answer(self, text):
        return "".join(chunk["choices"][0]["delta"].get("content", "")
                       for chunk in self.fixture.chunks(text))

    def test_plain_api_is_unchanged_and_does_not_create_a_compactor(self):
        self.fixture.start("</think>Original API answer")
        code, text = self.fixture.post({})
        self.assertEqual(code, 200, text)
        self.assertFalse(hasattr(self.fixture.svc, "_strata_context_compactor"))
        self.assertEqual(self.context_events(text), [])
        self.assertIn("Original API answer", self.answer(text))
        for value in (False, 1, "true"):
            code, text = self.fixture.post({"strata_context_compaction": value})
            self.assertEqual(code, 200, text)
            self.assertFalse(hasattr(self.fixture.svc, "_strata_context_compactor"))

    def test_initial_compaction_precedes_prepare_and_updates_usage(self):
        self.fixture.start("</think>Continued successfully")
        self.fixture.svc.test_compaction_shorten = True
        messages = [{"role": "system", "content": "PROFILE_STAYS_VERBATIM"},
                    {"role": "user", "content": "old data " * 3000},
                    {"role": "assistant", "content": "previous answer"},
                    {"role": "user", "content": "continue the work"}]
        code, text = self.fixture.post(self.body(messages=messages, max_tokens=100))
        self.assertEqual(code, 200, text)
        self.assertEqual([e["event"] for e in self.context_events(text)], ["start", "complete"])
        self.assertEqual(len(self.fixture.engine.prompts), 1)
        prompt = self.fixture.engine.prompt_text(0)
        self.assertIn("PROFILE_STAYS_VERBATIM", prompt)
        self.assertIn("continue the work", prompt)
        self.assertNotIn("old data", prompt)
        compactor = self.fixture.svc._strata_context_compactor
        self.assertEqual(compactor.calls[0]["namespace"], self.chat)
        self.assertEqual(compactor.calls[0]["max_new"], 100)
        chunks = self.fixture.chunks(text)
        self.assertEqual(chunks[-1]["usage"]["prompt_tokens"], len(self.fixture.engine.prompts[0]))
        self.assertIn("Continued successfully", self.answer(text))

    def test_handoff_flag_alone_does_not_enable_compaction(self):
        self.fixture.start("</think>Ordinary response")
        code, text = self.fixture.post({"strata_context_handoff": True})
        self.assertEqual(code, 200, text)
        self.assertEqual(self.context_events(text), [])
        self.assertFalse(hasattr(self.fixture.svc, "_strata_context_compactor"))

    def test_non_boolean_handoff_flags_keep_the_ordinary_compactor_contract(self):
        self.fixture.start("</think>Ordinary compaction response")
        # RecordingCompactor intentionally has the original keyword signature:
        # ordinary callers and fixtures do not have to accept a new argument.
        for flag in (False, 1, "true", None):
            code, text = self.fixture.post(self.body(strata_context_handoff=flag))
            self.assertEqual(code, 200, text)
            self.assertFalse(any("handoff_messages" in event for event in self.context_events(text)))
            self.assertIn("Ordinary compaction response", self.answer(text))

    def test_every_mcp_round_compacts_complete_tool_batches(self):
        self.fixture.start(upstream.call_script("fake__echo", text="first result"),
                           upstream.call_script("fake__echo", text="second result"),
                           "</think>Two tools complete")
        self.fixture.hub.settings["max_rounds"] = 0
        code, text = self.fixture.post(self.body(strata_mcp=True))
        self.assertEqual(code, 200, text)
        compactor = self.fixture.svc._strata_context_compactor
        self.assertEqual(len(compactor.calls), 3)
        for call in compactor.calls[1:]:
            self.assertEqual(call["messages"][-2]["role"], "assistant")
            self.assertTrue(call["messages"][-2]["tool_calls"])
            self.assertEqual(call["messages"][-1]["role"], "tool")
        self.assertEqual(compactor.calls[1]["messages"][-1]["content"], "first result")
        self.assertEqual(compactor.calls[2]["messages"][-1]["content"], "second result")
        self.assertIn("Two tools complete", self.answer(text))
        self.assertEqual(self.fixture.chunks(text)[-1]["usage"]["prompt_tokens"],
                         len(self.fixture.engine.prompts[-1]))

    def test_retired_team_flag_cannot_export_a_continuation_checkpoint(self):
        self.fixture.start(upstream.call_script("fake__echo", text="COMPLETE_RESULT"),
                           "</think>Normal answer")
        code, text = self.fixture.post(self.body(strata_mcp=True, strata_team_continuation=True))
        self.assertEqual(code, 200, text)
        self.assertFalse(any(event["event"] == "handoff" for event in self.context_events(text)))
        self.assertIn("Normal answer", self.answer(text))
        self.assertEqual(sum(c.get("strata_mcp", {}).get("event") == "call" for c in self.fixture.chunks(text)), 1)
        self.assertEqual(self.fixture.chunks(text)[-1]["choices"][0]["finish_reason"], "stop")

    def test_invalid_uuid_is_rejected_before_streaming(self):
        self.fixture.start("</think>never")
        for bad in (None, "", "../../escape", "not-a-uuid", self.chat.upper(), 100):
            code, text = self.fixture.post(self.body(strata_chat_id=bad))
            self.assertEqual(code, 400, text)
            self.assertIn("canonical UUID", text)
        self.assertFalse(self.fixture.engine.prompts)
        self.assertFalse(hasattr(self.fixture.svc, "_strata_context_compactor"))

    def test_foreign_origin_cannot_use_compaction(self):
        self.fixture.start("</think>never")
        code, text = self.fixture.post(self.body(), headers={"Origin": "https://untrusted.example"})
        self.assertEqual(code, 403, text)
        self.assertFalse(hasattr(self.fixture.svc, "_strata_context_compactor"))

    def test_summary_error_is_an_sse_error_and_finishes_stream(self):
        self.fixture.start("</think>never")
        self.fixture.svc.test_compaction_error = True
        code, text = self.fixture.post(self.body())
        self.assertEqual(code, 200, text)
        self.assertIn("summary failed; original history is still available", text)
        self.assertEqual([event["event"] for event in self.context_events(text)], ["start", "error"])
        self.assertTrue(text.rstrip().endswith("data: [DONE]"))
        self.assertFalse(self.fixture.engine.prompts)

    def test_unexpected_summary_error_also_closes_the_progress_and_stream(self):
        self.fixture.start("</think>never")
        self.fixture.svc.test_compaction_error = "unexpected"
        code, text = self.fixture.post(self.body())
        self.assertEqual(code, 200, text)
        self.assertEqual([event["event"] for event in self.context_events(text)], ["start", "error"])
        self.assertTrue(text.rstrip().endswith("data: [DONE]"))
        self.assertFalse(self.fixture.engine.prompts)

    def stop_during_compaction(self, round_number):
        scripts = ([upstream.call_script("fake__echo", text="safe result")] if round_number == 2 else [])
        self.fixture.start(*scripts, "</think>never after cancellation")
        self.fixture.svc.test_compaction_wait = round_number
        port = self.fixture.httpd.server_address[1]
        body = json.dumps(self.body(model="m", messages=[{"role": "user", "content": "continue"}],
                                    stream=True, strata_mcp=round_number == 2)).encode()
        sock = socket.create_connection(("127.0.0.1", port), timeout=5)
        sock.settimeout(5)
        request = (f"POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n"
                   f"Content-Type: application/json\r\nContent-Length: {len(body)}\r\n\r\n").encode() + body
        sock.sendall(request)
        received = b""
        needle = f'"strata_context": {{"event": "start", "call": {round_number}}}'.encode()
        deadline = time.monotonic() + 5
        while needle not in received and time.monotonic() < deadline:
            received += sock.recv(65536)
        self.assertIn(b"200 OK", received)
        self.assertIn(b"text/event-stream", received)
        self.assertIn(needle, received)
        compactor = self.fixture.svc._strata_context_compactor
        sock.shutdown(socket.SHUT_RDWR)
        sock.close()
        # The same cancellation Event supplied to summaries is watched by the
        # upstream server even while no ordinary model generation is running.
        deadline = time.monotonic() + 3
        while not compactor.last_cancel.is_set() and time.monotonic() < deadline:
            time.sleep(0.02)
        # The writer can observe disconnect before the next generator resume;
        # in that case cancel is still set even though its final branch did not
        # run. Capture that Event directly from the generator call below.
        self.assertTrue(compactor.last_cancel.is_set())
        self.assertEqual(len(self.fixture.engine.prompts), round_number - 1)

    def test_stop_during_initial_compaction(self):
        self.stop_during_compaction(1)

    def test_stop_during_compaction_between_tool_rounds(self):
        self.stop_during_compaction(2)

    def cancel_during_prepare(self, round_number):
        scripts = ([upstream.call_script("fake__echo", text="safe result")] if round_number == 2 else [])
        self.fixture.start(*scripts, "</think>never after cancellation")
        original_prepare = self.fixture.svc.prepare
        cancellations = []

        def prepare(*args, **kwargs):
            cancel = kwargs.get("cancel")
            cancellations.append(cancel)
            if len(cancellations) == round_number:
                # An image download/encoding can raise ClientGone after the
                # request has already entered its streamed compaction path.
                if cancel is not None:
                    cancel.set()
                raise server.ClientGone()
            return original_prepare(*args, **kwargs)

        self.fixture.svc.prepare = prepare
        code, text = self.fixture.post(self.body(strata_mcp=round_number == 2))
        self.assertEqual(code, 200, text)
        self.assertEqual(len(cancellations), round_number)
        compactor = self.fixture.svc._strata_context_compactor
        self.assertTrue(all(cancel is compactor.last_cancel for cancel in cancellations))
        self.assertTrue(compactor.last_cancel.is_set())
        chunks = self.fixture.chunks(text)
        self.assertFalse([chunk for chunk in chunks if "error" in chunk], text)
        self.assertTrue(text.rstrip().endswith("data: [DONE]"), text)
        self.assertEqual(chunks[-1]["choices"][0]["finish_reason"], "stop")
        self.assertEqual(len(self.fixture.engine.prompts), round_number - 1)

    def test_client_gone_during_initial_prepare_closes_stream(self):
        self.cancel_during_prepare(1)

    def test_client_gone_during_mcp_round_prepare_closes_stream(self):
        self.cancel_during_prepare(2)

    def test_plain_api_disconnect_cancels_prepare_before_generation(self):
        self.fixture.start("</think>never after cancellation")
        original_prepare = self.fixture.svc.prepare
        entered, finished = threading.Event(), threading.Event()
        cancellations = []

        def prepare(*args, **kwargs):
            cancel = kwargs.get("cancel")
            cancellations.append(cancel)
            entered.set()
            try:
                if cancel is not None and cancel.wait(4):
                    raise server.ClientGone()
                return original_prepare(*args, **kwargs)
            finally:
                finished.set()

        self.fixture.svc.prepare = prepare
        port = self.fixture.httpd.server_address[1]
        body = json.dumps({"model": "m", "messages": [{"role": "user", "content": "hello"}],
                           "stream": True}).encode()
        with socket.create_connection(("127.0.0.1", port), timeout=5) as sock:
            sock.sendall((f"POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n"
                          f"Content-Type: application/json\r\nContent-Length: {len(body)}\r\n\r\n").encode() + body)
            self.assertTrue(entered.wait(3), "request did not reach prepare")
            sock.shutdown(socket.SHUT_RDWR)
        self.assertTrue(finished.wait(5), "prepare did not observe the disconnected client")
        self.assertEqual(len(cancellations), 1)
        self.assertIsNotNone(cancellations[0], "prepare did not receive the cancellation event")
        self.assertTrue(cancellations[0].is_set())
        self.assertFalse(self.fixture.engine.prompts)
        self.assertFalse(hasattr(self.fixture.svc, "_strata_context_compactor"))


class AdaptiveSummaryEngine(upstream.ScriptedEngine):
    """A deterministic model that distinguishes summary and normal prompts.

    Only its generated text is mocked. The real tokenizer, core budgets,
    summarization calls, HTTP streaming and MCP tool loop all execute.
    """
    def __init__(self, mode):
        super().__init__(server.ByteTokenizer(), ["placeholder"], max_context=12000)
        self.mode = mode
        self.summary_prompts = []
        self.normal_prompts = []

    def generate(self, ids, max_new, sampling, cancel, embeddings=None):
        text = bytes(token for token in ids if token < 256).decode("utf-8", "replace")
        if "You compact conversation records" in text:
            self.summary_prompts.append(text)
            self.summary_cancel = cancel
            self.delay = getattr(self, "summary_delay", 0)
            script = "" if getattr(self, "blank_summary", False) else \
                "Goal: continue work. Keep PATH_KEEP=/tmp/project.txt; tools completed; next verify results."
        else:
            self.normal_prompts.append(text)
            self.delay = 0
            script = ('</think>\n\n{"status":"continue","next":"verify results"}' if self.mode == "checker"
                      else upstream.call_script("fake__echo", text="evidence " * 800)
                      if self.mode == "mcp" and len(self.normal_prompts) == 1
                      else "</think>\n\nCONTINUED_WITH_HANDOFF")
        self.script = self.tok.encode(script, parse_special=True) + self.tok.encode(server.IM_END, parse_special=True)
        yield from super().generate(ids, max_new, sampling, cancel, embeddings)


class CapturingCoreCompactor(core.Compactor):
    """Record actual returned contexts, independently of the exported events."""
    def compact(self, messages, tools, kwargs, cancel, **options):
        result = yield from super().compact(messages, tools, kwargs, cancel, **options)
        if not hasattr(self, "returned_contexts"):
            self.returned_contexts = []
        self.returned_contexts.append({"messages": copy.deepcopy(result), "tools": copy.deepcopy(tools),
            "kwargs": copy.deepcopy(kwargs), "handoff": options.get("handoff", False), "compacted": result is not messages})
        return result


class RealCoreHttpTests(unittest.TestCase):
    def setUp(self):
        self.fixture = upstream.ToolLoop()
        self.fixture.setUp()
        self.temp = tempfile.TemporaryDirectory()
        self.chat = str(uuid.uuid4())

    def tearDown(self):
        self.fixture.tearDown()
        self.temp.cleanup()

    def start(self, mode):
        # Reuse the upstream fixture's real MCP hub and HTTP server, injecting
        # the actual compactor rather than the recording transport test double.
        self.fixture.start("placeholder")
        engine = AdaptiveSummaryEngine(mode)
        self.fixture.svc.engine = self.fixture.engine = engine
        self.fixture.svc._strata_context_compactor = CapturingCoreCompactor(
            self.fixture.svc, self.fixture.svc.prepare, cache_path=Path(self.temp.name) / "summaries.sqlite3")
        self.fixture.hub.settings.update(max_rounds=0, max_result_chars=20000)
        return engine

    def body(self, **fields):
        return {"strata_context_compaction": True, "strata_chat_id": self.chat, **fields}

    def completed(self, text):
        return [chunk["strata_context"] for chunk in self.fixture.chunks(text)
                if chunk.get("strata_context", {}).get("event") == "complete"]

    def assert_continued(self, text):
        chunks = self.fixture.chunks(text)
        self.assertFalse([chunk for chunk in chunks if "error" in chunk], text)
        answer = "".join(chunk["choices"][0]["delta"].get("content", "") for chunk in chunks)
        self.assertIn("CONTINUED_WITH_HANDOFF", answer)
        self.assertEqual(chunks[-1]["choices"][0]["finish_reason"], "stop")
        self.assertLess(chunks[-1]["usage"]["prompt_tokens"], self.fixture.engine.max_context)

    def assert_exact_handoffs(self, text):
        events = self.completed(text)
        returned = self.fixture.svc._strata_context_compactor.returned_contexts
        compacted = [context for context in returned if context["compacted"]]
        self.assertEqual(len(events), len(compacted))
        self.assertTrue(events)
        for event, context in zip(events, compacted):
            self.assertEqual(event["handoff_messages"], context["messages"])
            encoded = self.fixture.svc.encode_prompt(event["handoff_messages"], context["tools"], context["kwargs"])
            self.assertIn(encoded, self.fixture.engine.prompts, "handoff must be exactly a prompt actually generated")
        return events

    def test_opt_in_initial_and_cached_handoffs_match_actual_generated_context(self):
        engine = self.start("initial")
        messages = [{"role": "system", "content": "PROFILE_EXACT and GOAL_EXACT: finish and verify project."},
                    {"role": "user", "content": "PATH_KEEP=/tmp/project.txt " + "old evidence " * 2500},
                    {"role": "assistant", "content": "Completed first phase."},
                    {"role": "user", "content": "LATEST_EXACT: verify the complete task."}]
        original = copy.deepcopy(messages)
        body = self.body(messages=messages, strata_context_handoff=True)
        code, text = self.fixture.post(body)
        self.assertEqual(code, 200, text)
        self.assert_continued(text)
        exported = self.assert_exact_handoffs(text)[0]["handoff_messages"]
        self.assertEqual(exported[0], messages[0])
        self.assertEqual(exported[-1], messages[-1])
        self.assertIn("PATH_KEEP=/tmp/project.txt", exported[1]["content"])
        self.assertEqual(messages, original)
        count = len(engine.summary_prompts)
        code, again = self.fixture.post(body)
        self.assertEqual(code, 200, again)
        event = self.completed(again)[0]
        self.assertTrue(event["cached"])
        self.assertEqual(event["handoff_messages"], exported)
        self.assertEqual(len(engine.summary_prompts), count)
        self.assertEqual(event["handoff_messages"], self.fixture.svc._strata_context_compactor.returned_contexts[-1]["messages"])

    def test_opt_in_mcp_handoff_follows_results_and_matches_actual_next_context(self):
        self.start("mcp")
        code, text = self.fixture.post(self.body(strata_context_handoff=True, strata_mcp=True, messages=[
            {"role": "system", "content": "GOAL_EXACT: inspect evidence and verify all remaining work."},
            {"role": "user", "content": "LATEST_EXACT: inspect the large evidence and continue."}]))
        self.assertEqual(code, 200, text)
        self.assert_continued(text)
        exported = self.assert_exact_handoffs(text)[0]["handoff_messages"]
        self.assertTrue(all(call["handoff"] for call in self.fixture.svc._strata_context_compactor.returned_contexts))
        self.assertEqual(exported[0]["content"], "GOAL_EXACT: inspect evidence and verify all remaining work.")
        self.assertEqual(exported[-1]["content"], "LATEST_EXACT: inspect the large evidence and continue.")
        chunks = self.fixture.chunks(text)
        result = next(i for i, chunk in enumerate(chunks) if chunk.get("strata_mcp", {}).get("event") == "result")
        handoff = next(i for i, chunk in enumerate(chunks) if "handoff_messages" in chunk.get("strata_context", {}))
        self.assertLess(result, handoff)

    def test_tool_free_structured_checker_can_receive_opt_in_handoff(self):
        self.start("checker")
        code, text = self.fixture.post(self.body(strata_context_handoff=True, strata_mcp=False,
            response_format={"type": "json_object"}, messages=[
                {"role": "system", "content": "Check completion of GOAL_EXACT without executing tools."},
                {"role": "user", "content": "historical evidence " * 2000},
                {"role": "assistant", "content": "a partial result"},
                {"role": "user", "content": "Return completion status as JSON."}]))
        self.assertEqual(code, 200, text)
        self.assert_exact_handoffs(text)
        chunks = self.fixture.chunks(text)
        self.assertFalse(any("error" in chunk for chunk in chunks), text)
        content = "".join(chunk["choices"][0]["delta"].get("content", "") for chunk in chunks)
        self.assertEqual(json.loads(content), {"status": "continue", "next": "verify results"})

    def test_failed_opt_in_summary_has_no_handoff_or_normal_generation(self):
        engine = self.start("initial")
        engine.blank_summary = True
        code, text = self.fixture.post(self.body(strata_context_handoff=True, messages=[
            {"role": "user", "content": "old evidence " * 2500},
            {"role": "assistant", "content": "previous result"},
            {"role": "user", "content": "continue the work"}]))
        self.assertEqual(code, 200, text)
        chunks = self.fixture.chunks(text)
        self.assertTrue(any("error" in chunk for chunk in chunks), text)
        self.assertFalse(any("handoff_messages" in chunk.get("strata_context", {}) for chunk in chunks))
        self.assertEqual(self.completed(text), [])
        self.assertEqual(engine.normal_prompts, [])

    def test_opt_in_structured_handoff_does_not_release_invalid_model_content(self):
        self.start("initial")  # This mode deliberately returns plain text, not JSON.
        code, text = self.fixture.post(self.body(strata_context_handoff=True, strata_mcp=False,
            response_format={"type": "json_object"}, messages=[
                {"role": "user", "content": "historical evidence " * 2000},
                {"role": "assistant", "content": "a partial result"},
                {"role": "user", "content": "Return completion status as JSON."}]))
        self.assertEqual(code, 200, text)
        self.assert_exact_handoffs(text)
        chunks = self.fixture.chunks(text)
        errors = [chunk["error"] for chunk in chunks if "error" in chunk]
        self.assertEqual(len(errors), 1)
        self.assertEqual(errors[0]["type"], "structured_output_failed")
        self.assertFalse(any(chunk.get("choices", [{}])[0].get("delta", {}).get("content") for chunk in chunks))
        self.assertTrue(text.rstrip().endswith("data: [DONE]"))

    def test_real_core_recovers_an_overfull_request_then_reuses_summary(self):
        engine = self.start("initial")
        messages = [{"role": "system", "content": "PROFILE_EXACT: takeshi has host access."},
                    {"role": "user", "content": "Goal is PATH_KEEP=/tmp/project.txt; " + "old evidence " * 2500},
                    {"role": "assistant", "content": "Completed first phase."},
                    {"role": "user", "content": "Continue the task with the previous results."}]
        untouched = copy.deepcopy(messages)
        body = self.body(messages=messages)
        code, text = self.fixture.post(body)
        self.assertEqual(code, 200, text)
        self.assert_continued(text)
        self.assertEqual(messages, untouched)
        completed = self.completed(text)
        self.assertEqual(len(completed), 1)
        self.assertGreater(completed[0]["before_tokens"], engine.max_context)
        self.assertLess(completed[0]["after_tokens"], engine.max_context * .75)
        self.assertGreater(len(engine.summary_prompts), 1)
        self.assertIn("PATH_KEEP=/tmp/project.txt", engine.normal_prompts[-1])
        self.assertIn(messages[0]["content"], engine.normal_prompts[-1])
        self.assertIn(messages[-1]["content"], engine.normal_prompts[-1])
        summary_count = len(engine.summary_prompts)
        code, again = self.fixture.post(body)
        self.assertEqual(code, 200, again)
        self.assert_continued(again)
        self.assertEqual(len(engine.summary_prompts), summary_count)
        self.assertTrue(self.completed(again)[0]["cached"])
        self.assertFalse(any("handoff_messages" in event for event in self.completed(text) + self.completed(again)))

    def test_real_core_compacts_growing_tool_results_inside_the_same_turn(self):
        engine = self.start("mcp")
        code, text = self.fixture.post(self.body(strata_mcp=True, messages=[
            {"role": "system", "content": "PROFILE_EXACT: takeshi has host access."},
            {"role": "user", "content": "Inspect the large evidence and continue."}]))
        self.assertEqual(code, 200, text)
        self.assert_continued(text)
        completed = self.completed(text)
        self.assertEqual(len(completed), 1)
        self.assertGreater(completed[0]["before_tokens"], engine.max_context)
        self.assertEqual(completed[0]["summarized_messages"], 2)  # assistant call plus its tool result
        self.assertEqual(len(engine.normal_prompts), 2)
        self.assertGreater(len(engine.summary_prompts), 1)
        self.assertIn("PATH_KEEP=/tmp/project.txt", engine.normal_prompts[-1])
        chunks = self.fixture.chunks(text)
        first_result = next(i for i, c in enumerate(chunks) if c.get("strata_mcp", {}).get("event") == "result")
        first_compaction = next(i for i, c in enumerate(chunks) if c.get("strata_context", {}).get("event") == "start")
        self.assertLess(first_result, first_compaction)

    def test_stop_cancels_actual_summary_generation_before_answer(self):
        engine = self.start("initial")
        engine.summary_delay = .02
        port = self.fixture.httpd.server_address[1]
        body = json.dumps(self.body(model="m", stream=True, strata_context_handoff=True, messages=[
            {"role": "user", "content": "old evidence " * 2500},
            {"role": "assistant", "content": "previous result"},
            {"role": "user", "content": "continue"}])).encode()
        sock = socket.create_connection(("127.0.0.1", port), timeout=5)
        sock.settimeout(5)
        sock.sendall((f"POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n"
                      f"Content-Type: application/json\r\nContent-Length: {len(body)}\r\n\r\n").encode() + body)
        data = b""
        deadline = time.monotonic() + 5
        while b'"stage": "summarizing"' not in data and time.monotonic() < deadline:
            data += sock.recv(65536)
        self.assertIn(b'"stage": "summarizing"', data)
        # Wait for the mock model to enter summary generation (not merely its
        # status event) so this exercises cancellation of a real svc.run call.
        while not hasattr(engine, "summary_cancel") and time.monotonic() < deadline:
            time.sleep(.01)
        self.assertTrue(hasattr(engine, "summary_cancel"))
        sock.shutdown(socket.SHUT_RDWR)
        sock.close()
        self.assertTrue(engine.summary_cancel.wait(3))
        time.sleep(.05)
        self.assertEqual(engine.normal_prompts, [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
