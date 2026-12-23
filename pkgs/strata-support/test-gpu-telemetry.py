"""ZLUDA monitor reader selection and two-card sysfs readings, without GPU calls.

Run with STRATA_SOURCE pointing at the pinned checkout to include the existing
upstream sampler in the fake-sysfs checks. No model, CUDA or ROCm is loaded.
"""

import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
from types import ModuleType, SimpleNamespace
import unittest
from unittest.mock import patch


HERE = Path(__file__).parent
SPEC = importlib.util.spec_from_file_location("gpu_telemetry_integration", HERE / "gpu-telemetry.py")
integration = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(integration)


class RecordingTelemetry:
    instances = []

    def __init__(self, **kwargs):
        self.options = kwargs
        self.now = {"gpu_util": 0}
        self.instances.append(self)

    def snapshot(self):
        return {"now": dict(self.now)}


def service_class():
    # Every fixture gets a distinct class: installation intentionally persists
    # on the production Service class for the life of that server.
    class Service:
        def __init__(self, path, *, backend="cuda", indices=(0, 1)):
            self.config_path = str(path)
            self.backend = backend
            self.gpu_indices = list(indices)
            self.gpu_index = indices[0]
            self.engine = SimpleNamespace(gpu_busy=None)
            self.telemetry = None
            self.original_calls = 0
            self.speeds = {"tok_s": 7, "tok_s_mean": 6, "prefill_tok_s_mean": 80}
            self.original_result = object()

        def start_telemetry(self):
            self.original_calls += 1
            return self.original_result

        def _tok_s(self):
            return self.speeds["tok_s"]

        def _tok_s_mean(self):
            return self.speeds["tok_s_mean"]

        def _prefill_tok_s_mean(self):
            return self.speeds["prefill_tok_s_mean"]

    return Service


class IntegrationTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.config = Path(self.directory.name) / "profile.json"
        self.write_config({"backend": "cuda", "exe": "/home/example/.nix-profile/bin/strata-zluda-engine"})
        self.service_class = service_class()
        integration.install({"Service": self.service_class})
        RecordingTelemetry.instances = []
        serve = ModuleType("serve")
        serve.__path__ = []
        telemetry = ModuleType("serve.telemetry")
        telemetry.Telemetry = RecordingTelemetry
        self.module_patch = patch.dict(sys.modules, {"serve": serve, "serve.telemetry": telemetry})
        self.module_patch.start()
        self.addCleanup(self.module_patch.stop)

    def write_config(self, value):
        self.config.write_text(json.dumps(value), encoding="utf-8")

    def test_zluda_uses_amd_without_changing_inference_config_or_environment(self):
        service = self.service_class(self.config)
        before_config = self.config.read_bytes()
        before_environment = dict(os.environ)
        service.start_telemetry()
        self.assertEqual(service.original_calls, 0)
        self.assertEqual(len(RecordingTelemetry.instances), 1)
        self.assertIs(service.telemetry, RecordingTelemetry.instances[0])
        self.assertIs(service.telemetry.options["amd"], True)
        self.assertEqual(service.telemetry.options["gpu_index"], 0)
        self.assertEqual(service.telemetry.options["gpu_indices"], [0, 1])
        self.assertEqual(service.backend, "cuda")
        self.assertEqual(self.config.read_bytes(), before_config)
        self.assertEqual(dict(os.environ), before_environment)

    def test_live_speed_callback_and_busy_threshold_use_current_samples(self):
        service = self.service_class(self.config)
        service.start_telemetry()
        callback = service.telemetry.options["extra"]
        self.assertEqual(callback(), service.speeds)
        service.speeds["tok_s"] = 29
        self.assertEqual(callback()["tok_s"], 29)
        for utilization, expected in ((None, False), (0, False), (9, False), (10, True), (100, True)):
            with self.subTest(utilization=utilization):
                service.telemetry.now["gpu_util"] = utilization
                self.assertIs(service.engine.gpu_busy(), expected)

    def test_install_and_sampler_start_are_idempotent(self):
        wrapped = self.service_class.start_telemetry
        integration.install({"Service": self.service_class})
        self.assertIs(self.service_class.start_telemetry, wrapped)
        service = self.service_class(self.config)
        service.start_telemetry()
        sampler = service.telemetry
        service.start_telemetry()
        self.assertIs(service.telemetry, sampler)
        self.assertEqual(len(RecordingTelemetry.instances), 1)

    def test_existing_sampler_is_kept(self):
        service = self.service_class(self.config)
        existing = object()
        service.telemetry = existing
        service.start_telemetry()
        self.assertIs(service.telemetry, existing)
        self.assertFalse(RecordingTelemetry.instances)

    def test_physical_device_order_and_subset_are_preserved(self):
        for indices in ((1, 0), (1,)):
            with self.subTest(indices=indices):
                service = self.service_class(self.config, indices=indices)
                service.start_telemetry()
                self.assertEqual(service.telemetry.options["gpu_indices"], list(indices))
                self.assertEqual(service.telemetry.options["gpu_index"], indices[0])

    def test_ordinary_cuda_and_hip_keep_original_reader_selection(self):
        for config in ({"backend": "cuda", "exe": "/engine/strata"},
                       {"backend": "hip", "exe": "/engine/strata"},
                       {"backend": "hip", "exe": "/engine/strata-zluda-engine"},
                       {"backend": "cuda", "exe": "/engine/strata-zluda-engine-other"}):
            with self.subTest(config=config):
                self.write_config(config)
                service = self.service_class(self.config, backend=config["backend"])
                self.assertIs(service.start_telemetry(), service.original_result)
                self.assertEqual(service.original_calls, 1)
                self.assertIsNone(service.telemetry)
        self.assertFalse(RecordingTelemetry.instances)

    def test_unreadable_or_invalid_profile_keeps_original_behavior(self):
        for value in (None, [], "cuda", {"backend": "cuda", "exe": None}):
            with self.subTest(value=value):
                self.write_config(value)
                service = self.service_class(self.config)
                self.assertIs(service.start_telemetry(), service.original_result)
        self.config.write_text("{broken", encoding="utf-8")
        service = self.service_class(self.config)
        self.assertIs(service.start_telemetry(), service.original_result)
        self.config.unlink()
        service = self.service_class(self.config)
        self.assertIs(service.start_telemetry(), service.original_result)
        self.assertFalse(RecordingTelemetry.instances)


class UpstreamSysfsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        source = Path(os.environ.get("STRATA_SOURCE", str(Path.home() / ".local/share/strata/source")))
        path = source / "serve/telemetry.py"
        if not path.is_file():
            raise unittest.SkipTest("STRATA_SOURCE must point to the pinned Strata checkout")
        sys.path.insert(0, str(source))  # 0.2.11: telemetry.py imports strata_control
        spec = importlib.util.spec_from_file_location("gpu_telemetry_upstream_fixture", path)
        cls.upstream = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.upstream)

    def test_two_card_values_and_aggregate_update_from_existing_amd_reader(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # Include a CPU topology node, which must not shift HIP numbering.
            cpu = root / "class/kfd/kfd/topology/nodes/0"
            cpu.mkdir(parents=True)
            (cpu / "properties").write_text("gfx_target_version 0\nsimd_count 0\n")
            devices = []
            for index, utilization, used, temperature, power in ((0, 17, 3, 41000, 60000000),
                                                                (1, 83, 5, 58000, 140000000)):
                node = root / f"class/kfd/kfd/topology/nodes/{index + 1}"
                node.mkdir(parents=True)
                (node / "properties").write_text(
                    f"gfx_target_version 110001\nsimd_count 120\ndrm_render_minor {128 + index}\n")
                device = root / f"class/drm/renderD{128 + index}/device"
                hwmon = device / "hwmon/hwmon0"
                hwmon.mkdir(parents=True)
                for name, value in {"product_name": f"Fixture Radeon {index}", "gpu_busy_percent": utilization,
                                    "mem_info_vram_used": used * 2**30,
                                    "mem_info_vram_total": 16 * 2**30}.items():
                    (device / name).write_text(str(value))
                (hwmon / "temp1_input").write_text(str(temperature))
                (hwmon / "power1_average").write_text(str(power))
                devices.append(device)
            upstream = self.upstream
            with patch.object(upstream, "SYSFS", str(root)), \
                    patch.object(upstream, "_Nvml", side_effect=AssertionError("NVML must not be used")), \
                    patch.object(upstream, "_cpu_name", return_value="Fixture CPU"), \
                    patch.object(upstream, "_cpu_topology", return_value=(1, 1)), \
                    patch.object(upstream, "_CpuRamFallback", return_value=SimpleNamespace(
                        cpu=lambda: 0, ram=lambda: (0, 16 * 2**30))), \
                    patch.object(upstream.threading.Thread, "start"):
                sampler = upstream.Telemetry(gpu_index=0, gpu_indices=[0, 1], amd=True)
                self.addCleanup(sampler.close)
                sample = sampler.sample()
                self.assertEqual(sampler.static["gpu_count"], 2)
                self.assertEqual([gpu["index"] for gpu in sample["gpus"]], [0, 1])
                self.assertEqual([gpu["util"] for gpu in sample["gpus"]], [17, 83])
                self.assertEqual([gpu["mem_used"] for gpu in sample["gpus"]], [3 * 2**30, 5 * 2**30])
                self.assertEqual(sample["gpu_util"], 50)
                self.assertEqual(sample["gpu_mem_used"], 8 * 2**30)
                self.assertEqual(sample["gpu_mem_total"], 32 * 2**30)
                self.assertEqual(sample["gpu_temp"], 58)
                self.assertEqual(sample["gpu_power"], 200)
                (devices[1] / "gpu_busy_percent").write_text("25")
                (devices[1] / "mem_info_vram_used").write_text(str(6 * 2**30))
                refreshed = sampler.sample()
                self.assertEqual([gpu["util"] for gpu in refreshed["gpus"]], [17, 25])
                self.assertEqual(refreshed["gpu_mem_used"], 9 * 2**30)


if __name__ == "__main__":
    unittest.main()
