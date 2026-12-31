"""Browser-only automatic context compaction around upstream generation.

The upstream parser, validation, SSE handling and MCP execution remain in use.
Compaction starts inside the streamed iterator, after a client cancellation
watch has started. Its summaries therefore share the normal generation queue,
heartbeats and Stop behavior instead of blocking before the SSE response.
"""

import inspect
import linecache
import textwrap
import threading
import uuid


REQUEST_FLAG = "strata_context_compaction"
HANDOFF_FLAG = "strata_context_handoff"
CHAT_FIELD = "strata_chat_id"
_factory_lock = threading.Lock()


def replace_once(source, old, new, label):
    if source.count(old) != 1:
        raise RuntimeError(f"Strata context integration needs an update: {label} changed upstream")
    return source.replace(old, new, 1)


def patch_handler(source):
    prepare_legacy = '            ids, thinking, max_new = svc.prepare(messages, tools, kw, max_new, force=force, req=req, cancel=cancel)'
    prepare_modern = (
        '            # #12326: standalone NemoChonk engines do not implement logit_bias, so keeping tools in the prompt under\n'
        '            # tool_choice="none" leaves nothing to ban [TOOL_CALLS] while parse_tools=False dumps raw markup as text.\n'
        '            prompt_tools = None if (no_tools and getattr(svc, "nemochonk", False) and not svc._supports_logit_bias()) else tools\n'
        '            ids, thinking, max_new = svc.prepare(messages, prompt_tools, kw, max_new, force=force, req=req, cancel=cancel)'
    )
    prepare_block = prepare_modern if prepare_modern in source else prepare_legacy
    old = f'''            cancel = threading.Event()
            self._watch_client(cancel)                       # #430 #431 (#1999: before prepare, which can take long)
{prepare_block}
            _debug_req("openai", req, messages, tools, max_new, thinking, len(ids))
            run = run_with_mcp(svc, svc.mcp, messages, tools, kw, ids, thinking, max_new, max_req, req, cancel,
                               {{t["name"] for t in extra}}) if use_mcp else None'''
    else_prepare = (
        '                prompt_tools = None if (no_tools and getattr(svc, "nemochonk", False) and not svc._supports_logit_bias()) else tools\n'
        '                ids, thinking, max_new = svc.prepare(messages, prompt_tools, kw, max_new, force=force, req=req, cancel=cancel)'
        if prepare_block is prepare_modern else
        '                ids, thinking, max_new = svc.prepare(messages, tools, kw, max_new, force=force, req=req, cancel=cancel)'
    )
    new = f'''            cancel = threading.Event()
            self._watch_client(cancel)                       # #430 #431 (#1999: before prepare, which can take long)
            if req.get("strata_context_compaction") is True:
                if not self._own_page("automatic context compaction can be used"):
                    return
                _strata_context_validate_chat_id(req.get("strata_chat_id"))
                ids, thinking = [], kw.get("enable_thinking", True) is not False
                run = _strata_context_run(svc, req, messages, tools, kw, max_req, cancel,
                                          use_mcp, {{t["name"] for t in extra}} if use_mcp else set(), force)
            else:
{else_prepare}
                _debug_req("openai", req, messages, tools, max_new, thinking, len(ids))
                run = run_with_mcp(svc, svc.mcp, messages, tools, kw, ids, thinking, max_new, max_req, req, cancel,
                                   {{t["name"] for t in extra}}) if use_mcp else None'''
    source = replace_once(source, old, new, "initial OpenAI preparation")
    return replace_once(source,
        '''            if validator is not None:
                chunks = structured_chunks(chunks, validator)''',
        '''            if validator is not None:
                chunks = (_strata_context_structured_chunks(chunks, validator)
                          if req.get("strata_context_handoff") is True else structured_chunks(chunks, validator))''',
        "opt-in structured context events")


def patch_loop(source):
    old = '''        try:
            ids, thinking, max_new = svc.prepare(messages, tools, kw, max_req, cancel=cancel)
        except ClientGone:                                      # #1999: the client left while a picture was prepared
            done = {**done, "finish": "cancel"}
            break'''
    new = '''        if sampling.get("strata_context_compaction") is True:
            messages = yield from _strata_context_compact(svc, messages, tools, kw, max_req, sampling, cancel)
            if cancel.is_set():
                done = {**done, "finish": "cancel"}
                break
        try:
            ids, thinking, max_new = svc.prepare(messages, tools, kw, max_req, cancel=cancel)
        except ClientGone:                                      # #1999: the client left while a picture was prepared
            done = {**done, "finish": "cancel"}
            break'''
    return replace_once(source, old, new, "MCP round preparation")


def patch_chunks(source):
    # 0.2.16 delays the assistant role until the first streamed event.
    role = "            yield from first()\n" if '        elif kind == "mcp":\n            yield from first()\n' in source else ""
    old = '''        elif kind == "mcp":
''' + role + '''            c = chunk({})
            c["strata_mcp"] = x
            yield c'''
    new = old + '''
        elif kind == "context":
''' + role + '''            c = chunk({})
            c["strata_context"] = x
            yield c'''
    return replace_once(source, old, new, "context streaming events")


def _compile(namespace, original, source, label):
    # mcp-rounds.py subsequently inspects the patched loop. Registering source
    # also keeps tracebacks meaningful and makes integration order explicit.
    filename = original.__code__.co_filename + f" [context {label}]"
    linecache.cache[filename] = (len(source), None, source.splitlines(keepends=True), filename)
    exec(compile(source, filename, "exec"), namespace)


def validate_chat_id(value):
    try:
        if not isinstance(value, str) or str(uuid.UUID(value)) != value:
            raise ValueError
    except (ValueError, AttributeError):
        raise ValueError("strata_chat_id must be a canonical UUID") from None


def install(namespace, compactor_factory):
    """Install before other make_handler wrappers and mcp-rounds.install().

    factory(svc, original_prepare) supplies an object whose compact() is a
    generator, yields upstream-style event tuples, and returns new messages.
    """
    namespace = namespace["main"].__globals__ if callable(namespace.get("main")) else namespace
    if namespace.get("_strata_context_integration"):
        return

    # Resolve and check every source anchor before changing live functions.
    patches = []
    for name, patch in (("make_handler", patch_handler), ("run_with_mcp", patch_loop),
                        ("openai_chunks", patch_chunks)):
        original = namespace[name]
        source = patch(textwrap.dedent(inspect.getsource(original)))
        compile(source, "<strata-context-check>", "exec")
        patches.append((original, source, name))

    def compact(svc, messages, tools, kw, max_req, req, cancel, force=None):
        try:
            with _factory_lock:
                compactor = getattr(svc, "_strata_context_compactor", None)
                if compactor is None:
                    compactor = compactor_factory(svc, svc.prepare)
                    svc._strata_context_compactor = compactor
            options = {"max_new": max_req, "force": force, "namespace": req.get(CHAT_FIELD, "")}
            # Keep the ordinary call contract and payload unchanged. Only an
            # explicit opt-in requests the actual compacted API messages.
            if req.get(HANDOFF_FLAG) is True:
                options["handoff"] = True
            return (yield from compactor.compact(messages, tools, kw, cancel, **options))
        except Exception as error:
            # Ordinary errors must close the progress indicator and be handled
            # by upstream's streamed JSON error response. GeneratorExit and
            # cancellation never become a misleading compaction failure.
            if cancel.is_set():
                return messages
            yield "context", {"event": "error", "message": str(error)}
            if isinstance(error, (ValueError, namespace["EngineDied"])):
                raise
            raise ValueError(f"自動コンテキスト圧縮: {error}") from error

    def run(svc, req, messages, tools, kw, max_req, cancel, use_mcp, mcp_names, force=None):
        messages = yield from compact(svc, messages, tools, kw, max_req, req, cancel, force)
        if cancel.is_set():
            yield "done", {"finish": "cancel", "completion_tokens": 0, "prompt_tokens": 0,
                           "reused": 0, "timings": None}
            return
        try:
            ids, thinking, max_new = svc.prepare(messages, tools, kw, max_req, force=force, req=req, cancel=cancel)
        except namespace["ClientGone"]:                         # #1999: the client left while a picture was prepared
            yield "done", {"finish": "cancel", "completion_tokens": 0, "prompt_tokens": 0,
                           "reused": 0, "timings": None}
            return
        namespace["_debug_req"]("openai", req, messages, tools, max_new, thinking, len(ids))
        if use_mcp:
            yield from namespace["run_with_mcp"](svc, svc.mcp, messages, tools, kw, ids, thinking,
                max_new, max_req, req, cancel, mcp_names)
        else:
            for kind, value in svc.run(ids, thinking, tools, max_new, req, cancel, force=force):
                if kind == "done":
                    value = {**value, "prompt_tokens": len(ids)}
                yield kind, value

    def structured_context_chunks(chunks, validator):
        # Upstream buffers structured output and returns only its validated
        # content, dropping intermediate metadata. Relay context-only chunks
        # for opt-in callers without releasing any unvalidated model text.
        pending = []

        def input_chunks():
            try:
                for chunk in chunks:
                    if chunk is not None and "strata_context" in chunk:
                        pending.append(chunk)
                        yield None
                    else:
                        yield chunk
            finally:
                chunks.close()

        validated = namespace["structured_chunks"](input_chunks(), validator)
        try:
            for chunk in validated:
                while pending:
                    yield pending.pop(0)
                yield chunk
        finally:
            validated.close()

    namespace["_strata_context_compact"] = compact
    namespace["_strata_context_run"] = run
    namespace["_strata_context_validate_chat_id"] = validate_chat_id
    namespace["_strata_context_structured_chunks"] = structured_context_chunks
    for original, source, label in patches:
        _compile(namespace, original, source, label)
    namespace["_strata_context_integration"] = True
