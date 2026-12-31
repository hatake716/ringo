"""Switch locally installed quantizations without restarting Strata's HTTP server.

One admission gate covers an entire HTTP generation (including tools and context
summaries). The engine FIFO also excludes the upstream idle-unload worker. Only
fixed, locally configured model IDs can be selected by a browser.
"""

from contextlib import contextmanager
import inspect
import json
import linecache
import math
import os
from pathlib import Path
import re
import sys
import tempfile
import textwrap
import threading
import time
from urllib.parse import urlsplit

ACCENT_ALLOWLIST = frozenset(("blue", "teal", "green", "yellow", "orange", "red", "pink", "purple", "slate"))
ACCENT_HEX_RE = re.compile(r'^#[0-9a-fA-F]{6}$')

QWEN4_Q4_K_S = "qwen4_q4_k_s"
QWEN4_ENPITSU_JA = "qwen4_enpitsu_ja"
MUSE_GLIMMER_IQ3_S = "muse_glimmer_iq3_s"
QWEN4_GGUF_MODELS = {
    QWEN4_Q4_K_S: ("qwen4-35b-a3b-gsq-rco-q4_k_s", "trunk40-GSQ-RCO-Q4_K_S.gguf", 20_437_597_504),
    QWEN4_ENPITSU_JA: ("qwen4-35b-a3b-enpitsu-ja-v2.1", "trunk40-Enpitsu-JA-v2.1-Q4_K_M.gguf", 23_498_153_120),
}
MUSE_GLIMMER_GGUF_MODELS = {
    MUSE_GLIMMER_IQ3_S: ("glimmer-gsq-rco-iq3_s", "Muse-Glimmer-1.5-30B-GSQ-RCO-IQ3_S.gguf", 13_442_362_880),
}
QWEN4_PLE = {"Qwen4-35B-A3B-PLE-Q4.gguf": 11_520_226_288,
             "Qwen4-35B-A3B-PLE-Q8_0.gguf": 21_760_423_792}
MODELS = {
    QWEN4_Q4_K_S: "Qwen4-35B-A3B GSQ-RCO-Q4_K_S",
    QWEN4_ENPITSU_JA: "Qwen4-35B-A3B Enpitsu-JA v2.1",
    MUSE_GLIMMER_IQ3_S: "Meta Muse-Glimmer 1.5 30B GSQ-RCO-IQ3_S",
}
# Startup fallback order for a missing, malformed or retired saved selection.
FALLBACK_ORDER = (QWEN4_Q4_K_S, QWEN4_ENPITSU_JA, MUSE_GLIMMER_IQ3_S)
# Keep setup's official family/model filename and advertised model_name.
MODEL_CONFIGS = {
    QWEN4_Q4_K_S: "strata-qwen4-35b-a3b-gsq-rco-q4_k_s.json",
    QWEN4_ENPITSU_JA: "strata-qwen4-35b-a3b-enpitsu-ja.json",
    MUSE_GLIMMER_IQ3_S: "strata-glimmer-gsq-rco-iq3_s.json",
}
# Upstream also accepts this Anthropic alias when its base URL ends in /v1.
# Count it before forwarding: upstream normalizes it inside its POST handler.
INFERENCE_PATHS = frozenset(("/v1/chat/completions", "/v1/messages", "/v1/responses", "/v1/v1/messages"))
MAX_BODY = 4096
MODEL_FIELDS = (
    "engine", "tok", "template", "model", "vision", "literals", "stop_ids",
    "fit_max_tokens", "aliases", "sampling_defaults", "config_effort", "effort_end",
    "reasoning_close_retry", "reasoning_budget_tokens", "reasoning_loop_recovery",
    "repeat_stop_tokens", "anthropic_think_unasked", "tool_call_recovery",
    "codex_thread_titles", "codex_compaction_cache", "config_path", "shared_path", "shared",
    "conv_log", "vram_reserve", "prompts", "model_arch", "answer_room",
    "requested_slots", "max_queue", "queue_timeout_s",
    "family", "hy4", "inkling", "ling32", "nemochonk", "muse", "dsv41",
    "parser_cls", "think_open", "think_end", "wrap_up", "_force_text",
    "_engine_shape", "_component_exe_ref", "_launcher_archs",
    "reasoning_budget_configured", "glm_clear_thinking", "reasoning_effort_lock",
    "idle_unload_s",
)
OPTIONAL_MODEL_FIELDS = frozenset((
    "family", "hy4", "inkling", "ling32", "nemochonk", "muse", "dsv41",
    "parser_cls", "think_open", "think_end", "wrap_up", "_force_text",
    "_engine_shape", "_component_exe_ref", "_launcher_archs",
    "reasoning_budget_configured", "glm_clear_thinking", "reasoning_effort_lock", "idle_unload_s",
))


class SwitchError(Exception):
    def __init__(self, status, message):
        super().__init__(message)
        self.status = status

    def response(self):
        if self.status == 429:
            return {"error": {"type": "rate_limit_error", "code": "admission_full", "message": str(self)}}
        return {"error": {"type": "model_switch_error", "message": str(self)}}


def read_desktop_accent():
    """Read and validate the desktop accent state file.

    Returns a sanitized dict with exactly version, native, color, light or None.
    Bounded binary read of at most 4097 bytes; rejects files larger than 4096.
    Invalid XDG_STATE_HOME (empty or relative) falls back to ~/.local/state.
    """
    xdg = os.environ.get("XDG_STATE_HOME", "")
    if xdg and os.path.isabs(xdg):
        base = Path(xdg)
    else:
        base = Path.home() / ".local" / "state"
    path = base / "ringo-appearance-apply" / "accent.json"
    if not path.is_file():
        path = base / "macos-appearance-apply" / "accent.json"
    try:
        with open(path, "rb") as f:
            raw = f.read(4097)
        if len(raw) > 4096:
            return None
        text = raw.decode("utf-8")
    except (OSError, UnicodeDecodeError):
        return None
    try:
        data = json.loads(text)
    except (json.JSONDecodeError, ValueError, RecursionError):
        return None
    if not isinstance(data, dict):
        return None
    version = data.get("version")
    if type(version) is not int or version != 1:
        return None
    native = data.get("native")
    if not isinstance(native, str) or native not in ACCENT_ALLOWLIST:
        return None
    color = data.get("color")
    light = data.get("light")
    if not isinstance(color, str) or not ACCENT_HEX_RE.fullmatch(color):
        return None
    if not isinstance(light, str) or not ACCENT_HEX_RE.fullmatch(light):
        return None
    return {"version": 1, "native": native, "color": color.lower(), "light": light.lower()}


def selection_path():
    base = Path(os.environ.get("XDG_CONFIG_HOME", str(Path.home() / ".config")))
    if not base.is_absolute():
        raise ValueError("XDG_CONFIG_HOME must be an absolute path")
    return base / "strata/selected-model.json"


def config_path(source, model):
    if not isinstance(model, str) or model not in MODELS:
        raise SwitchError(400, "、".join(MODELS.values()) + " のいずれかを選択してください。")
    return Path(source) / MODEL_CONFIGS.get(model, f"strata-{model}.json")


def choose_config(source, selected=None):
    """Startup honors only a successfully saved, still-installed local model.

    A missing, malformed, retired or no-longer-installed selection falls back
    to the first read_config-validated installed config in FALLBACK_ORDER.
    Nothing is rewritten here; the selection file is only persisted after a
    runtime loads successfully.
    """
    selected = Path(selected) if selected else selection_path()
    try:
        model = json.loads(selected.read_text(encoding="utf-8"))["model"]
        if isinstance(model, str) and model in MODELS:
            path, _ = read_config(source, model)
            return path
    except (OSError, ValueError, KeyError, TypeError, SwitchError):
        pass
    for model in FALLBACK_ORDER:
        try:
            path, _ = read_config(source, model)
            return path
        except SwitchError:
            continue
    raise SwitchError(503, "利用可能なモデルがありません。セットアップを実行してください。")


def _check_magic_header(path, header, error_message):
    with path.open("rb") as stream:
        if stream.read(len(header)) != header:
            raise ValueError(error_message)


def _validate_qwen4_ple(label, ple):
    if ple.stat().st_size != QWEN4_PLE.get(ple.name):
        raise ValueError(f"Qwen4 {label} PLE asset is incomplete or unexpected: {ple.name}")
    _check_magic_header(ple, b"GGUF", f"Qwen4 {label} PLE asset has an invalid header: {ple.name}")


def validate_qwen4_gguf(model, cfg, args, resolve):
    model_name, trunk_name, trunk_bytes = QWEN4_GGUF_MODELS[model]
    if cfg.get("arch") != "qwen4exp_q4_lite" or cfg.get("model_name") != model_name or Path(cfg["exe"]).name != "strata":
        raise ValueError(f"Qwen4 {model_name} requires its q4-lite main engine and model name")
    for flag in ("--pack", "--native", "--native-dense-gguf", "--ple-gguf"):
        if args.count(flag) != 1:
            raise ValueError(f"Qwen4 {model_name} requires --pack, --native, --native-dense-gguf, and --ple-gguf")
    for flag in ("--native", "--native-dense-gguf"):
        trunk = resolve(args[args.index(flag) + 1])
        if trunk.name != trunk_name or trunk.stat().st_size != trunk_bytes:
            raise ValueError(f"Qwen4 {model_name} trunk asset is incomplete or unexpected: {trunk.name}")
        _check_magic_header(trunk, b"GGUF", f"Qwen4 {model_name} trunk GGUF has an invalid header: {trunk.name}")
    _validate_qwen4_ple(model_name, resolve(args[args.index("--ple-gguf") + 1]))


def validate_glimmer_gguf(model, cfg, args, resolve):
    model_name, gguf_name, gguf_bytes = MUSE_GLIMMER_GGUF_MODELS[model]
    if cfg.get("arch") != "muse-glimmer" or cfg.get("model_name") != model_name or Path(cfg["exe"]).name != "strata-glimmer":
        raise ValueError(f"Muse-Glimmer {model_name} requires strata-glimmer engine, arch muse-glimmer, and model name")
    if args.count("--model") != 1:
        raise ValueError(f"Muse-Glimmer {model_name} requires --model")
    main_gguf = resolve(args[args.index("--model") + 1])
    if main_gguf.name != gguf_name or main_gguf.stat().st_size != gguf_bytes:
        raise ValueError(f"Muse-Glimmer {model_name} GGUF asset is incomplete or unexpected: {main_gguf.name}")
    _check_magic_header(main_gguf, b"GGUF", f"Muse-Glimmer {model_name} GGUF has an invalid header: {main_gguf.name}")
    for flag in ("--draft", "--mmproj"):
        if flag in args:
            companion = resolve(args[args.index(flag) + 1])
            if not companion.is_file() or companion.stat().st_size == 0:
                raise ValueError(f"Muse-Glimmer {model_name} {flag} asset is missing or empty: {companion.name}")
            _check_magic_header(companion, b"GGUF", f"Muse-Glimmer {model_name} {flag} has an invalid header: {companion.name}")


def read_config(source, model):
    path = config_path(source, model)
    try:
        cfg = json.loads(path.read_text(encoding="utf-8-sig"))
        if not isinstance(cfg, dict):
            raise ValueError("configuration must be an object")
        cwd = Path(cfg.get("cwd") or source)
        resolve = lambda value: Path(value) if Path(value).is_absolute() else cwd / value
        required = [resolve(cfg["exe"])]
        tokenizer = resolve(cfg["tokenizer"])
        required.extend(tokenizer / name for name in ("vocab.json", "merges.txt", "token_type.json"))
        args = cfg.get("args", [])
        if not isinstance(args, list) or not all(isinstance(arg, str) for arg in args):
            raise ValueError("args must be a string array")
        runtime_policy(cfg)
        idle_unload_seconds(cfg)
        timeout = cfg.get("engine_ready_s")
        if timeout is not None and (isinstance(timeout, bool) or not isinstance(timeout, (int, float)) or
                                    not math.isfinite(timeout) or timeout <= 0):
            raise ValueError("engine_ready_s must be a finite positive number")
        if model in MUSE_GLIMMER_GGUF_MODELS:
            validate_glimmer_gguf(model, cfg, args, resolve)
        else:
            validate_qwen4_gguf(model, cfg, args, resolve)
        required.extend((tokenizer / "chat_template.jinja", tokenizer / "tokenizer.json"))
        prepared = []
        for option in ("--pack", "--native", "--ple-gguf", "--mtp"):
            if option in args:
                value = resolve(args[args.index(option) + 1])
                required.append(value / "index.txt" if option == "--pack" else value)
                if option in ("--pack", "--mtp"):
                    # iq_pack.py publishes native_experts.txt only after all
                    # dense/native preparation completes. GGUF MTP (blk.40)
                    # writes dense.bin/dense.txt/experts.bin/experts.txt.
                    if option == "--pack":
                        names = ("index.txt", "dense.bin", "native_experts.txt")
                    else:
                        names = ("dense.bin", "dense.txt", "experts.bin", "experts.txt")
                    prepared.extend(value / name for name in names)
                if option == "--native":
                    # The engine opens the remaining GGUF shards itself.
                    split = re.fullmatch(r"(.+)-00001-of-([0-9]{5})\.gguf", value.name)
                    if split:
                        count = int(split[2])
                        if not 1 <= count <= 64:
                            raise ValueError("invalid GGUF shard count")
                        required.extend(value.with_name(f"{split[1]}-{number:05d}-of-{count:05d}.gguf")
                                        for number in range(2, count + 1))
        if isinstance(cfg.get("qwen4_mtp"), str) and cfg["qwen4_mtp"]:
            mtp_value = resolve(cfg["qwen4_mtp"])
            required.append(mtp_value)
            prepared.extend(mtp_value / name for name in ("dense.bin", "dense.txt", "experts.bin", "experts.txt"))
        if cfg.get("vision"):
            required.extend(resolve(cfg["vision"][key]) for key in ("exe", "mmproj", "model"))
        if (any(not item.exists() for item in required) or
                any(not item.is_file() or item.stat().st_size == 0 for item in prepared)):
            raise SwitchError(503, "モデルのダウンロードまたは準備が完了していません。")
        # This integration intentionally supports one engine on this host's GPU.
        if cfg.get("replicas"):
            raise ValueError("model switching does not support replica configurations")
        return path, cfg
    except SwitchError:
        raise
    except FileNotFoundError as error:
        raise SwitchError(503, "モデルのセットアップが完了していません。") from error
    except (OSError, ValueError, KeyError, TypeError, IndexError) as error:
        raise SwitchError(503, f"モデル設定を確認できません: {error}") from error


def save_selection(path, model):
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd, temporary = tempfile.mkstemp(prefix=".selected-model-", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            json.dump({"model": model}, stream)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        Path(temporary).unlink(missing_ok=True)


def read_hidden_models(path):
    """Display preferences never affect startup selection or model availability."""
    try:
        with path.open("rb") as stream:
            raw = stream.read(MAX_BODY + 1)
        if len(raw) > MAX_BODY:
            return frozenset()
        data = json.loads(raw)
        if (not isinstance(data, dict) or type(data.get("version")) is not int or data["version"] != 1
                or not isinstance(data.get("hidden"), list)
                or not all(isinstance(model, str) for model in data["hidden"])):
            return frozenset()
        return frozenset(model for model in data["hidden"] if model in MODELS)
    except (OSError, ValueError, TypeError, RecursionError):
        return frozenset()


def save_hidden_models(path, hidden):
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd, temporary = tempfile.mkstemp(prefix=".model-visibility-", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            json.dump({"version": 1, "hidden": [model for model in MODELS if model in hidden]}, stream)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        Path(temporary).unlink(missing_ok=True)


def stop_runtime(engine, vision, final=False):
    # Do not start another model if the old engine cannot release its memory.
    if hasattr(engine, "unload"):
        engine.unload()
    elif hasattr(engine, "close"):
        engine.close()
    if vision is not None:
        (vision.shutdown if final else vision.unload)()


def runtime_policy(cfg):
    """Model-local HTTP limits and requested slots, validated as at server start.

    The engine may reduce its slot count; admission uses its actual batch value.
    Switching must refresh these defaults as well as the engine arguments.
    """
    requested = cfg.get("parallel")
    if requested is None:
        args = cfg.get("args", [])
        requested = next((int(args[args.index(flag) + 1]) for flag in ("--batch", "--slots", "--parallel")
                          if flag in args), 1)
    if isinstance(requested, bool) or not isinstance(requested, int) or not 1 <= requested <= 1024:
        raise ValueError("parallel must be an integer in 1..1024")
    queued = cfg.get("max_queue")
    if queued is not None and (isinstance(queued, bool) or not isinstance(queued, int) or not 0 <= queued <= 4096):
        raise ValueError("max_queue must be an integer in 0..4096")
    timeout = cfg.get("queue_timeout")
    if timeout is not None and (isinstance(timeout, bool) or not isinstance(timeout, (int, float)) or
                                not math.isfinite(timeout) or not .1 <= timeout <= 600):
        raise ValueError("queue_timeout must be finite seconds in 0.1..600")
    if timeout is not None and queued is None:
        raise ValueError("queue_timeout requires max_queue")
    return {"requested_slots": requested, "max_queue": queued,
            "queue_timeout_s": float(timeout) if timeout is not None else None}


def model_fields(service):
    # Optional fields allow the retained Qwen configurations to work with
    # older upstream checkouts while newer families keep isolated fields.
    defaults = {
        "reasoning_budget_configured": False, "idle_unload_s": 0,
        "inkling": False, "hy4": False, "ling32": False, "nemochonk": False, "muse": False, "dsv41": False,
        "think_open": "<think>", "think_end": "</think>", "wrap_up": None,
        "_engine_shape": None, "_component_exe_ref": None, "_launcher_archs": None,
    }
    return {field: (getattr(service, field, defaults.get(field))
                    if field in OPTIONAL_MODEL_FIELDS else getattr(service, field)) for field in MODEL_FIELDS}


def idle_unload_seconds(cfg):
    value = cfg.get("idle_unload_s", 0)
    if (isinstance(value, bool) or not isinstance(value, (int, float)) or
            not math.isfinite(value) or value < 0):
        raise ValueError("idle_unload_s must be finite nonnegative seconds")
    return float(value)


def sync_frontend_family(service):
    if callable(getattr(service, "set_family", None)):
        from serve import frontend
        frontend.use_family(getattr(service, "family", None))


def configure_runtime_family(fresh, active, cfg, namespace=None):
    arch = cfg.get("arch") or "qwen4exp"
    fresh.model_arch = arch
    fresh.reasoning_budget_configured = cfg.get("reasoning_budget_tokens") is not None
    setter = getattr(fresh, "set_family", None)
    if callable(setter):
        try:
            if arch == "qwen4exp_q4_lite":
                setter("qwen4")
            elif arch == "muse-glimmer":
                setter("muse")
            else:
                setter(None)
        finally:
            # set_family also changes the frontend module's effort table. The
            # target is still provisional until selection persistence succeeds.
            sync_frontend_family(active)
    if arch == "muse-glimmer" and namespace and "muse_dialect" in namespace:
        fresh._force_text = namespace["muse_dialect"].force_text


def build_runtime(namespace, service, path, cfg, controller):
    """Reuse upstream factories; defer process startup until it is tracked."""
    ns = namespace
    policy = runtime_policy(cfg)
    ns["lift_reasoning_effort_arg"](cfg)
    tok, template = standard_tokenizer_and_template(ns, path, cfg)
    if isinstance(service.engine, ns["MockEngine"]):
        engine = ns["MockEngine"](tok, "Model switch mock reply.", max_context=service.engine.max_context)
        engine.inkling_engine = False
        engine.muse_engine = (cfg.get("arch") == "muse-glimmer")
        fresh = ns["Service"](engine, tok, template, model_name=cfg["model_name"])
        fresh.config_path = str(path)
        configure_runtime_family(fresh, service, cfg, ns)
        fresh.answer_room = cfg.get("answer_room") is not False
        fresh.idle_unload_s = idle_unload_seconds(cfg)
        fresh.__dict__.update(policy)
        if cfg.get("reasoning_budget_tokens") is not None:
            fresh.reasoning_budget_tokens = cfg["reasoning_budget_tokens"]
        fresh.reasoning_budget({})
        return model_fields(fresh)
    env = ns["child_env"](cfg)
    exe = os.path.abspath(os.path.join(cfg.get("cwd") or ".", cfg["exe"]))
    effort = ns["effort_end_args"](cfg, exe, tok)
    if "start_engine_or_fallback" in ns:
        engine = ns["start_engine_or_fallback"](cfg, exe, effort, env, True, tok)
    else:
        engine = ns["StrataEngine"](exe, ns["engine_args"](cfg) + (effort or []), cwd=cfg.get("cwd"),
                                    log=cfg.get("log"), env=env, lazy=True)
    vision, vision_log = None, None
    controller.track_pending(engine, None)
    try:
        engine.silence_s = ns["engine_silence_s"](cfg)
        if cfg.get("vision"):
            vcfg = {key: (os.path.abspath(os.path.join(cfg.get("cwd") or ".", value))
                         if key in ("exe", "mmproj", "model") else value)
                    for key, value in cfg["vision"].items()}
            vision_log = open(cfg["log"], "a", encoding="utf-8") if cfg.get("log") else None
            vision = ns["Vision"](vcfg, log=vision_log, env=ns["vision_env"](cfg, env), lazy=True)
            # Upstream Vision owns the process but not the passed log handle.
            vision._strata_switch_log = vision_log
            controller.track_pending(engine, vision)
            controller.check_stopping()
            vision.restart()
        controller.check_stopping()
        engine.restart(tries=1)
        controller.check_stopping()
        fresh = ns["Service"](engine, tok, template, model_name=cfg.get("model_name", f"qwen3.8-flash-next-{path.stem[7:]}"),
                              vision=vision, sampling_defaults=ns["sampling_defaults_from_config"](cfg),
                              fit_max_tokens=cfg.get("fit_max_tokens") is True)
        configure_runtime_family(fresh, service, cfg, ns)
        fresh.set_aliases(cfg.get("aliases"))
        qwen4 = cfg.get("arch") == "qwen4exp_q4_lite"
        muse = cfg.get("arch") == "muse-glimmer"
        effort_level = cfg.get("reasoning_effort")
        if qwen4 and effort_level is None:
            effort_level = ns["qwen4_kind"].effort_default(cfg)
        effort_options = {"qwen4": True} if qwen4 else {"muse": True} if muse else {}
        if effort_level is not None:
            defaults = ns["clean_shared_defaults"]({"reasoning_effort": effort_level}, **effort_options)
            fresh.config_effort = defaults.get("reasoning_effort")
        fresh.effort_end = bool(effort)
        for key in ("reasoning_close_retry", "codex_thread_titles", "codex_compaction_cache"):
            setattr(fresh, key, cfg.get(key) is True)
        for key in ("reasoning_budget_tokens", "reasoning_loop_recovery", "repeat_stop_tokens", "tool_call_recovery"):
            if key in cfg:
                setattr(fresh, key, cfg[key])
        if fresh.reasoning_loop_recovery is True:
            fresh.reasoning_loop_recovery = "recover"
        fresh.reasoning_budget({})
        fresh.anthropic_think_unasked = cfg.get("anthropic_thinking", "model") == "model"
        fresh.config_path = str(path)
        fresh.shared_path = str(path.with_suffix("")) + ".shared-settings.json"
        try:
            fresh.shared = ns["clean_shared_defaults"](json.loads(Path(fresh.shared_path).read_text(encoding="utf-8")), **effort_options)
        except (OSError, ValueError):
            fresh.shared = {}
        fresh.answer_room = cfg.get("answer_room") is not False
        fresh.idle_unload_s = idle_unload_seconds(cfg)
        fresh.__dict__.update(policy)
        if getattr(service, "telemetry", None) is not None:
            engine.gpu_busy = lambda: (service.telemetry.snapshot()["now"].get("gpu_util") or 0) >= 10
        return model_fields(fresh)
    except BaseException:
        stop_runtime(engine, vision, final=True)
        if vision_log:
            vision_log.close()
        raise


def standard_tokenizer_and_template(ns, path, cfg):
    """Open the same pack and template as the initial v31 service."""
    tpath = Path(cfg["tokenizer"])
    if not tpath.is_absolute():
        tpath = Path(cfg.get("cwd") or path.parent) / tpath
    tok = ns["_strata_load_tokenizer"](tpath)
    template_path = tpath / "chat_template.jinja"
    template = ns["ChatTemplate"](template_path if template_path.exists() else ns["ROOT"] / "serve/chat_template.jinja")
    return tok, template


class ModelController:
    def __init__(self, service, namespace, source=None, selected=None, builder=None, validator=read_config):
        self.service, self.namespace = service, namespace
        self.default_ready_timeout = namespace.get("_strata_default_engine_ready_s", namespace.get("ENGINE_READY_S", 900.0))
        for field, default in (("requested_slots", max(1, int(getattr(service.engine, "batch", 0) or 0))),
                               ("max_queue", None), ("queue_timeout_s", None)):
            if not hasattr(service, field):
                setattr(service, field, default)
        self.source = Path(source or (Path(service.config_path).parent if service.config_path else namespace["ROOT"]))
        self.selected = Path(selected) if selected else selection_path()
        self.visibility_path = self.selected.with_name("model-visibility.json")
        self.hidden_models = read_hidden_models(self.visibility_path)
        self.builder = builder or (lambda path, cfg: build_runtime(namespace, service, path, cfg, self))
        self.validator = validator
        self.lock = threading.RLock()
        self.requests_done = threading.Condition(self.lock)
        self.active = 0
        self.active_inferences = 0
        self.request_threads = {}
        self.state, self.phase, self.target, self.error = "ready", "idle", None, None
        self.current = next((name for name in MODELS
                             if Path(service.config_path or "").name == config_path(self.source, name).name), None)
        self.generation = 0
        self.pending = None
        self.worker = None
        self.stopping = threading.Event()
        # A batched generation deliberately does not hold Service.fifo. Keep
        # its whole HTTP turn (tools and summaries included) protected from
        # the background idle workers without serializing the engine's slots.
        for name in ("unload", "_vision_idle_down"):
            original = getattr(service, name, None)
            if callable(original):
                setattr(service, name, self._idle_guard(original))

    def _idle_guard(self, original):
        def guarded(*args, **kwargs):
            with self.lock:
                own = self.request_threads.get(threading.get_ident(), 0)
                if self.stopping.is_set() or self.state in ("switching", "releasing") or self.active > own:
                    return "busy"
                if "idle_for" in kwargs:
                    # The worker reads the threshold before entering this
                    # gate. A completed switch may have changed it meanwhile.
                    threshold = getattr(self.service, "idle_unload_s", 0) or 0
                    if threshold <= 0:
                        return "disabled"
                    kwargs["idle_for"] = threshold
                # The upstream idle paths acquire their FIFO without waiting.
                # Holding this lock makes the idle check and unload atomic with
                # HTTP admission, including the gaps between MCP rounds.
                return original(*args, **kwargs)
        return guarded

    def inference_capacity(self):
        return None

    def bootstrap(self):
        """Load a lazily started real engine after the HTTP handler is prepared.

        Keeping construction of the GPU runtime in the worker lets the browser
        select another model even when a saved startup selection cannot load.
        """
        engine_type = self.namespace.get("StrataEngine")
        if engine_type is None or not isinstance(self.service.engine, engine_type):
            return
        if self.current is None or self.service.loaded():
            return
        try:
            self.switch(self.current)
        except SwitchError as error:
            with self.lock:
                self.state, self.error = "error", str(error)

    def check_stopping(self):
        if self.stopping.is_set():
            raise RuntimeError("Strata is stopping")

    def track_pending(self, engine, vision):
        with self.lock:
            self.pending = (engine, vision)
        self.check_stopping()

    def snapshot(self):
        catalog = []
        for model, label in sorted(MODELS.items(), key=lambda item: (item[1].casefold(), item[0])):
            try:
                _, cfg = self.validator(self.source, model)
                installed, reason = True, None
                model_name = cfg.get("model_name")
                args = list(cfg.get("args", [])) + list(cfg.get("user_args", []))
                max_context = next((int(value) for flag, value in reversed(list(zip(args, args[1:])))
                                    if flag in ("--max-context", "--max-ctx", "--ctx", "--capacity")
                                    and isinstance(value, str) and value.isdecimal()), None)
            except SwitchError as error:
                installed, reason, model_name, max_context = False, str(error), None, None
            catalog.append({"id": model, "label": label, "installed": installed, "reason": reason,
                            "model_name": model_name, "max_context": max_context})
        with self.lock:
            for model in catalog:
                model["visible"] = model["id"] not in self.hidden_models
            with self.service.status_lock:
                engine_busy = bool(self.service.status.get("busy") or self.service.status.get("queued"))
            busy = bool(self.active or engine_busy or self.state in ("switching", "releasing"))
            return {"models": catalog, "current": self.current, "state": self.state, "phase": self.phase,
                    "target": self.target, "error": self.error, "generation": self.generation,
                    "busy": busy, "active_requests": self.active,
                    "active_inferences": self.active_inferences, "inference_capacity": self.inference_capacity(),
                    "loaded": self.service.loaded(), "current_name": self.service.model}

    def set_visibility(self, model, visible):
        if not isinstance(model, str) or model not in MODELS or type(visible) is not bool:
            raise SwitchError(400, "有効な model と、表示するかどうかを表す visible（true / false）を指定してください。")
        with self.lock:
            hidden = set(self.hidden_models)
            if visible:
                hidden.discard(model)
            else:
                hidden.add(model)
            try:
                save_hidden_models(self.visibility_path, hidden)
            except OSError as error:
                raise SwitchError(500, "モデルの表示設定を保存できませんでした。再試行してください。") from error
            self.hidden_models = frozenset(hidden)
            return self.snapshot()

    @contextmanager
    def admission(self, inference=False):
        with self.lock:
            # A release holds the same gate as a switch: no request (including
            # tools and context summaries) may allocate while memory is going.
            if self.stopping.is_set() or self.state in ("switching", "releasing"):
                raise SwitchError(503, "モデルのメモリを解放しています。完了後に送信してください。"
                                       if self.state == "releasing" else
                                       "モデルを切り替えています。読み込み完了後に送信してください。")
            if self.state == "error":
                raise SwitchError(503, "モデルを読み込めませんでした。モデルを選択し直してください。")
            capacity = self.inference_capacity() if inference else None
            if capacity is not None and self.active_inferences >= capacity:
                raise SwitchError(429, f"{MODELS[self.current]} は同時に {capacity} 件まで実行できます。完了後に再試行してください。")
            self.active += 1
            if inference:
                self.active_inferences += 1
            thread = threading.get_ident()
            self.request_threads[thread] = self.request_threads.get(thread, 0) + 1
        try:
            yield
        finally:
            with self.lock:
                self.active -= 1
                if inference:
                    self.active_inferences -= 1
                self.request_threads[thread] -= 1
                if not self.request_threads[thread]:
                    del self.request_threads[thread]
                self.requests_done.notify_all()

    def switch(self, model):
        # Validate the fixed ID and all required files before releasing a working model.
        path, cfg = self.validator(self.source, model)
        with self.lock:
            self.check_stopping()
            if self.state in ("switching", "releasing"):
                raise SwitchError(409, "別のモデルへの切り替えまたはメモリ解放が進行中です。完了後に再試行してください。")
            for _rp in getattr(self, '_retained_procs', []):
                if _rp.poll() is None:
                    raise SwitchError(409, "メモリ解放が完了していません。先にメモリ解放を再試行してください。")
            if model == self.current and self.state == "ready" and self.service.loaded():
                return 200
            with self.service.status_lock:
                busy = self.service.status.get("busy") or self.service.status.get("queued")
            if self.active or busy or not self.service.fifo.acquire(blocking=False):
                raise SwitchError(409, "回答・ツールの実行中、または待機中のリクエストがあります。完了後に切り替えてください。")
            self.state, self.phase, self.target, self.error = "switching", "unloading", model, None
            self.worker = threading.Thread(target=self._switch, args=(model, path, cfg), daemon=True,
                                           name="strata-model-switch")
            try:
                self.worker.start()
            except BaseException:
                self.state, self.phase, self.target = "ready", "idle", None
                self.service.fifo.release()
                raise
        return 202

    def _switch(self, model, path, cfg):
        svc = self.service
        old = model_fields(svc)
        old_timeout = self.namespace.get("ENGINE_READY_S", self.default_ready_timeout)
        old_was_loaded = svc.loaded()
        new = None
        try:
            self.check_stopping()
            # A prior failed cleanup must release its target before a retry can
            # start anything else, even though the service still points at old.
            if self.pending:
                stop_runtime(*self.pending, final=True)
                self.pending = None
            stop_runtime(old["engine"], old["vision"])
            self.check_stopping()
            with self.lock:
                self.phase = "loading"
            if "ENGINE_READY_S" in self.namespace:
                self.namespace["ENGINE_READY_S"] = self.default_ready_timeout
                self.namespace["apply_ready_timeout"](cfg)
            new = self.builder(path, cfg)
            self.check_stopping()
            # A persistence failure is a failed switch: retain the previous selection.
            with self.lock:
                self.check_stopping()
                save_selection(self.selected, model)
                svc.__dict__.update(new)
                sync_frontend_family(svc)
                svc.__dict__.pop("_strata_context_compactor", None)
                svc.last_request_at = time.time()
                with svc.status_lock:
                    svc.status = {"busy": False, "queued": 0}
                    svc.rate.clear()
                    svc.last_timings = None
                self.pending = None
                self.current, self.generation = model, self.generation + 1
                self.state, self.phase, self.target = "ready", "idle", None
                if (getattr(svc, "idle_unload_s", 0) or 0) > 0:
                    start_idle = getattr(svc, "start_idle_unload", None)
                    if callable(start_idle):
                        start_idle()
            if old["vision"]:
                try:
                    old["vision"].shutdown()
                    log = getattr(old["vision"], "_strata_switch_log", None)
                    if log:
                        log.close()
                except Exception as cleanup_error:
                    print(f"[strata] old vision cache cleanup: {cleanup_error}", flush=True)
            print(f"[strata] selected model: {MODELS[model]}", flush=True)
        except BaseException as error:
            if "ENGINE_READY_S" in self.namespace:
                self.namespace["ENGINE_READY_S"] = old_timeout
            failure = f"{MODELS[model]} の読み込みに失敗しました: {error}"
            print(f"[strata] {failure}", flush=True)
            try:
                pending = (new["engine"], new["vision"]) if new else self.pending
                if pending:
                    stop_runtime(*pending, final=True)
                    log = getattr(pending[1], "_strata_switch_log", None)
                    if log:
                        log.close()
                with self.lock:
                    self.pending = None
                    self.phase = "rollback"
                if not self.stopping.is_set() and not old_was_loaded:
                    # At lazy startup there is no working previous engine to
                    # restore. Retrying the same failed model would only hold
                    # the UI busy and repeat the initial allocation failure.
                    with self.lock:
                        svc.__dict__.update(old)
                        sync_frontend_family(svc)
                        self.state = "error"
                        self.error = failure + " モデルを選択し直してください。"
                elif not self.stopping.is_set():
                    self.track_pending(old["engine"], old["vision"])
                    if old["vision"] and not old["vision"].alive():
                        old["vision"].restart()
                    self.check_stopping()
                    if hasattr(old["engine"], "restart") and not old["engine"].alive():
                        old["engine"].restart(tries=1)
                    with self.lock:
                        svc.__dict__.update(old)
                        sync_frontend_family(svc)
                        self.pending = None
                        self.state = "ready"
                        self.error = failure + " 前のモデルに戻しました。"
            except BaseException as rollback_error:
                with self.lock:
                    self.state = "error"
                    self.error = failure + f" 前のモデルの復元にも失敗しました: {rollback_error}"
            finally:
                with self.lock:
                    self.phase, self.target = "idle", None
        finally:
            svc.fifo.release()

    def release_memory(self):
        """Free the loaded model's RAM/VRAM without losing the service object.

        Asynchronous like switch(): a worker performs the unload so the GET
        snapshot stays responsive and the lock is never held during the slow
        stop. The engine and vision objects stay attached to the service, so
        the next request reloads through upstream ensure_loaded(). Nothing is
        persisted here: the selection, config and conversation all survive.
        Every accepted release returns 202 and starts a worker, even when
        loaded=False, because engine.ended does not prove the process exited
        and a vision encoder may remain.
        """
        with self.lock:
            if self.stopping.is_set():
                raise SwitchError(503, "Strata は停止中です。")
            if self.state in ("switching", "releasing"):
                raise SwitchError(409, "モデルの切り替えまたはメモリ解放が進行中です。完了後に再試行してください。")
            with self.service.status_lock:
                busy = self.service.status.get("busy") or self.service.status.get("queued")
            if self.active or busy or not self.service.fifo.acquire(blocking=False):
                raise SwitchError(409, "回答・ツールの実行中、または待機中のリクエストがあります。完了後に解放してください。")
            # Save exact prior state for restore on worker construction/start failure.
            old_state, old_phase, old_target, old_error, old_worker = (
                self.state, self.phase, self.target, self.error, self.worker)
            self.state, self.phase, self.target = "releasing", "unloading", None
            try:
                self.worker = threading.Thread(target=self._release, daemon=True,
                                               name="strata-memory-release")
                self.worker.start()
            except BaseException:
                # Nothing was unloaded: restore the exact prior state so the
                # user can retry immediately. Do not change an existing error
                # to ready merely because starting a thread failed.
                self.state, self.phase, self.target, self.error, self.worker = (
                    old_state, old_phase, old_target, old_error, old_worker)
                self.service.fifo.release()
                raise SwitchError(503, "メモリ解放ワーカーを起動できませんでした。再試行してください。")
        return 202

    def _release(self):
        svc = self.service
        try:
            self.check_stopping()
            # --- Handle pending (separate failed-target or current retry) ---
            pending = self.pending
            if pending:
                # Distinguish separate retired target from current runtime.
                is_current = (pending[0] is svc.engine and pending[1] is svc.vision)
                # Capture process refs from pending BEFORE any cleanup.
                p_engine_proc = getattr(pending[0], "proc", None)
                p_vision_proc = getattr(pending[1], "proc", None) if pending[1] else None
                # Retain in controller state so close() and retries can find them.
                retained = getattr(self, "_retained_procs", None)
                if retained is None:
                    retained = []
                    self._retained_procs = retained
                for proc in (p_engine_proc, p_vision_proc):
                    if proc is not None and proc not in retained:
                        retained.append(proc)
                # Kill/wait any retained procs that are still running before proceeding.
                for proc in list(retained):
                    if proc.poll() is None:
                        try:
                            proc.kill()
                        except OSError:
                            pass
                        proc.wait(timeout=10)
                # Verify all retained procs exited.
                for proc in list(retained):
                    if proc.poll() is None:
                        with self.lock:
                            self.state, self.phase, self.target = "error", "idle", None
                            self.error = "残留プロセスが終了を拒否しています。"
                        return
                # All retained procs confirmed exited; clear them.
                self._retained_procs = []
                # Clean pending: final=True only for separate retired target
                # (deletes its vision disk cache); final=False for current retry
                # (preserves current vision cache).
                try:
                    stop_runtime(*pending, final=not is_current)
                    if not is_current:
                        log = getattr(pending[1], "_strata_switch_log", None) if pending[1] else None
                        if log:
                            log.close()
                except BaseException as cleanup_error:
                    with self.lock:
                        self.state, self.phase, self.target = "error", "idle", None
                        self.error = f"解放前の残留プロセスのクリーンアップに失敗しました: {cleanup_error}"
                    return
                with self.lock:
                    self.pending = None
            # --- Track current engine/vision as pending for shutdown safety ---
            with self.lock:
                self.pending = (svc.engine, svc.vision)
            # Capture process references BEFORE unload for post-exit verification.
            engine_proc = getattr(svc.engine, "proc", None)
            vision_proc = getattr(svc.vision, "proc", None) if svc.vision else None
            # Retain current procs in controller state.
            retained = getattr(self, "_retained_procs", None)
            if retained is None:
                retained = []
                self._retained_procs = retained
            for proc in (engine_proc, vision_proc):
                if proc is not None and proc not in retained:
                    retained.append(proc)
            # Reject an engine with no supported unload/close.
            if not hasattr(svc.engine, "unload") and not hasattr(svc.engine, "close"):
                raise RuntimeError("エンジンに unload/close が実装されていません")
            # Use normal engine.unload() so engine.unloaded=True and spawn is
            # retained for upstream reload. Vision uses unload (not shutdown)
            # to preserve the vision disk cache.
            stop_runtime(svc.engine, svc.vision, final=False)
            # Verify processes actually exited; !engine.alive alone is insufficient.
            if engine_proc is not None and engine_proc.poll() is None:
                raise RuntimeError("エンジンプロセスがまだ終了していません")
            if vision_proc is not None and vision_proc.poll() is None:
                raise RuntimeError("ビジョンプロセスがまだ終了していません")
            # Also check alive() where available as additional guard.
            if hasattr(svc.engine, "alive") and svc.engine.alive():
                raise RuntimeError("エンジンがまだ稼働しています")
            if svc.vision is not None and hasattr(svc.vision, "alive") and svc.vision.alive():
                raise RuntimeError("ビジョンがまだ稼働しています")
            # All procs confirmed exited; clear retained list.
            self._retained_procs = []
            # Observe stopping before publishing success/ready; shutdown must
            # not resurrect readiness. Check under the same lock as publication.
            with self.lock:
                if self.stopping.is_set():
                    # Shutdown raced in; do not publish ready.
                    self.state, self.phase, self.target = "error", "idle", None
                    self.error = "Strata は停止中です。"
                    return
                # Do not clear pending before successful cleanup is confirmed.
                self.pending = None
                svc.vision_held = False
                with svc.status_lock:
                    svc.status = {"busy": False, "queued": 0}
                    svc.rate.clear()
                    svc.last_timings = None
                # Keep loaded false: nothing may load again until the user
                # sends a message (upstream ensure_loaded reloads then).
                self.state, self.phase, self.target, self.error = "ready", "idle", None, None
            print("[strata] RAM・VRAM を解放しました。次の送信で自動的に再読み込みします", flush=True)
        except BaseException as error:
            failure = f"メモリの解放に失敗しました: {error}"
            print(f"[strata] {failure}", flush=True)
            # Never roll back by reloading and never start another model: the
            # user sees the Japanese error and can retry the release to free
            # whatever is still held. error+loaded=False retry must work.
            with self.lock:
                self.state, self.phase, self.target = "error", "idle", None
                self.error = failure + " 再試行するか、モデルを選択し直してください。"
        finally:
            svc.fifo.release()

    def close(self):
        with self.lock:
            self.stopping.set()
            with self.service.status_lock:
                # Stop requests already inside an MCP/tool round as well as
                # engine generations. No subsequent round may reload the model.
                for cancel in getattr(self.service, "active_cancels", ()):
                    cancel.set()
        # A constructor can be waiting for READY. Kill tracked pending and
        # retained process objects so they exit their read, and repeat to
        # cover the tiny pre-spawn race.
        deadline = time.monotonic() + 30
        while self.worker and self.worker.is_alive() and time.monotonic() < deadline:
            with self.lock:
                pending = self.pending
                retained = list(getattr(self, "_retained_procs", []))
            # Kill pending components.
            for component in pending or ():
                proc = getattr(component, "proc", None)
                if proc is not None and proc.poll() is None:
                    try:
                        proc.kill()
                    except OSError:
                        pass
            # Kill retained process objects (may include procs whose component
            # already cleared .proc due to VisionEncoder.close()).
            for proc in retained:
                if proc.poll() is None:
                    try:
                        proc.kill()
                    except OSError:
                        pass
            self.worker.join(timeout=0.1)
        # If the worker is STILL alive after bounded 30s, do not concurrently
        # call stop_runtime on its objects; raise instead.
        if self.worker and self.worker.is_alive():
            raise RuntimeError("メモリ解放ワーカーが 30 秒以内に終了しませんでした")
        with self.requests_done:
            while self.active and time.monotonic() < deadline:
                # A handler admitted just before stopping may only now have
                # registered its upstream cancellation event.
                with self.service.status_lock:
                    for cancel in getattr(self.service, "active_cancels", ()):
                        cancel.set()
                self.requests_done.wait(timeout=min(.1, max(0, deadline - time.monotonic())))
            if self.active:
                raise RuntimeError("実行中のリクエストが 30 秒以内に終了しませんでした")
        # Worker has exited (or no worker). Kill/wait any still-running retained
        # procs with bounded timeout before final cleanup.
        for _rp in list(getattr(self, '_retained_procs', [])):
            if _rp.poll() is None:
                try:
                    _rp.kill()
                except OSError:
                    pass
                _rp.wait(timeout=10)
        # Worker has exited. Do not clear pending before successful cleanup.
        # Clean separate pending (not current) with final=True.
        if self.pending and self.pending != (self.service.engine, self.service.vision):
            stop_runtime(*self.pending, final=True)
            self.pending = None
        # Final cleanup of current runtime.
        stop_runtime(self.service.engine, self.service.vision, final=True)
        self.pending = None
        # Verify retained procs are actually exited; retain unresolved on failure.
        retained = getattr(self, "_retained_procs", [])
        unresolved = [proc for proc in retained if proc.poll() is None]
        if unresolved:
            self._retained_procs = unresolved
            raise RuntimeError("一部の解放プロセスがまだ終了していません")
        self._retained_procs = []
        # Preserve final vision cache/log cleanup.
        log = getattr(self.service.vision, "_strata_switch_log", None)
        if log:
            log.close()


def wrap_handler(base, controller, bad_body):
    class ModelHandler(base):
        def _model_json(self, status, payload):
            body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            close_unread = status >= 400 and not getattr(self, "body_read", False)
            if close_unread:
                # Admission may reject before reading a large prompt. Do not
                # interpret that unread body as another keep-alive request.
                self.close_connection = True
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Content-Length", str(len(body)))
            if status == 429:
                self.send_header("Retry-After", "1")
            if close_unread:
                self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if urlsplit(self.path).path.rstrip("/") != "/strata/models":
                return super().do_GET()
            if not self._authorized():
                return
            if self._foreign_origin():
                return self._model_json(403, SwitchError(403, "モデルは Strata の画面からのみ参照できます。").response())
            payload = controller.snapshot()
            payload["desktop_accent"] = read_desktop_accent()
            return self._model_json(200, payload)

        def _json_object(self):
            # Shared bounded reader: chunked or Content-Length, MAX_BODY cap,
            # timeout and truncation all surface as SwitchError.
            timeout = self.connection.gettimeout()
            self.connection.settimeout(5)
            self.body_read = True
            try:
                if self._chunked():
                    data = self._read_chunked(MAX_BODY)
                else:
                    size = int(self.headers.get("Content-Length", "0"))
                    if not 0 <= size <= MAX_BODY:
                        self.close_connection = True
                        raise SwitchError(413, "モデル選択のリクエストが長すぎます。")
                    data = self.rfile.read(size)
                    if len(data) != size:
                        raise SwitchError(400, "リクエスト本文を読み取れませんでした。")
                payload = json.loads(data)
                if not isinstance(payload, dict):
                    raise SwitchError(400, "JSON オブジェクトを送信してください。")
                return payload
            except (ValueError, UnicodeError, RecursionError) as error:
                raise SwitchError(400, "有効な JSON を送信してください。") from error
            except TimeoutError as error:
                self.close_connection = True
                raise SwitchError(408, "モデル選択の送信がタイムアウトしました。") from error
            finally:
                self.connection.settimeout(timeout)

        def _model_body(self):
            payload = self._json_object()
            if set(payload) != {"model"}:
                raise SwitchError(400, "model を含む JSON オブジェクトを送信してください。")
            return payload["model"]

        def _release_body(self):
            # No path, config or model field is ever accepted here: the body
            # must be exactly the empty JSON object.
            if self._json_object():
                raise SwitchError(400, "空の JSON オブジェクトを送信してください。")

        def do_POST(self):
            path = urlsplit(self.path).path.rstrip("/")
            try:
                if path == "/strata/models/visibility":
                    if not self._authorized() or not self._own_page("the model visibility can be changed"):
                        return
                    payload = self._json_object()
                    if set(payload) != {"model", "visible"}:
                        raise SwitchError(400, "model と visible を含む JSON オブジェクトを送信してください。")
                    return self._model_json(200, controller.set_visibility(payload["model"], payload["visible"]))
                if path == "/strata/models":
                    if not self._authorized() or not self._own_page("the model can be selected"):
                        return
                    status = controller.switch(self._model_body())
                    return self._model_json(status, controller.snapshot())
                if path == "/strata/memory/release":
                    # Deliberately outside controller.admission(): the release
                    # itself would count as an active request and deadlock.
                    if not self._authorized() or not self._own_page("the model memory can be released"):
                        return
                    self._release_body()
                    status = controller.release_memory()
                    return self._model_json(status, controller.snapshot())
                guarded = path.startswith(("/v1/", "/slots/")) or path in ("/load", "/unload", "/config", "/settings")
                if guarded:
                    if not self._authorized():
                        return
                    with controller.admission(inference=path in INFERENCE_PATHS):
                        return super().do_POST()
                return super().do_POST()
            except SwitchError as error:
                self._model_json(error.status, error.response())
            except bad_body as error:
                self._model_json(error.status, {"error": {"message": str(error)}})

    return ModelHandler


def patch_startup_tokenizer(source):
    """Delegate before the upstream startup frame allocates Python vocab/merge tables."""
    old = r'''        import strata_tokenizer as ST
        vocab = json.loads((tpath / "vocab.json").read_text(encoding="utf-8"))
        tokens = [None] * len(vocab)
        for t, i in vocab.items():
            tokens[i] = t
        merges = (tpath / "merges.txt").read_text(encoding="utf-8").split("\n")
        types = json.loads((tpath / "token_type.json").read_text())
        try:                                            # the pack's pre-tokenizer name and special ids
            tcfg = json.loads((tpath / "tokenizer.json").read_text(encoding="utf-8"))
        except (OSError, ValueError):
            pass
        try:
            tok = ST.Tokenizer(tokens, merges, types, tcfg.get("pre") or "qwen35", tcfg.get("special_ids") or None)
        except ST.UnknownPreTokenizer as e:             # a model with its own splitting rule: stop here, never split with another's
            ap.error(f"the model's tokenizer ({tpath}): {e}")
'''
    # Recent servers pass the pack's normalizer and infer the architecture from its pre-tokenizer.
    current = old.replace('tcfg.get("special_ids") or None)',
                          'tcfg.get("special_ids") or None, normalizer=tcfg.get("normalizer"))')
    # 0.2.37 skips blank lines when reading merges.txt.
    filtered_merges = current.replace(
        'merges = (tpath / "merges.txt").read_text(encoding="utf-8").split("\\n")',
        'merges = [m for m in (tpath / "merges.txt").read_text(encoding="utf-8").split("\\n") if m]       # (a blank line is no merge)',
    )
    for block in (filtered_merges, current, old):
        if source.count(block) == 1:
            return source.replace(block, '        tok = _strata_load_tokenizer(tpath)\n'
                                         '        tcfg = {"pre": tok.pre}\n', 1)
    raise RuntimeError("Strata native tokenizer integration needs an update: pack loading changed upstream")


def patch_shutdown(source):
    """Close the selected runtime, retaining upstream drain and ready-file cleanup."""
    old = '''closers = [httpd.shutdown, getattr(engine, "close", None), vision.shutdown if vision else None,
                   hub.close if hub is not None else None]'''
    new = '''closers = [httpd.shutdown, svc._strata_models.close,
                   hub.close if hub is not None else None]'''
    # 0.2.15's serve/server.py writes this assignment without spaces around "=".
    # Allow only the assignment's horizontal whitespace to differ; the closer
    # expressions themselves must still match exactly, so an added, removed or
    # reordered closer keeps failing closed here. Everything else in main(),
    # including upstream's svc.begin_drain() and the ready-file cleanup, is left
    # untouched because only this statement is replaced.
    left, right = (part.strip() for part in old.split("=", 1))
    closers = re.compile(re.escape(left) + r'[ \t]*=[ \t]*' + re.escape(right))
    if len(closers.findall(source)) != 1:
        raise RuntimeError("Strata model-switch integration needs an update: shutdown changed upstream")
    source = closers.sub(lambda match: new, source, count=1)
    # 0.1.45.3 added a surrounding try/finally to remove its ready file. Match
    # the complete force-stop operation at either indentation without moving it
    # outside upstream's cleanup block.
    kill = re.compile(r'(?m)^(?P<indent> +)if getattr\(engine, "proc", None\):\n'
                      r'(?P=indent)    engine\.proc\.kill\(\)')
    if len(kill.findall(source)) != 1:
        raise RuntimeError("Strata model-switch integration needs an update: force stop changed upstream")
    source = kill.sub(lambda match: match.group(0).replace("engine", "svc.engine"), source, count=1)
    # The new optional cache release must observe the process that was killed,
    # which can differ from the engine main() originally started.
    drop = "cache_drop.drop_after_exit(engine)"
    if source.count(drop) > 1:
        raise RuntimeError("Strata model-switch integration needs an update: cache release changed upstream")
    source = source.replace(drop, "cache_drop.drop_after_exit(svc.engine)", 1)
    return source


def install_idle_unload_policy(service_class):
    """Start the existing idle worker at most once as model policies change."""
    if getattr(service_class, "_strata_idle_policy_wrapped", False):
        return
    original = getattr(service_class, "start_idle_unload", None)
    if not callable(original):
        return

    def start(service):
        lock = service.__dict__.setdefault("_strata_idle_start_lock", threading.Lock())
        with lock:
            if (getattr(service, "_strata_idle_unload_started", False) or
                    not getattr(service, "idle_unload_s", 0) or not hasattr(service.engine, "unload")):
                return
            original(service)
            service._strata_idle_unload_started = True

    service_class.start_idle_unload = start
    service_class._strata_idle_policy_wrapped = True



def install(namespace, load_tokenizer):
    """Install last among make_handler wrappers, before the static asset wrapper."""
    namespace = namespace["main"].__globals__ if callable(namespace.get("main")) else namespace
    if namespace.get("_strata_model_switching"):
        return
    if namespace.get("Service"):
        install_idle_unload_policy(namespace["Service"])
    namespace.setdefault("_strata_default_engine_ready_s", namespace.get("ENGINE_READY_S", 900.0))
    # 0.2.11 moved the startup body into _main; main only holds the lease and the console.
    original_main = namespace["_main" if callable(namespace.get("_main")) else "main"]
    source = patch_shutdown(textwrap.dedent(inspect.getsource(original_main)))
    source = patch_startup_tokenizer(source)
    namespace["_strata_load_tokenizer"] = load_tokenizer
    original_factory = namespace["make_handler"]

    def make_handler(service):
        controller = ModelController(service, namespace)
        service._strata_models = controller
        handler = wrap_handler(original_factory(service), controller, namespace["BadBody"])
        controller.bootstrap()
        return handler

    filename = original_main.__code__.co_filename + " [model-switch shutdown]"
    linecache.cache[filename] = (len(source), None, source.splitlines(keepends=True), filename)
    exec(compile(source, filename, "exec"), namespace)
    namespace["make_handler"] = make_handler
    namespace["_strata_model_switching"] = True


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--choose-config":
        try:
            print(choose_config(sys.argv[2]))
        except SwitchError as error:
            print(f"[strata] {error}", file=sys.stderr)
            raise SystemExit(1)
    else:
        raise SystemExit("Usage: model-switching.py --choose-config SOURCE_DIRECTORY")
