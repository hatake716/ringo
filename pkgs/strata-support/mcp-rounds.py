"""Allow an explicit MCP max_rounds=0 to continue until the model finishes.

Only the round-count guard changes. The upstream tool loop remains responsible
for cancellation, tool deadlines, context capacity and generation limits.
"""

from functools import wraps
import inspect
import textwrap


ROUND_GUARD = "if run_them and rounds >= max_rounds:"
UNLIMITED_GUARD = "if run_them and max_rounds > 0 and rounds >= max_rounds:"
ROUND_GUARDS = (
    (ROUND_GUARD, UNLIMITED_GUARD),
    # 0.2.7 runs a final answer with tools disabled after the last tool round.
    ("if rounds >= max_rounds:", "if max_rounds > 0 and rounds >= max_rounds:"),
)


def settings_wrapper(original):
    @wraps(original)
    def settings_from(cfg):
        block = cfg.get("mcp")
        # bool, float zero and malformed settings retain upstream validation.
        # Removing only this field lets upstream validate every other option.
        if isinstance(block, dict) and type(block.get("max_rounds")) is int and block["max_rounds"] == 0:
            remaining = {key: value for key, value in block.items() if key != "max_rounds"}
            return {**original({**cfg, "mcp": remaining}), "max_rounds": 0}
        return original(cfg)

    return settings_from


def patch_loop(source):
    """Fail at startup if an upstream change makes this small patch ambiguous."""
    matches = [(old, new) for old, new in ROUND_GUARDS if source.count(old) == 1]
    if len(matches) != 1 or sum(source.count(old) for old, _ in ROUND_GUARDS) != 1:
        raise RuntimeError("Strata MCP tool-loop guard changed; review the unlimited-rounds integration")
    old, new = matches[0]
    return source.replace(old, new, 1)


def install(namespace):
    """Install against the server globals after runpy and before server.main()."""
    namespace = namespace["main"].__globals__ if callable(namespace.get("main")) else namespace
    if namespace.get("_strata_unlimited_mcp_rounds"):
        return namespace["run_with_mcp"]
    original_loop = namespace["run_with_mcp"]
    source = patch_loop(textwrap.dedent(inspect.getsource(original_loop)))
    settings_globals = namespace["hub_from_config"].__globals__
    wrapped_settings = settings_wrapper(settings_globals["settings_from"])
    # Recompile the original function in its original module globals: all its
    # helpers, exception types and event handling continue to be upstream's.
    code = compile(source, original_loop.__code__.co_filename + " [unlimited MCP rounds]", "exec")
    exec(code, namespace)
    settings_globals["settings_from"] = wrapped_settings
    namespace["_strata_unlimited_mcp_rounds"] = True
    return namespace["run_with_mcp"]
