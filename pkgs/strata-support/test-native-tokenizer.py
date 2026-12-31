"""Compare the native pack to Strata's reference without starting an inference engine."""
import json
import os
from pathlib import Path
import random
import sys
import unittest

from native_tokenizer import load_pack


@unittest.skipUnless(all(os.environ.get(k) for k in
                         ("STRATA_TEST_SOURCE", "STRATA_TOKENIZER_LIB", "STRATA_TEST_TOKENIZER")),
                     "set STRATA_TEST_SOURCE, STRATA_TOKENIZER_LIB and STRATA_TEST_TOKENIZER to a Qwen pack")
class PackCompatibility(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        pack = Path(os.environ["STRATA_TEST_TOKENIZER"])
        sys.path.insert(0, str(Path(os.environ["STRATA_TEST_SOURCE"]) / "tools"))
        import strata_tokenizer as reference
        config = json.loads((pack / "tokenizer.json").read_text())
        hf_dir = pack.parent / "tokenizer-hf"
        if config.get("ignore_merges") and hf_dir.is_dir():
            cls.ref = reference.Tokenizer.from_hf(hf_dir, pre=config["pre"])
        else:
            vocab = json.loads((pack / "vocab.json").read_text())
            cls.ref = reference.Tokenizer(sorted(vocab, key=vocab.get), (pack / "merges.txt").read_text().split("\n"),
                                          json.loads((pack / "token_type.json").read_text()), config["pre"],
                                          config.get("special_ids"))
        cls.native = load_pack(pack)
        cls.pack = pack
        cls.encoder = reference.PromptEncoder

    def test_vocabulary_and_streaming_decodes(self):
        native, ref = self.native, self.ref
        self.assertIs(native, load_pack(self.pack))
        self.assertEqual(native.special_tokens, ref.special_tokens)
        self.assertEqual(native.special_ids, ref.special_ids)
        self.assertEqual(native.ignore_merges, ref.ignore_merges)
        self.assertEqual(native.control_tokens, ref.control_tokens)
        self.assertEqual(native.max_special_len, ref.max_special_len)
        self.assertEqual(len(native.tokens), len(ref.tokens))
        rng = random.Random(701)
        chosen = list(range(256)) + [rng.randrange(len(ref.tokens)) for _ in range(4096)]
        chosen.extend(ref.special_tokens.values())
        for i in chosen:
            literal = ref.tokens[i]
            self.assertEqual(native.tokens[i], literal)
            self.assertEqual(native.ids[literal], i)
            self.assertEqual(native.token_types[i], ref.token_types[i])
            self.assertEqual(native.token_bytes(i), ref.token_bytes(i))
        self.assertEqual(native.tokens[-1], ref.tokens[-1])
        self.assertEqual(native.tokens[:5], ref.tokens[:5])
        self.assertIsNone(native.ids.get("not a vocabulary literal 39y7"))
        for errors in ("replace", "ignore", "backslashreplace"):
            self.assertEqual(native.decode(chosen, errors), ref.decode(chosen, errors))
        self.assertEqual(native.decode([], "strict"), "")
        for bad in (-1, len(ref.tokens), 2**32 + 1):
            with self.assertRaises(IndexError):
                native.token_bytes(bad)
            with self.assertRaises(IndexError):
                native.decode([bad])

    def test_specials_spans_and_unicode_pieces(self):
        rng = random.Random(401)
        words = ["日本語", "は\u3099", "العربية", "can't", "\n", "\r\n", " ", "123", "\0",
                 "🧑🏾‍💻", "\u0301", "\u3000", "\u200d", "ä", "<|im_start|>", "<think>", "</think>"]
        words.extend(self.ref.special_tokens)
        examples = ["", "  a  b  ", "日" * 700, "x" * 4097, " A<B\0C\r\n", "a\n\u3000 A",
                    "𠮟<|im_start|><think></think>\0", "'.s an'T We've i'M",
                    "俱乐部", "加拿大", "毛泽东"]  # Whole tokens in Qwen4; applying merge ranks splits them.
        examples += ["".join(rng.choices(words, k=rng.randrange(1, 30))) for _ in range(160)]
        for text in examples:
            spans = [(rng.randrange(-3, len(text) + 4), rng.randrange(-3, len(text) + 4)) for _ in range(5)]
            for parse in (False, True):
                self.assertEqual(self.native.encode(text, parse), self.ref.encode(text, parse), text)
                for pattern in (lambda: spans, lambda: iter(spans), lambda: [(-(1 << 82), 1 << 83)],
                                lambda: [(1.5, len(text) - .5)]):
                    self.assertEqual(self.native.encode_marked(text, parse, pattern()),
                                     self.ref.encode_marked(text, parse, pattern()), text)

    def test_upstream_prompt_encoder_reuses_unicode_boundaries(self):
        new, old = self.encoder(self.native), self.encoder(self.ref)
        prefix = "日本語<|im_start|>user\némoji 👩🏽‍⚕️\n<|im_end|>\n"
        for text in (prefix, prefix + "<|im_start|>assistant\n<think>試験", prefix + "変更"):
            self.assertEqual(new.encode(text), old.encode(text))
            self.assertEqual(new.last_reused, old.last_reused)
        self.assertGreater(new.last_reused, 0)


class NonQwenFallbackTests(unittest.TestCase):
    def test_non_qwen_pack_uses_upstream_tokenizer_and_caches(self):
        import tempfile
        source = os.environ.get("STRATA_TEST_SOURCE") or os.environ.get("STRATA_SOURCE")
        if not source:
            self.skipTest("set STRATA_TEST_SOURCE or STRATA_SOURCE")
        tools = str(Path(source) / "tools")
        if tools not in sys.path:
            sys.path.insert(0, tools)
        import strata_tokenizer as reference

        with tempfile.TemporaryDirectory() as tmp:
            pack = Path(tmp) / "tokenizer"
            pack.mkdir()
            tokens = [reference.BYTE_TO_UNICODE[b] for b in range(256)] + [
                "<|begin_of_text|>", "<|end_of_text|>", "<|eot|>", "he", "llo"
            ]
            (pack / "vocab.json").write_text(json.dumps({t: i for i, t in enumerate(tokens)}))
            (pack / "token_type.json").write_text(json.dumps([1] * 256 + [3, 3, 3, 1, 1]))
            (pack / "merges.txt").write_text("h e\n\nhe llo\n")
            (pack / "tokenizer.json").write_text(json.dumps({
                "model": "gpt2",
                "pre": "llama4",
                "vocab_size": len(tokens),
                "n_merges": 2,
                "special_ids": {"bos": 256, "eos": 257},
            }))
            tok = load_pack(pack)
            self.assertIsInstance(tok, reference.Tokenizer)
            self.assertIs(tok, load_pack(pack))
            self.assertEqual(tok.pre, "llama4")
            self.assertEqual(tok.encode("hello<|eot|>", parse_special=True),
                             tok.encode("hello<|eot|>", parse_special=True))


if __name__ == "__main__":
    unittest.main()
