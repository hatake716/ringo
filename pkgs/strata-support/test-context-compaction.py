"""Compaction budgets, retention, incremental caching and cancellation."""
import copy
import importlib.util
import os
from pathlib import Path
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import uuid

spec = importlib.util.spec_from_file_location("context_compaction", Path(__file__).with_name("context-compaction.py"))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class Service:
    def __init__(self, context=65536):
        self.engine = SimpleNamespace(max_context=context)
        self.model = "test-model"
        self.tok = SimpleNamespace(encode=lambda s, **kw: list(s))
        self.runs = []
        self.prepared = []
        self.cancel_summary = False
        self.blank_summary = False
        self.summary_finishes = []
        self.embeddings_dropped = 0

    def encode_prompt(self, messages, tools, kwargs):
        return list(module.canonical(messages) + module.canonical(tools))

    def prepare(self, messages, tools, kwargs, max_new=1, force=None):
        self.prepared.append(copy.deepcopy(messages))
        ids = self.encode_prompt(messages, tools, kwargs)
        if len(ids) + max_new + 8 > self.engine.max_context:
            raise ValueError(f"request exceeds the context window: prompt ({len(ids)} tokens) leaves no room")
        return ids, kwargs.get("enable_thinking", True), max_new

    def run(self, ids, thinking, tools, max_new, sampling, cancel):
        self.runs.append(self.prepared[-1])
        assert thinking is False and tools is None
        if self.cancel_summary:
            cancel.set()
        elif not self.blank_summary:
            yield "event", SimpleNamespace(kind="content", text="確認済み: /work/source.py を修正。テスト成功。次は配備。")
        finish = self.summary_finishes.pop(0) if self.summary_finishes else "stop"
        yield "done", {"finish": "cancel" if cancel.is_set() else finish, "completion_tokens": 100}

    def drop_embeddings(self):
        self.embeddings_dropped += 1


def consume(generator):
    events = []
    while True:
        try:
            events.append(next(generator))
        except StopIteration as result:
            return events, result.value


class Tests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.path = Path(self.temp.name) / "cache.sqlite3"
        self.svc = Service()
        self.compactor = module.Compactor(self.svc, self.svc.prepare, cache_path=self.path)
        self.chat = str(uuid.uuid4())
        self.cancel = threading.Event()

    def tearDown(self):
        self.temp.cleanup()

    def compact(self, messages, namespace=None, **options):
        return consume(self.compactor.compact(messages, [{"name": "read_file"}], {}, self.cancel,
                                             namespace=namespace or self.chat, **options))

    def conversation(self):
        return [{"role": "system", "content": "SYSTEM_PROFILE: OS and permissions stay verbatim"},
                {"role": "user", "content": "Original objective and permissions"},
                {"role": "assistant", "content": "OLD LOG " * 7000},
                {"role": "user", "content": "最新の依頼 /work/source.py を確認する"},
                {"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "read_file", "arguments": "{}"}}]},
                {"role": "tool", "content": "recent exact result"}]

    def test_small_request_unchanged(self):
        source = [{"role": "user", "content": "hello"}]
        events, result = self.compact(source)
        self.assertIs(result, source)
        self.assertEqual(events, [])
        self.assertEqual(self.svc.runs, [])

    def sized_conversation(self, token_count):
        source = [{"role": "system", "content": "SYSTEM_PROFILE unchanged"},
                  {"role": "user", "content": "original goal"},
                  {"role": "assistant", "content": ""},
                  {"role": "user", "content": "latest request"}]
        overhead = self.compactor.count(source, [{"name": "read_file"}], {})
        source[2]["content"] = "A" * (token_count - overhead)
        self.assertEqual(self.compactor.count(source, [{"name": "read_file"}], {}), token_count)
        return source

    def test_no_compaction_below_or_at_seventy_five_percent(self):
        for token_count in (49151, 49152):
            with self.subTest(token_count=token_count):
                source = self.sized_conversation(token_count)
                events, result = self.compact(source)
                self.assertIs(result, source)
                self.assertEqual(events, [])
                self.assertEqual(self.svc.runs, [])

    def test_compaction_immediately_above_seventy_five_percent_before_overflow(self):
        source = self.sized_conversation(49153)
        # This input fits the engine, proving compaction is proactive rather
        # than a fallback that runs only after upstream rejects the request.
        prepared = self.svc.prepare(source, [{"name": "read_file"}], {}, 1)
        self.assertEqual(len(prepared[0]), 49153)
        original = copy.deepcopy(source)
        events, result = self.compact(source)
        self.assertEqual(events[0][1]["before_tokens"], 49153)
        self.assertEqual(events[-1][1]["event"], "complete")
        self.assertLess(events[-1][1]["after_tokens"], int(65536 * .55))
        self.assertEqual(result[0], source[0])
        self.assertEqual(result[-1], source[-1])
        self.assertEqual(source, original)

    def test_already_overflow_summarized_preserves_system_latest_and_tools(self):
        source = self.conversation()
        source[2]["content"] *= 2
        original = copy.deepcopy(source)
        events, result = self.compact(source)
        self.assertEqual(source, original)
        self.assertEqual(result[0], source[0])
        self.assertEqual(result[-3:], source[-3:])
        self.assertLess(self.compactor.count(result, [{"name": "read_file"}], {}), 36045)
        self.assertGreater(len(self.svc.runs), 1)
        self.assertEqual(events[0][1]["event"], "start")
        self.assertEqual(events[-1][1]["event"], "complete")
        self.assertTrue(result[1]["content"].startswith(module.SUMMARY_HEADER))
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)

    def test_giant_latest_tool_batch_is_not_immutable(self):
        source = [{"role": "system", "content": "system"}, {"role": "user", "content": "latest user"},
                  {"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "read_file", "arguments": "{}"}}]},
                  {"role": "tool", "content": "XYZ" * 40000}]
        _, result = self.compact(source)
        self.assertEqual(result[0], source[0])
        self.assertEqual(result[-1], source[1])
        self.assertFalse(any(x.get("role") == "tool" for x in result))
        self.assertGreater(len(self.svc.runs), 2)

    def test_opt_in_handoff_is_exact_actual_context_and_does_not_alias_it(self):
        source = self.conversation()
        goal = {"role": "developer", "content": "GOAL_EXACT: finish implementation and verify all requested changes."}
        source.insert(1, goal)
        original = copy.deepcopy(source)
        events, result = self.compact(source, handoff=True)
        exported = [event["handoff_messages"] for kind, event in events if "handoff_messages" in (event or {})]
        self.assertEqual(len(exported), 1)
        self.assertEqual(events[-1][1]["event"], "complete")
        self.assertEqual(exported[0], result)
        self.assertEqual(exported[0][:2], source[:2])
        self.assertEqual(exported[0][-3:], source[-3:])
        self.assertEqual(source, original)
        exported[0][-1]["content"] = "transport consumer changed its private copy"
        self.assertEqual(result[-1]["content"], "recent exact result")
        self.assertEqual(source, original)

    def test_cached_summary_can_export_the_same_actual_context_without_generating(self):
        source = self.conversation()
        first_events, first = self.compact(source)
        self.assertNotIn("handoff_messages", first_events[-1][1])
        summary_runs = len(self.svc.runs)
        events, result = self.compact(source, handoff=True)
        self.assertTrue(events[-1][1]["cached"])
        self.assertEqual(events[-1][1]["handoff_messages"], result)
        self.assertEqual(result, first)
        self.assertEqual(len(self.svc.runs), summary_runs)

    def test_handoff_requires_literal_true_and_does_not_emit_without_compaction(self):
        source = self.conversation()
        for flag in (False, 1, "true", None):
            with self.subTest(flag=flag):
                events, _ = self.compact(source, handoff=flag)
                self.assertFalse(any("handoff_messages" in (event or {}) for kind, event in events))
        small = [{"role": "user", "content": "hello"}]
        events, result = self.compact(small, handoff=True)
        self.assertEqual(events, [])
        self.assertIs(result, small)

    def test_cancelled_or_failed_summary_never_exports_a_handoff(self):
        for failure in ("cancel_summary", "blank_summary"):
            with self.subTest(failure=failure):
                self.cancel.clear()
                self.svc.cancel_summary = failure == "cancel_summary"
                self.svc.blank_summary = failure == "blank_summary"
                source = self.conversation()
                original = copy.deepcopy(source)
                events = []
                generator = self.compactor.compact(source, None, {}, self.cancel,
                    namespace=str(uuid.uuid4()), handoff=True)
                if failure == "blank_summary":
                    with self.assertRaisesRegex(ValueError, "要約が返りません"):
                        events.extend(generator)
                else:
                    events, result = consume(generator)
                    self.assertIs(result, source)
                self.assertFalse(any("handoff_messages" in (event or {}) for kind, event in events))
                self.assertFalse(any(kind == "context" and event.get("event") == "complete" for kind, event in events))
                self.assertEqual(source, original)

    def test_cached_prefix_reused_and_extended(self):
        source = self.conversation()
        _, first = self.compact(source)
        count = len(self.svc.runs)
        events, second = self.compact(source)
        self.assertEqual(second, first)
        self.assertEqual(len(self.svc.runs), count)
        self.assertTrue(events[-1][1]["cached"])
        # Moving previous latest turn into historical records preserves the
        # cached older prefix, then summarizes only newly historical material.
        extended = source + [{"role": "assistant", "content": "NEW LOG " * 7000},
                             {"role": "user", "content": "new request"},
                             {"role": "assistant", "content": "recent answer"}]
        events, _ = self.compact(extended)
        self.assertTrue(events[-1][1]["cached"])
        self.assertIn("確認済み", self.svc.runs[count][1]["content"])
        self.assertNotIn("OLD LOG", self.svc.runs[count][1]["content"])
        module.delete_chat(self.chat, self.path)
        old_count = len(self.svc.runs)
        self.compact(source)
        self.assertGreater(len(self.svc.runs), old_count)

    def test_cache_isolated_per_chat_and_system(self):
        source = self.conversation()
        self.compact(source)
        count = len(self.svc.runs)
        self.compact(source, str(uuid.uuid4()))
        self.assertGreater(len(self.svc.runs), count)
        count = len(self.svc.runs)
        source[0]["content"] += " changed permissions"
        self.compact(source)
        self.assertGreater(len(self.svc.runs), count)

    def test_cancel_never_writes_partial_summary(self):
        self.svc.cancel_summary = True
        source = self.conversation()
        events, result = self.compact(source)
        self.assertIs(result, source)
        self.assertFalse(any(event.get("event") == "complete" for kind, event in events if kind == "context"))
        with self.compactor.cache._connect() as db:
            self.assertEqual(db.execute("SELECT COUNT(*) FROM summaries").fetchone()[0], 0)

    def test_latest_user_overflow_is_explicit(self):
        source = [{"role": "system", "content": "system"}, {"role": "assistant", "content": "old"},
                  {"role": "user", "content": "A" * 70000}]
        with self.assertRaisesRegex(ValueError, "最新のユーザー依頼"):
            self.compact(source)
        self.assertEqual(self.svc.runs, [])

    def test_blank_summary_fails_without_loss(self):
        self.svc.blank_summary = True
        source = self.conversation()
        original = copy.deepcopy(source)
        with self.assertRaisesRegex(ValueError, "要約が返りません"):
            self.compact(source)
        self.assertEqual(source, original)

    def test_incomplete_summary_retries_once_then_fails(self):
        self.svc.summary_finishes = ["length", "length"]
        with self.assertRaisesRegex(ValueError, "途中で終了"):
            self.compact(self.conversation())
        self.assertEqual(len(self.svc.runs), 2)
        with self.compactor.cache._connect() as db:
            self.assertEqual(db.execute("SELECT COUNT(*) FROM summaries").fetchone()[0], 0)

    def test_incomplete_summary_can_retry_successfully(self):
        self.svc.summary_finishes = ["length", "stop"]
        events, _ = self.compact(self.conversation())
        self.assertEqual(events[-1][1]["event"], "complete")
        self.assertIn("at most 350 tokens", self.svc.runs[1][0]["content"])

    def test_unavailable_cache_does_not_prevent_compaction(self):
        self.path.mkdir()
        events, result = self.compact(self.conversation())
        self.assertEqual(events[-1][1]["event"], "complete")
        self.assertLess(len(module.canonical(result)), 36000)

    def test_cache_symlink_target_is_not_touched(self):
        target = Path(self.temp.name) / "untouched"
        target.write_text("private unrelated data")
        target.chmod(0o640)
        self.path.symlink_to(target)
        events, _ = self.compact(self.conversation())
        self.assertEqual(events[-1][1]["event"], "complete")
        self.assertEqual(target.read_text(), "private unrelated data")
        self.assertEqual(target.stat().st_mode & 0o777, 0o640)

    def test_deleted_chat_cache_cannot_be_recreated_by_inflight_summary(self):
        other = str(uuid.uuid4())
        cache = self.compactor.cache
        cache.put(self.chat, "scope", "digest", 1, "chat summary")
        cache.put(other, "scope", "digest", 1, "other summary")
        cache.delete_namespace(self.chat)
        cache.put(self.chat, "scope", "new-digest", 1, "late completed summary")
        self.assertIsNone(cache.lookup(self.chat, "scope", ["digest", "new-digest"]))
        self.assertEqual(cache.lookup(other, "scope", ["digest"]), (1, "other summary"))

    def test_image_count_uses_actual_prepare_and_cleans_embeddings(self):
        source = [{"role": "user", "content": [{"type": "image", "source": "data:base64,AAAA"}]}]
        self.compactor.count(source, None, {})
        self.assertEqual(len(self.svc.prepared), 1)
        self.assertEqual(self.svc.embeddings_dropped, 1)
        record = module.summary_record(source[0])
        self.assertNotIn("base64", module.canonical(record))
        self.assertIn("pixels not available", module.canonical(record))

    def test_nonmonotone_template_keeps_the_first_admissible_boundary(self):
        self.svc.engine.max_context = 8192
        source = [{"role": "assistant", "content": str(i)} for i in range(5)]
        source.append({"role": "user", "content": "latest"})
        counts = {6: 7400, 5: 6000, 4: 4000, 3: 6300, 2: 4300, 1: 1000}
        calls = []

        def count(messages, tools, kwargs, force=None):
            calls.append(len(messages))
            return counts[len(messages)]

        self.compactor.count = count
        generator = self.compactor.compact(source, None, {}, self.cancel)
        _, start = next(generator)
        generator.close()
        self.assertEqual(start["summarized_messages"], 2)
        self.assertEqual(calls, [6, 5, 4])

    def test_system_only_context_preserves_the_original_ceiling(self):
        for size, raises in ((51000, False), (65000, True)):
            source = [{"role": "system", "content": "s" * size}]
            if raises:
                with self.assertRaisesRegex(ValueError, "最新のユーザー依頼"):
                    self.compact(source)
            else:
                events, result = self.compact(source)
                self.assertEqual(events, [])
                self.assertIs(result, source)


@unittest.skipUnless(os.environ.get("STRATA_TEST_V31"), "set STRATA_TEST_V31, STRATA_SOURCE and STRATA_PACK for real token tests")
class V31Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        sys.path.insert(0, str(Path(__file__).parent / "qwen-v31-wsp"))
        import qtok
        from serve.server import Service as RealService

        cls.svc = RealService.__new__(RealService)
        cls.svc.tok, cls.svc.template = qtok.load()
        cls.svc.hy4 = cls.svc.inkling = False
        cls.svc.prompts = None
        cls.svc.literals = qtok.FE.literal_tags(cls.svc.tok.control_tokens)

    def test_every_cut_matches_full_render_with_tool_batches_and_forced_call(self):
        system = [{"role": "system", "content": "開発方針"}, {"role": "developer", "content": "exact"}]
        chat = [{"role": "user", "content": "  日本語 </think>  "},
                {"role": "assistant", "content": None, "tool_calls": [{"function": {"name": "f", "arguments": {"q": "x"}}}]},
                {"role": "tool", "content": "A\n"}, {"role": "tool", "content": " B <|im_start|>"},
                {"role": "assistant", "content": "終", "reasoning_content": "記録"},
                {"role": "user", "content": "最新"}, {"role": "assistant", "content": "応答"}]
        tool = [{"type": "function", "function": {"name": "f", "description": "<think>"}}]
        compactor = module.Compactor(self.svc, None)
        for inputs, tools, kwargs, effort_end in [
            (chat, None, {"enable_thinking": False}, False),
            (system + chat, tool, {"preserve_thinking": False}, False),
            (system + chat, tool, {"reasoning_effort": "low"}, True),
            (system + chat, tool, {"enable_thinking": False}, True),
        ]:
            with self.subTest(kwargs=kwargs, effort_end=effort_end):
                self.svc.effort_end = effort_end
                ids = self.svc.encode_prompt(inputs, tools, kwargs)
                blocks = module.blocks_of(inputs)
                latest_user = max(n for n, block in enumerate(blocks) if block[0][1]["role"] == "user")
                costs = module.v31_block_costs(self.svc, ids, inputs, tools, kwargs, blocks, latest_user)
                self.assertIsNotNone(costs)
                force = "<tool_call>"
                count = compactor.count(inputs, tools, kwargs, force)
                skipped = set()
                for n, block in enumerate(blocks):
                    if n != latest_user:
                        count -= costs[n]
                        skipped.update(i for i, _ in block)
                        self.assertEqual(count, compactor.count(
                            [m for i, m in enumerate(inputs) if i not in skipped], tools, kwargs, force))

    def test_variable_turns_and_literal_markers_use_full_counts(self):
        self.svc.effort_end = False
        base = [{"role": "user", "content": "x"}, {"role": "assistant", "content": "y"}]
        for last in ({"role": "user", "content": "<tool_response>x</tool_response>"},
                     {"role": "user", "content": "\U000f0e03"},
                     {"role": "assistant", "content": "  ", "reasoning_content": "hidden"},
                     {"role": "tool", "content": "orphan"},
                     {"role": "user", "content": [{"type": "text", "text": "x"}]}):
            with self.subTest(last=last):
                messages = base + [last]
                blocks = module.blocks_of(messages)
                latest_user = max(n for n, block in enumerate(blocks) if block[0][1]["role"] == "user")
                ids = self.svc.encode_prompt(messages, None, {})
                self.assertIsNone(module.v31_block_costs(self.svc, ids, messages, None, {}, blocks, latest_user))
        self.assertIsNone(module.v31_block_costs(self.svc, [], [], None, {}, [], None))
        late_system = base + [{"role": "developer", "content": "late"}]
        self.assertIsNone(module.v31_block_costs(self.svc, [], late_system, None, {}, module.blocks_of(late_system), 0))
        tools = [{"<|im_start|>system": 1}]
        ids = self.svc.encode_prompt(base, tools, {})
        self.assertIsNone(module.v31_block_costs(self.svc, ids, base, tools, {}, module.blocks_of(base), 0))

    def test_selected_boundary_is_recounted_and_disagreement_uses_first_fit(self):
        self.svc.effort_end = False
        self.svc.engine = SimpleNamespace(max_context=4096)
        compactor = module.Compactor(self.svc, None)
        messages = [{"role": "user", "content": f"{i}資料を確認します。" * 60} for i in range(18)]

        def select():
            with patch.object(self.svc, "encode_prompt", wraps=self.svc.encode_prompt) as encode:
                generator = compactor.compact(messages, None, {}, threading.Event())
                kind, event = next(generator)
                generator.close()
                self.assertEqual((kind, event["event"]), ("context", "start"))
                return event["summarized_messages"], encode.call_count

        fast, calls = select()
        self.assertEqual(calls, 2)
        with patch.object(module, "v31_block_costs", return_value=None):
            slow, calls = select()
        self.assertEqual(fast, slow)
        self.assertGreater(calls, 2)
        with patch.object(module, "v31_block_costs", return_value=[100000] * len(messages)):
            recovered, calls = select()
        self.assertEqual(recovered, slow)
        self.assertGreater(calls, 2)


if __name__ == "__main__":
    unittest.main()
