"""Browser history round-trips reasoning through the real JavaScript and template.

Run with Strata's Python environment and Node on PATH (or STRATA_TEST_NODE).
No model or GPU is loaded, and no production conversation is read or written.
"""

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest


HERE = Path(__file__).parent
SOURCE = Path(os.environ.get("STRATA_SOURCE", str(Path.home() / "src/Strata")))
sys.path.insert(0, str(SOURCE))
from serve.frontend import ChatTemplate, openai_to_messages  # noqa: E402

spec = importlib.util.spec_from_file_location("reasoning_web_launcher", HERE / "web-launch.py")
launcher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(launcher)
launcher.ASSETS = HERE

RUN_JS = r"""
const vm = require('node:vm');
const input = JSON.parse(require('node:fs').readFileSync(0, 'utf8'));
const start = input.source.indexOf('function assistantMessages(m) {');
const end = input.source.indexOf('\nfunction setBusy(on) {', start);
if (start < 0 || end < 0) throw new Error('upstream assistant history function changed');
const context = {canReplayQwen4Reply: () => false};
vm.createContext(context);
vm.runInContext(input.source.slice(start, end), context);
const original = JSON.stringify(input.message);
const messages = context.assistantMessages(input.message);
if (JSON.stringify(input.message) !== original) throw new Error('stored conversation was mutated');
process.stdout.write(JSON.stringify(messages));
"""


class Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.original = (SOURCE / "serve/web/app.js").read_text()
        cls.patched = launcher.web_assets(SOURCE)["/web/app.js"][1].decode()
        cls.template = ChatTemplate(SOURCE / "serve/chat_template.jinja")

    def messages(self, message, patched=True):
        result = subprocess.run([os.environ.get("STRATA_TEST_NODE", "node"), "-e", RUN_JS],
            input=json.dumps({"source": self.patched if patched else self.original, "message": message}),
            text=True, capture_output=True, check=True)
        return json.loads(result.stdout)

    def without_reasoning(self, messages):
        return [{k: v for k, v in m.items() if k != "reasoning_content"} for m in messages]

    def tool_message(self):
        first, second, final = "Inspect input.", "Check both results.", "Explain the verified result."
        text1, text2, text3 = "Reading files.", "Running the test.", "The test passed."
        reasoning = first + "\n\n" + second + "\n\n" + final
        return {"text": text1 + "\n\n" + text2 + "\n\n" + text3, "reasoning": reasoning,
                "tools": [
                    {"id": "one", "name": "read", "arguments": {"path": "a"}, "result": "source a",
                     "round": 1, "state": "done", "at": len(text1), "rat": len(first)},
                    {"id": "two", "name": "read", "arguments": {"path": "b"}, "result": "source b",
                     "round": 1, "state": "done", "at": len(text1), "rat": len(first)},
                    {"id": "three", "name": "test", "arguments": {}, "result": "passed",
                     "round": 2, "state": "done", "at": len(text1 + "\n\n" + text2),
                     "rat": len(first + "\n\n" + second)},
                ]}

    def test_normal_answer_keeps_reasoning_and_visible_text(self):
        message = {"text": "The result is 42.", "reasoning": "Verify the arithmetic."}
        self.assertEqual(self.messages(message), [{"role": "assistant", "content": message["text"],
                                                  "reasoning_content": message["reasoning"]}])
        self.assertEqual(self.without_reasoning(self.messages(message)), self.messages(message, False))

    def test_no_reasoning_and_reasoning_only_retain_existing_behavior(self):
        for message in ({"text": "hello"}, {"text": "", "reasoning": "Still working."},
                        {"text": "answer", "reasoning": ""}):
            with self.subTest(message=message):
                self.assertEqual(self.messages(message), self.messages(message, False))

    def test_multiple_tool_rounds_split_reasoning_once_per_round(self):
        message = self.tool_message()
        actual = self.messages(message)
        thoughts = [m.get("reasoning_content") for m in actual if m["role"] == "assistant"]
        self.assertEqual(thoughts, ["Inspect input.", "Check both results.", "Explain the verified result."])
        self.assertEqual(len(actual[0]["tool_calls"]), 2)
        self.assertEqual(self.without_reasoning(actual), self.messages(message, False))

    def test_legacy_or_invalid_offsets_do_not_guess_reasoning_ownership(self):
        for bad in (None, -1, 1.5, "10", 100000):
            with self.subTest(bad=bad):
                message = self.tool_message()
                if bad is None:
                    for tool in message["tools"]:
                        tool.pop("rat")
                else:
                    message["tools"][-1]["rat"] = bad
                self.assertEqual(self.messages(message), self.messages(message, False))
        message = self.tool_message()
        message["tools"][-1]["rat"] = 0
        self.assertEqual(self.messages(message), self.messages(message, False))

    def test_skipped_tool_has_no_round_or_reasoning_boundary(self):
        message = self.tool_message()
        expected = self.messages(message)
        message["tools"].append({"id": "skip", "state": "skipped", "round": 3, "rat": 999999})
        self.assertEqual(self.messages(message), expected)

    def test_actual_api_normalization_and_template_keep_cached_prefix(self):
        prefix = [{"role": "system", "content": "Keep facts exact."}, {"role": "user", "content": "Check it."}]
        followup = {"role": "user", "content": "Continue."}
        for message in ({"text": "Verified answer.", "reasoning": "Check the inputs. " * 64},
                        self.tool_message()):
            with self.subTest(tools=bool(message.get("tools"))):
                normalized, tools, kwargs = openai_to_messages({"messages": prefix + self.messages(message)})
                # This is the history the server builds between tool rounds:
                # reasoning is attached to its own assistant message, not a tool.
                prior = self.template.render(normalized, tools, add_generation_prompt=False, **kwargs)
                next_messages, _, _ = openai_to_messages({"messages": prefix + self.messages(message) + [followup]})
                resumed = self.template.render(next_messages, tools, **kwargs)
                self.assertTrue(resumed.startswith(prior))
                old_messages, _, _ = openai_to_messages({"messages": prefix + self.messages(message, False) + [followup]})
                self.assertFalse(self.template.render(old_messages, tools, **kwargs).startswith(prior))
                for item in normalized:
                    if item.get("reasoning_content"):
                        self.assertEqual(prior.count(item["reasoning_content"].strip()), 1)

    def test_upstream_anchor_change_fails_before_assets_are_served(self):
        changed = self.original.replace(
            '    if (m.reasoning && (!m.text || canReplayQwen4Reply(m))) msg.reasoning_content = m.reasoning;', ''
        ).replace(
            '    if (!m.text && m.reasoning) msg.reasoning_content = m.reasoning;', ''
        )
        with self.assertRaisesRegex(RuntimeError, "assistant reasoning changed upstream"):
            launcher.preserve_chat_reasoning(changed)


if __name__ == "__main__":
    unittest.main()
