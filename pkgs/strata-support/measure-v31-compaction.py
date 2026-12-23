"""Compare preprocessing in fresh processes with the installed v31 pack and a scripted engine."""

import argparse
from array import array
import gc
import importlib.util
import json
from pathlib import Path
import resource
from statistics import median
import sys
import tempfile
import threading
from time import perf_counter


def pss_mib():
    with open("/proc/self/smaps_rollup") as rollup:
        return int(next(line.split()[1] for line in rollup if line.startswith("Pss:"))) / 1024


def python_tokenizer(directory):
    from strata_tokenizer import Tokenizer

    vocab = json.loads((directory / "vocab.json").read_text())
    tokens = [None] * len(vocab)
    for token, index in vocab.items():
        tokens[index] = token
    config = json.loads((directory / "tokenizer.json").read_text())
    return Tokenizer(tokens, (directory / "merges.txt").read_text().split("\n"),
                     json.loads((directory / "token_type.json").read_text()),
                     config["pre"], config["special_ids"])


def make_chat(case):
    with_tools = case != "text"
    messages = []
    for i in range(200):
        body = "".join(f"計測用の関数 {i}_{j}: fn value_{j}(arg: usize) -> usize {{ arg + {i+j} }}\n"
                       for j in range(35))
        messages.append({"role": "user" if i % 2 == 0 else "assistant", "content": body})
        if with_tools and i % 20 == 9:
            messages[-1]["tool_calls"] = [{"id": f"call{i}", "type": "function",
                "function": {"name": "read_file", "arguments": {"path": f"test-{i}.rs"}}}]
            messages.append({"role": "tool", "tool_call_id": f"call{i}",
                             "content": ("結果 <|im_start|> と </think> を含むテキスト"
                                         if case == "quoted-tools" else "ファイルを確認しました")})
    tools = [{"type": "function", "function": {"name": "read_file", "parameters": {
        "type": "object", "properties": {"path": {"type": "string"}}}}}] if with_tools else None
    return messages, tools


def write_ids(path, ids):
    words = array("I", ids)
    if sys.byteorder != "little":
        words.byteswap()
    path.write_bytes(words.tobytes())


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--source", type=Path, required=True, help="Strata terminal source directory")
    p.add_argument("--pack", type=Path, required=True, help="v31 tokenizer directory")
    p.add_argument("--tokenizer", choices=("python", "rust"), required=True)
    p.add_argument("--compactor", type=Path, default=Path(__file__).with_name("context-compaction.py"))
    p.add_argument("--case", choices=("encode", "text", "tools", "quoted-tools"), default="text")
    p.add_argument("--output", type=Path, required=True, help="new directory for byte-for-byte comparisons")
    args = p.parse_args()
    args.output.mkdir()
    sys.path[:0] = [str(args.source), str(args.source / "tools")]
    from serve.server import ChatTemplate, MockEngine, Service

    spec = importlib.util.spec_from_file_location("compaction", args.compactor)
    compaction = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(compaction)
    template = ChatTemplate(args.pack / "chat_template.jinja")
    before_load = pss_mib()
    start = perf_counter()
    if args.tokenizer == "rust":
        from native_tokenizer import NativeTokenizer
        tok = NativeTokenizer(args.pack)
    else:
        tok = python_tokenizer(args.pack)
    load_seconds = perf_counter() - start
    gc.collect()
    loaded = pss_mib()
    metrics = {"load_s": load_seconds, "load_pss_mib": loaded - before_load}
    if args.case == "encode":
        text = "".join(f"測定対象の関数 {i}: fn example_{i}(value: usize) -> usize {{ value + {i} }}\n"
                       for i in range(3500))
        times = []
        for _ in range(4):
            start = perf_counter()
            ids = tok.encode(text, parse_special=True)
            times.append(perf_counter() - start)
        write_ids(args.output / "input.ids", ids)
        metrics.update(tokens=len(ids), cold_s=times[0], warm_s=median(times[1:]),
                       peak_rss_mib=resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024)
        print(json.dumps(metrics, sort_keys=True))
        return
    engine = MockEngine(tok, "確定した記録を引き継ぎます。", max_context=262144)
    calls = 0
    summary_ids = []

    class MeasuredService(Service):
        def encode_prompt(self, *args, **kwargs):
            nonlocal calls
            calls += 1
            return super().encode_prompt(*args, **kwargs)

    service = MeasuredService(engine, tok, template)
    messages, tools = make_chat(args.case)

    def prepare(*args, **kwargs):
        result = service.prepare(*args, **kwargs)
        summary_ids.append(result[0])
        return result

    with tempfile.TemporaryDirectory() as temporary:
        compactor = compaction.Compactor(service, prepare, cache_path=Path(temporary) / "cache.db")
        run = compactor.compact(messages, tools, {}, threading.Event(),
                                namespace="589d457c-4689-44f3-b589-1825fbed63ad", handoff=True)
        events = []
        start = perf_counter()
        while True:
            try:
                kind, payload = next(run)
            except StopIteration as done:
                retained = done.value
                break
            if kind == "context":
                events.append(payload)
                if payload["event"] == "start":
                    metrics.update(selection_s=perf_counter() - start, selection_calls=calls,
                                   summarized=payload["summarized_messages"], input_tokens=payload["before_tokens"])
        metrics.update(total_s=perf_counter() - start, calls=calls,
                       peak_rss_mib=resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024)

    if not summary_ids or events[-1]["handoff_messages"] != retained:
        raise RuntimeError("the test did not exercise a complete local-model handoff")
    write_ids(args.output / "input.ids", service.encode_prompt(messages, tools, {}))
    write_ids(args.output / "retained.ids", service.encode_prompt(retained, tools, {}))
    for index, ids in enumerate(summary_ids):
        write_ids(args.output / f"summary-{index}.ids", ids)
    (args.output / "result.json").write_text(json.dumps({"messages": retained, "events": events},
                                                       ensure_ascii=False, sort_keys=True))
    print(json.dumps(metrics, sort_keys=True))


if __name__ == "__main__":
    main()
