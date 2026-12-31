"""Select the engine's GPUs at every spawn, including lazy reload after a VM handoff."""

from contextlib import ExitStack, contextmanager
import fcntl
from functools import wraps
from pathlib import Path
import re

PCI = Path("/sys/bus/pci/devices")
LOCK = Path("/run/lock/win11-gpu.lock")
PREPARED = Path("/run/win11-gpu.prepared")
DISPLAY = "0000:06:00.0"
GUEST = "0000:0b:00.0"
SPLIT_FLAGS = {"--layer-split", "--trim-stage-weights", "--pipeline-windows", "--vram-reserve-later-mib"}
DISPLAY_BALANCED_OPTIONS = {"--vram-reserve-mib": "1536", "--prefill": "auto", "--spec": "2"}
GLIMMER_SINGLE_CARD_STRIP = {
    "--gpus",
    "--split-layer",
    "--vision-mode",
    "--mmproj-ram",
    "--ctx",
    "--capacity",
    "--max-context",
    "--kv",
    "--kv-swa",
    "--host-selector",
    "--elastic",
    "--kv-init",
    "--prefill-chunk",
}
GLIMMER_DISPLAY_OPTIONS = {
    "--gpus": "1",
    "--vision-mode": "cpu",
    "--host-selector": "1",
    "--ctx": "131072",
    "--kv": "q8_0",
    "--kv-swa": "q8_0",
    "--elastic": "1",
    "--kv-init": "16384",
    "--prefill-chunk": "1024",
}


def card_uuid(bdf):
    device = PCI / bdf
    if (device / "driver").resolve().name != "amdgpu" or not any(device.glob("drm/renderD*/dev")):
        return None
    try:
        uid = (device / "unique_id").read_text().strip()
    except OSError:
        return None
    if re.fullmatch(r"[0-9a-fA-F]{16}", uid) and int(uid, 16):
        return f"GPU-{uid}"


@contextmanager
def engine_cards(*, wait=False):
    # The guest handoff takes the exclusive lock. Hold a shared lock until the engine
    # reports READY and the VM preflight can see its open GPU file descriptors.
    with ExitStack() as stack:
        display = card_uuid(DISPLAY)
        if not display:
            raise RuntimeError(f"Strata: display GPU {DISPLAY} has no usable amdgpu render node/UUID")
        cards = [display]
        try:
            lock = stack.enter_context(LOCK.open("rb"))
            fcntl.flock(lock, fcntl.LOCK_SH if wait else fcntl.LOCK_SH | fcntl.LOCK_NB)
        except (FileNotFoundError, BlockingIOError, PermissionError):
            pass
        else:
            guest = None if PREPARED.exists() else card_uuid(GUEST)
            if guest:
                cards.append(guest)
            else:
                stack.close()
        yield cards


def telemetry_index(bdf, default):
    from serve.telemetry import amd_device_dir

    # The engine's visible device is numbered zero even when it is the second
    # Radeon. The sampler uses the system-wide KFD order, including after VFIO.
    for index in range(2):
        device = amd_device_dir(index)
        if device and Path(device).resolve().name == bdf:
            return index
    return default


def install(namespace):
    original = namespace["StrataEngine"]
    groups = namespace["user_args"].groups

    def is_q4_balanced(exe, args):
        exe_path = Path(str(exe))
        if exe_path.parent.name == "q4-lite":
            return True
        return any(
            flag in ("--native", "--native-dense-gguf")
            and Path(value).name in (
                "trunk40-GSQ-RCO-Q4_K_S.gguf",
                "trunk40-Enpitsu-JA-v2.1-Q4_K_M.gguf",
            )
            for flag, value in zip(args, args[1:])
        )

    def is_glimmer(exe):
        name = Path(str(exe)).name.lower().removesuffix(".exe")
        return name.startswith(("strata-glimmer", "strata-muse")) and not name.endswith("-ref")

    def single_card_args(args, balanced_display, glimmer_display=False):
        removed = SPLIT_FLAGS
        if glimmer_display:
            removed = removed.union(GLIMMER_SINGLE_CARD_STRIP)
        elif balanced_display:
            removed = removed.union(DISPLAY_BALANCED_OPTIONS, {"--kv-resident"})
        result = [arg for group in groups(args) if group[0] not in removed for arg in group]
        if glimmer_display:
            for flag, value in GLIMMER_DISPLAY_OPTIONS.items():
                result.extend([flag, value])
        elif balanced_display:
            for flag, value in DISPLAY_BALANCED_OPTIONS.items():
                result.extend([flag, value])
            if "--kv-grow" not in result:
                result.append("--kv-grow")
        return result

    class HostEngine(original):
        def __init__(self, exe, args, cwd=None, log=None, env=None, lazy=False, *rest, **kwargs):
            # A transient or drafter retry happens inside the already selected GPU
            # topology, with its lock held and both argument lists filtered.
            if (env or {}).get("STRATA_WIN11_GPU_SHARING") != "1" or getattr(self, "_host_starting", False):
                super().__init__(exe, args, cwd, log, env, lazy, *rest, **kwargs)
                return
            # Upstream retries with self.spawn containing the last effective args. Always
            # recalculate from the original dual-GPU plan, in either direction.
            if not hasattr(self, "_host_gpu_plan"):
                retries = {key: list(kwargs[key]) for key in ("retry_args", "retry_vram_args") if kwargs.get(key)}
                self._host_gpu_plan = list(args), dict(env), retries
            base_args, base_env, base_retries = self._host_gpu_plan
            with engine_cards(wait=not lazy) as cards:
                env = dict(base_env)
                balanced_display = False
                glimmer_display = False
                if Path(exe).name == "strata-q4-lite":
                    # Standalone .strata engine takes one device; prefer guest card when free.
                    bdf = GUEST if len(cards) > 1 else DISPLAY
                    self.host_gpu_indices = [telemetry_index(bdf, len(cards) - 1)]
                    cards = cards[-1:]
                else:
                    self.host_gpu_indices = list(range(len(cards)))
                    glimmer_display = len(cards) == 1 and is_glimmer(exe)
                    balanced_display = len(cards) == 1 and not glimmer_display and is_q4_balanced(exe, base_args)
                self.host_gpu_uuids = tuple(cards)
                devices = ",".join(str(i) for i in range(len(cards)))
                env.update(ROCR_VISIBLE_DEVICES=",".join(cards), HIP_VISIBLE_DEVICES=devices,
                           CUDA_VISIBLE_DEVICES=devices)
                args = base_args
                retries = base_retries
                if len(cards) == 1:
                    args = single_card_args(base_args, balanced_display, glimmer_display=glimmer_display)
                    retries = {key: single_card_args(alt, balanced_display, glimmer_display=glimmer_display) for key, alt in base_retries.items()}
                    for key in ("STRATA_SPLIT_OWN_BUFFERS", "STRATA_MTP_STAGE0"):
                        env.pop(key, None)
                    if glimmer_display:
                        env["GLIMMER_IQ_REPACK"] = "0"
                        env.pop("GLIMMER_DRAFT_DEVICE", None)
                if not lazy:
                    print(f"[strata] host GPU(s): {','.join(cards)}", flush=True)
                for key, alt in retries.items():
                    kwargs[key] = alt if alt != args else None
                self._host_starting = True
                try:
                    super().__init__(exe, args, cwd, log, env, lazy, *rest, **kwargs)
                finally:
                    self._host_starting = False
                retry = kwargs.get("retry_args")
                if not balanced_display and retry and self.spawn[1] == retry:
                    # A successful MTP fallback becomes the plan for later reloads.
                    self._host_gpu_plan = base_retries["retry_args"], base_env, {}

    namespace["StrataEngine"] = HostEngine
    service = namespace["Service"]
    start_telemetry = service.start_telemetry
    ensure_loaded = service.ensure_loaded

    @wraps(start_telemetry)
    def refresh_telemetry(self):
        devices = getattr(self.engine, "host_gpu_indices", None)
        uuids = getattr(self.engine, "host_gpu_uuids", None)
        if devices is not None and (devices != getattr(self, "_host_gpu_indices", None)
                                    or uuids != getattr(self, "_host_gpu_uuids", None)):
            sampler = getattr(self, "telemetry", None)
            if sampler is not None:
                sampler.close()
                self.telemetry = None
            self._host_gpu_indices = self.gpu_indices = devices
            self._host_gpu_uuids = uuids
            self.gpu_index = devices[0]
        if devices is not None:
            args = self.engine.spawn[1]
            if "--layer-split" in args and args.index("--layer-split") + 1 < len(args):
                self.terminal_configured_split = args[args.index("--layer-split") + 1]
                self.terminal_topology_mode = "layer split (configured)"
            elif "--split-layer" in args and args.index("--split-layer") + 1 < len(args):
                val = args[args.index("--split-layer") + 1]
                self.terminal_configured_split = val if str(val) != "0" else None
                self.terminal_topology_mode = "layer split (configured)" if self.terminal_configured_split else (
                    "layer split (auto)" if "--gpus" in args and args.index("--gpus") + 1 < len(args) and str(args[args.index("--gpus") + 1]) == "2" else "single GPU or CPU"
                )
            elif "--gpus" in args and args.index("--gpus") + 1 < len(args) and str(args[args.index("--gpus") + 1]) == "2":
                self.terminal_configured_split = None
                self.terminal_topology_mode = "layer split (auto)"
            else:
                self.terminal_configured_split = None
                self.terminal_topology_mode = "single GPU or CPU"
        return start_telemetry(self)

    @wraps(ensure_loaded)
    def load(self):
        result = ensure_loaded(self)
        if getattr(self.engine, "host_gpu_indices", None) is not None:
            refresh_telemetry(self)
        return result

    service.start_telemetry, service.ensure_loaded = refresh_telemetry, load
