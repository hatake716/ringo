"""Offline guards for isolated weight candidates and paired evaluation integrity.
Run with a Python environment containing numpy; no model, Strata, or GPU is required.
"""
import contextlib
import copy
import importlib.util
import io
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import numpy as np

HERE = Path(__file__).resolve().parent


def module(name, filename):
    spec = importlib.util.spec_from_file_location(name, HERE / filename)
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


class FakeTokenizer:
    tokens = ["unused", "内容", " \n", "<special>"]
    special_tokens = {"<special>": 3}

    def token_bytes(self, token):
        return self.tokens[token].encode("utf-8")


with patch.dict(sys.modules, {"qtok": SimpleNamespace(load=lambda: (FakeTokenizer(), None))}):
    E = module("wsp_eval_under_test", "short_eval.py")
R = module("wsp_router_under_test", "router_candidate.py")


class CandidateSafetyTests(unittest.TestCase):
    def test_copy_preserves_source_untraced_layers_and_unselected_rows(self):
        with tempfile.TemporaryDirectory(prefix="wsp-candidate-test-") as temp:
            root = Path(temp)
            source = root / "source"
            source.mkdir()
            weights = R.bf16(np.arange(48 * 512 * 4, dtype=np.float32).reshape(48, 512, 4) / 10000 + .02)
            (source / "dense.bin").write_bytes(weights.tobytes())
            (source / "index.txt").write_text("\n".join(
                f"blk.{layer}.ffn_gate_inp.weight 0 4 {layer * 512 * 4 * 2} {512 * 4 * 2} 0 0 4 512"
                for layer in range(48)
            ))
            (source / "tokenizer").mkdir()
            # Six calibration cases: two per domain. Target outputs choose rows 0..9,
            # reasoning chooses rows 10..19. The first stage is deliberately unobserved.
            counts = np.zeros((6, 4, 48, 512), dtype=np.int64)
            for case in range(6):
                counts[case, case // 2, 10:, :10] = 12
                counts[case, 3, 10:, 10:20] = 12
            count_path = root / "counts.npz"
            np.savez(count_path, counts=counts, ids=np.array([str(i) for i in range(6)]),
                     splits=np.array(["calibration"] * 6), groups=np.array(E.GROUPS),
                     traced_layers=np.arange(10, 48))
            before_hash = R.sha(source / "dense.bin")
            destination = root / "candidate"
            with contextlib.redirect_stdout(io.StringIO()):
                R.candidate(SimpleNamespace(pack=str(source), counts=str(count_path),
                                            out=str(destination), scale=1.01, experts=4))
            after = np.fromfile(destination / "dense.bin", dtype="<u2").reshape(weights.shape)
            changed_rows = (weights != after).any(axis=2)
            self.assertEqual(R.sha(source / "dense.bin"), before_hash)
            self.assertFalse(changed_rows[:10].any())
            self.assertFalse(changed_rows[:, 4:].any())
            self.assertTrue(changed_rows[10:, :4].all())
            self.assertEqual(int(changed_rows.sum()), 38 * 4)
            self.assertNotEqual((source / "dense.bin").stat().st_ino,
                                (destination / "dense.bin").stat().st_ino)
            self.assertFalse((destination / "dense.bin").is_symlink())
            self.assertTrue((destination / "index.txt").is_symlink())
            manifest = json.loads((destination / "router-candidate.json").read_text())
            self.assertFalse(manifest["accepted"])
            self.assertEqual(manifest["source_dense_sha256"], before_hash)
            self.assertEqual(manifest["traced_layers"], list(range(10, 48)))
            originals = np.load(destination / "router-original-rows.npz")
            self.assertEqual(len(originals.files), 38 * 4)
            for entry in manifest["changed"]:
                np.testing.assert_array_equal(
                    originals[f"layer{entry['layer']}_expert{entry['expert']}"],
                    weights[entry["layer"], entry["expert"]],
                )


class ComparisonIntegrityTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="wsp-compare-test-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.result = {
            "groups": E.GROUPS, "traced_layers": list(range(10, 48)),
            "cases": [{"id": "cal-ja", "split": "calibration", "group": "ja",
                       "prompt_tokens": 1, "targets": 3, "coverage": 1.0,
                       "rows": [{"pos": i, "target": i + 1, "group": "ja",
                                 "logp": -2.0, "top_logp": -1.0} for i in range(3)]}],
        }
        self.invocation = {
            "corpus_sha256": "a" * 64, "config_sha256": "b" * 64,
            "traced_layers": list(range(10, 48)),
            "args": ["engine", "--pack", "base-pack", "--max-context", "8192",
                     "--dump-routing", "base-trace"],
            "env": {"STRATA_LOGPOS": "base-logpos", "STRATA_LOGPOS_TOPK": "0"},
        }
        self.baseline = self.write("baseline", self.result, self.invocation)

    def write(self, name, result, invocation):
        directory = self.root / name
        directory.mkdir()
        (directory / "results.json").write_text(json.dumps(result))
        (directory / "invocation.json").write_text(json.dumps(invocation))
        return directory / "results.json"

    def test_content_summary_excludes_formatting_and_preserves_repeat_noise(self):
        candidate = copy.deepcopy(self.result)
        for row, delta in zip(candidate["cases"][0]["rows"], (.1, 1.0, 1.5)):
            row["logp"] += delta
        invocation = copy.deepcopy(self.invocation)
        invocation["args"][2] = "candidate-pack"
        invocation["args"] = invocation["args"][:-2]
        invocation["env"]["STRATA_LOGPOS"] = "candidate-logpos"
        path = self.write("candidate", candidate, invocation)
        report = E.comparison_report(self.baseline, path, self.baseline)
        self.assertEqual(report["overall"][0]["tokens"], 3)
        self.assertEqual(report["content_tokens"][0]["tokens"], 1)
        self.assertAlmostEqual(report["content_tokens"][0]["mean_delta"], .1)
        self.assertGreater(report["overall"][0]["mean_delta"], .8)
        self.assertTrue(all(row["repeat_mean_absolute_case_delta"] == 0 for row in report["summary"]))

    def test_rejects_nonfinite_misaligned_and_incomparable_results(self):
        mutations = {
            "nan": (lambda d: d["cases"][0]["rows"][0].update(logp=float("nan")), None),
            "inf": (lambda d: d["cases"][0]["rows"][0].update(top_logp=float("inf")), None),
            "case": (lambda d: d["cases"][0].update(id="different"), None),
            "duplicate_case": (lambda d: d["cases"].append(copy.deepcopy(d["cases"][0])), None),
            "split": (lambda d: d["cases"][0].update(split="heldout"), None),
            "target": (lambda d: d["cases"][0]["rows"][0].update(target=0), None),
            "duplicate_target": (lambda d: d["cases"][0]["rows"][1].update(pos=0), None),
            "missing_target": (lambda d: d["cases"][0]["rows"].pop(), None),
            "corpus": (None, lambda d: d.update(corpus_sha256="0" * 64)),
            "config": (None, lambda d: d.update(config_sha256="0" * 64)),
            "engine": (None, lambda d: d["args"].extend(["--temperature", "2"])),
            "environment": (None, lambda d: d["env"].update(STRATA_ROUTE_PRIOR="2")),
        }
        for name, (result_change, invocation_change) in mutations.items():
            with self.subTest(name=name):
                result = copy.deepcopy(self.result)
                invocation = copy.deepcopy(self.invocation)
                if result_change:
                    result_change(result)
                if invocation_change:
                    invocation_change(invocation)
                path = self.write(name, result, invocation)
                with self.assertRaises(ValueError):
                    E.comparison_report(self.baseline, path)


if __name__ == "__main__":
    unittest.main()
