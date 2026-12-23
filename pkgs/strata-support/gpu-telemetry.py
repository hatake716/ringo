"""Use AMD hardware readings for the local ZLUDA engine's CUDA profile.

The inference backend remains CUDA. Only the monitor's reader changes, using
the existing KFD/sysfs reader and the service's physical GPU indices.
"""

from functools import wraps
import json
from pathlib import Path


def uses_zluda(config):
    return (isinstance(config, dict) and config.get("backend") == "cuda"
            and isinstance(config.get("exe"), str)
            and Path(config["exe"]).name == "strata-zluda-engine")


def install(namespace):
    service_class = namespace["Service"]
    if getattr(service_class, "_strata_zluda_telemetry", False):
        return
    original = service_class.start_telemetry

    @wraps(original)
    def start_telemetry(self):
        try:
            config = json.loads(Path(self.config_path).read_text(encoding="utf-8"))
        except (AttributeError, OSError, TypeError, ValueError):
            config = None
        if not uses_zluda(config):
            return original(self)
        if getattr(self, "telemetry", None) is not None:
            return
        from serve.telemetry import Telemetry
        self.telemetry = Telemetry(
            extra=lambda: {"tok_s": self._tok_s(), "tok_s_mean": self._tok_s_mean(),
                           "prefill_tok_s_mean": self._prefill_tok_s_mean()},
            gpu_index=int(getattr(self, "gpu_index", 0) or 0),
            gpu_indices=getattr(self, "gpu_indices", None),
            amd=True,
        )
        if getattr(self, "engine", None) is not None and hasattr(self.engine, "gpu_busy"):
            self.engine.gpu_busy = lambda: (self.telemetry.snapshot()["now"].get("gpu_util") or 0) >= 10

    service_class.start_telemetry = start_telemetry
    service_class._strata_zluda_telemetry = True
