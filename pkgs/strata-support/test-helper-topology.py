#!/usr/bin/env python3
"""Helper expert topology regression against the real Strata server namespace."""

import importlib.util
import os
from pathlib import Path
import runpy
import sys
import unittest

HERE = Path(__file__).resolve().parent
SOURCE = Path(os.environ.get("STRATA_TEST_SOURCE", "/home/takeshi/src/Strata-0.2.8"))
spec = importlib.util.spec_from_file_location("helper_topology", HERE / "helper-topology.py")
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class HelperTopologyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        sys.path.insert(0, str(SOURCE))
        loaded = runpy.run_path(str(SOURCE / "serve/server.py"), run_name="helper_topology_regression_server")
        cls.ns = loaded["main"].__globals__
        cls.original = cls.ns["layer_split_of"]
        module.install(cls.ns)

    def test_ordinary_topology_retains_upstream_behavior(self):
        for gpu in (0, [1], [1, 0]):
            cfg = {"args": ["--native", "x"], "gpu": gpu, "gpu_order": "as_given"}
            with self.subTest(gpu=gpu):
                expected = len(self.ns["gpu_list"](cfg)) > 1
                self.assertEqual(self.ns["layer_split_of"](cfg), expected)
                args = cfg["args"] + (["--layer-split", "auto"] if expected else [])
                self.assertEqual(self.ns["engine_args"](cfg), args)

    def test_enabled_helpers_skip_implicit_split_and_keep_args(self):
        for flag in ("--expert-cache-device1", "--expert-cache-device2", "--expert-cache-device3"):
            for value in ("auto", "1200"):
                with self.subTest(flag=flag, value=value):
                    args = ["--native", "x", flag, value]
                    cfg = {"args": args, "gpu": [1, 0], "gpu_order": "as_given",
                           "layer_split": "auto", "split_skip_if_fits": True}
                    self.assertTrue(self.ns["helper_expert_caches_of"](cfg))
                    self.assertFalse(self.ns["layer_split_of"](cfg))
                    self.assertEqual(self.ns["engine_args"](cfg), args)

    def test_saved_user_arguments_override_helper_enablement(self):
        for base, override, split in (("0", "auto", False), ("auto", "0", True)):
            cfg = {"args": ["--native", "x", "--expert-cache-device1", base],
                   "user_args": ["--expert-cache-device1", override], "gpu": [1, 0]}
            with self.subTest(override=override):
                args = self.ns["engine_args"](cfg)
                self.assertEqual(self.ns["layer_split_of"](cfg), split)
                self.assertEqual("--layer-split" in args, split)
                self.assertEqual(args.count("--expert-cache-device1"), 1)
                self.assertEqual(args[args.index("--expert-cache-device1") + 1], override)
        cfg = {"args": ["--native", "x"], "user_args": ["--expert-cache-device1", "auto"], "gpu": [1, 0]}
        self.assertNotIn("--layer-split", self.ns["engine_args"](cfg))

    def test_disabled_helpers_keep_the_ordinary_split(self):
        for value in ("0", "-1"):
            cfg = {"args": ["--native", "x", "--expert-cache-device1", value], "gpu": [1, 0]}
            with self.subTest(value=value):
                self.assertFalse(self.ns["helper_expert_caches_of"](cfg))
                self.assertTrue(self.ns["layer_split_of"](cfg))
                self.assertEqual(self.ns["engine_args"](cfg)[-2:], ["--layer-split", "auto"])

    def test_explicit_split_can_leave_a_spare_helper(self):
        args = ["--native", "x", "--layer-split", "24", "--expert-cache-device1", "auto"]
        cfg = {"args": args, "gpu": [0, 1, 2]}
        self.assertTrue(self.ns["layer_split_of"](cfg))
        self.assertEqual(self.ns["engine_args"](cfg), args)

    def test_peer_tier_in_saved_arguments_never_gets_an_implicit_split(self):
        for key in ("args", "user_args"):
            cfg = {"args": ["--native", "x"], "gpu": [1, 0], "split_skip_if_fits": True}
            cfg[key] = cfg.get(key, []) + ["--peer-device", "1"]
            with self.subTest(key=key):
                self.assertFalse(self.ns["layer_split_of"](cfg))
                self.assertNotIn("--layer-split", self.ns["engine_args"](cfg))

    def test_hip_visible_order_keeps_fast_primary_first(self):
        cfg = {"args": ["--expert-cache-device1", "auto"], "gpu": [1, 0],
               "backend": "hip", "gpu_order": "as_given"}
        self.assertEqual(self.ns["child_env"](cfg)["HIP_VISIBLE_DEVICES"], "1,0")

    def test_install_is_idempotent(self):
        before = self.ns["layer_split_of"]
        module.install(self.ns)
        self.assertIs(self.ns["layer_split_of"], before)
        self.assertIsNot(before, type(self).original)

    def test_incompatible_namespace_fails_before_mutation(self):
        for symbol in ("layer_split_of", "gpu_list", "user_args"):
            broken = {key: value for key, value in self.ns.items() if key != "_strata_helper_topology"}
            broken[symbol] = None
            before = dict(broken)
            with self.subTest(symbol=symbol), self.assertRaises(RuntimeError):
                module.install(broken)
            self.assertEqual(broken, before)


if __name__ == "__main__":
    unittest.main()
