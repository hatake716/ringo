#!/usr/bin/env python3
"""Measure an already running Strata API without changing its service or config.

Example:
  python benchmark-performance.py --label baseline --output /tmp/baseline.json \
      --engine-log /path/engine.log --repeats 2 --cache-mode paired

Fresh tags avoid most prompt-prefix reuse; the measured cached-token count is
authoritative. They do not flush RAM, the expert cache, or restart the engine.
Use the same --nonce after each external engine restart for byte-identical A/B
prompts. SSE fragments are never counted as tokens. Standard library only.
"""
from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import random
import re
import statistics
import sys
import time
import urllib.error
import urllib.request
import uuid


PROMPTS = {
    "prose": "冷蔵庫が内部から外部へ熱を運ぶ仕組みを、日本語で詳しく説明してください。"
             "圧縮機、凝縮器、膨張弁、蒸発器の順に、それぞれの役割と冷媒の状態変化を説明し、"
             "最後に省エネルギーにつながる使い方を五つ挙げてください。800字以上で書いてください。",
    "code": "PythonでLRUキャッシュを実装してください。標準ライブラリだけを使い、容量をコンストラクタで受け取り、"
            "getとputを実装し、容量超過時に最も長く使われていない項目を削除してください。"
            "型ヒント、クラスとメソッドのdocstring、およびunittestによる正常系と境界条件のテストを含めてください。"
            "コード全体を省略せずに出力してください。",
}
LOG_REQUEST = re.compile(
    r"prompt (?P<prompt_tokens>\d+) tokens = (?P<cached_tokens>\d+) reused \+ "
    r"(?P<read_tokens>\d+)(?: of \d+)? read in (?P<prompt_ms>[\d.]+) ms "
    r"\((?P<prompt_tps>[\d.]+) tok/s\), (?P<generated_tokens>\d+) generated in "
    r"(?P<decode_ms>[\d.]+) ms \((?P<decode_tps>[\d.]+) tok/s\)")


def utc_now():
    return datetime.now(timezone.utc).isoformat()


def digest_text(text):
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def number(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def endpoint_url(endpoint):
    endpoint = endpoint.rstrip("/")
    for suffix in ("/v1/chat/completions", "/v1"):
        if endpoint.endswith(suffix):
            return endpoint[:-len(suffix)]
    return endpoint


def request_json(endpoint, path, key, timeout=20):
    headers = {"Authorization": "Bearer " + key} if key else {}
    try:
        with urllib.request.urlopen(urllib.request.Request(endpoint + path, headers=headers), timeout=timeout) as response:
            return json.load(response)
    except (OSError, ValueError) as error:
        return {"benchmark_error": str(error)}


def snapshot(endpoint, key):
    data = request_json(endpoint, "/metrics", key)
    return {name: data[name] for name in ("engine", "live", "totals", "hardware", "hardware_static",
                                        "requests", "time", "benchmark_error") if name in data}


def make_body(prompt, max_tokens, tune=None):
    body = {"model": "strata", "messages": [{"role": "user", "content": prompt}],
            "stream": True, "stream_options": {"include_usage": True}, "temperature": 0,
            "seed": 42, "max_tokens": max_tokens, "reasoning_effort": "none",
            "chat_template_kwargs": {"enable_thinking": False},
            "strata_mcp": False, "strata_system_profile": False}
    if tune:
        body["strata_tune"] = tune
    return body


def stream_request(endpoint, body, key="", timeout=1800):
    headers = {"Content-Type": "application/json", "Accept": "text/event-stream"}
    if key:
        headers["Authorization"] = "Bearer " + key
    request = urllib.request.Request(endpoint + "/v1/chat/completions",
                                     data=json.dumps(body, ensure_ascii=False).encode("utf-8"), headers=headers)
    started = time.perf_counter()
    result = {"started_at": utc_now(), "ttft_s": None, "first_content_s": None,
              "usage": None, "timings": None, "finish_reason": None,
              "response_id": None, "error": None, "done_received": False}
    content, reasoning = [], []
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            for raw in response:
                line = raw.decode("utf-8", "strict").strip()
                if not line.startswith("data:"):
                    continue
                data = line[5:].strip()
                if data == "[DONE]":
                    result["done_received"] = True
                    break
                event = json.loads(data)
                if event.get("error"):
                    result["error"] = event["error"]
                result["response_id"] = event.get("id", result["response_id"])
                for choice in event.get("choices") or []:
                    delta = choice.get("delta") or {}
                    text, thought = delta.get("content") or "", delta.get("reasoning_content") or ""
                    elapsed = time.perf_counter() - started
                    if (text or thought) and result["ttft_s"] is None:
                        result["ttft_s"] = elapsed
                    if text and result["first_content_s"] is None:
                        result["first_content_s"] = elapsed
                    content.append(text)
                    reasoning.append(thought)
                    if choice.get("finish_reason") is not None:
                        result["finish_reason"] = choice["finish_reason"]
                for field in ("usage", "timings"):
                    if event.get(field) is not None:
                        result[field] = event[field]
    except urllib.error.HTTPError as error:
        result["error"] = {"http_status": error.code, "message": error.read(4096).decode("utf-8", "replace")}
    except (OSError, ValueError) as error:
        result["error"] = {"message": str(error)}
    result["elapsed_s"] = time.perf_counter() - started
    result["content"] = "".join(content)
    result["reasoning_content"] = "".join(reasoning)
    result["output_sha256"] = digest_text(result["content"])
    result["reasoning_sha256"] = digest_text(result["reasoning_content"])
    usage, timings = result["usage"] or {}, result["timings"] or {}
    generated = usage.get("completion_tokens")
    result.update(prompt_tokens=usage.get("prompt_tokens"), generated_tokens=generated,
                  cached_tokens=(usage.get("prompt_tokens_details") or {}).get("cached_tokens", timings.get("cache_n")),
                  read_tokens=timings.get("prompt_n"), prompt_tps=timings.get("prompt_per_second"),
                  decode_tps=timings.get("predicted_per_second"),
                  end_to_end_tps=generated / result["elapsed_s"] if number(generated) else None)
    result["ok"] = (result["error"] is None and result["done_received"] and
                    result["ttft_s"] is not None and number(generated))
    if not result["ok"] and result["error"] is None:
        result["error"] = {"message": "Incomplete stream, empty output, or missing authoritative completion_tokens"}
    return result


def log_position(path):
    if not path:
        return None
    try:
        info = Path(path).stat()
        return info.st_dev, info.st_ino, info.st_size
    except OSError:
        return None


def read_log(path, previous):
    if not path or previous is None:
        return None
    current = log_position(path)
    if current is None or current[:2] != previous[:2] or current[2] < previous[2]:
        return {"error": "Engine log was removed, rotated or truncated during this request"}
    with Path(path).open("rb") as stream:
        stream.seek(previous[2])
        text = stream.read(min(current[2] - previous[2], 1024 * 1024)).decode("utf-8", "replace")
    summaries = [{key: float(value) if "." in value else int(value) for key, value in match.groupdict().items()}
                 for match in LOG_REQUEST.finditer(text)]
    return {"offset_start": previous[2], "offset_end": current[2], "request_summaries": summaries,
            "excerpt": text, "truncated": current[2] - previous[2] > 1024 * 1024}


def attach_metrics(result, before, after):
    count_before = (before.get("totals") or {}).get("requests")
    count_after = (after.get("totals") or {}).get("requests")
    exclusive = number(count_before) and number(count_after) and count_after == count_before + 1
    result["isolated_request_count"] = exclusive
    result["metrics_requests_delta"] = count_after - count_before if number(count_before) and number(count_after) else None
    history = after.get("requests") or []
    if exclusive and history:
        recent = history[0]
        if recent.get("output_tokens") == result["generated_tokens"] and recent.get("prompt_total", recent.get("prompt_tokens")) == result["prompt_tokens"]:
            result["engine_stats"] = recent
    result["metrics_before"] = {k: v for k, v in before.items() if k != "requests"}
    result["metrics_after"] = {k: v for k, v in after.items() if k != "requests"}


def long_prompt(words):
    rng = random.Random(7)
    vocabulary = "river stone market lantern copper winter garden signal harbor needle orbit velvet canyon ember ledger quartz meadow anchor violet thunder".split()
    text = " ".join(rng.choice(vocabulary) for _ in range(words))
    return "次の単語リストを読み、登場する語の種類を日本語で詳しく説明してください。800字以上で説明してください。\n" + text


def case_prompt(case):
    if case in PROMPTS:
        return PROMPTS[case]
    # Fixed input sizes, approximately 4K/16K for this tokenizer. Actual API
    # prompt_tokens are recorded; no extra model inference for calibration.
    return long_prompt({"long4k": 3800, "long16k": 15000}[case])


def summarize(results):
    groups = {}
    fields = ("ttft_s", "first_content_s", "elapsed_s", "prompt_tokens", "cached_tokens",
              "generated_tokens", "prompt_tps", "decode_tps", "end_to_end_tps")
    for result in results:
        key = result["case"] + "/" + result["cache_state"]
        groups.setdefault(key, []).append(result)
    summary = {}
    for key, group in groups.items():
        valid = [r for r in group if r["ok"]]
        row = {"requests": len(group), "successful": len(valid), "output_hashes": sorted({r["output_sha256"] for r in valid})}
        for field in fields:
            values = [r[field] for r in valid if number(r.get(field))]
            row[field] = {"median": statistics.median(values), "min": min(values), "max": max(values), "n": len(values)} if values else None
        summary[key] = row
    return summary


def save_report(path, report):
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    os.replace(temporary, path)


def parse_tune(value):
    try:
        tune = json.loads(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("tune must be a JSON object") from error
    if not isinstance(tune, dict) or set(tune) - {"pcie_frac", "spec_min_p", "aux_cpus"}:
        raise argparse.ArgumentTypeError("allowed tune fields: pcie_frac, spec_min_p, aux_cpus")
    for key, value in tune.items():
        if key == "aux_cpus":
            valid = isinstance(value, bool) or (number(value) and value in (0, 1))
        else:
            valid = number(value) and 0 <= value <= 1
        if not valid:
            raise argparse.ArgumentTypeError(f"invalid value for {key}")
    return tune


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--endpoint", default="http://127.0.0.1:8080")
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--label", required=True)
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--max-tokens", type=int, default=256)
    parser.add_argument("--cases", default="prose,code", help="comma-separated prose,code,long4k,long16k")
    parser.add_argument("--cache-mode", choices=("paired", "fresh", "reuse"), default="paired")
    parser.add_argument("--nonce", default=None, help="fixed tag for identical prompts across externally restarted A/B engines")
    parser.add_argument("--engine-log", type=Path)
    parser.add_argument("--tune-json", type=parse_tune, default={})
    parser.add_argument("--timeout", type=float, default=1800)
    parser.add_argument("--api-key-env", default="STRATA_API_KEY", help="environment variable containing API key; key is never saved")
    args = parser.parse_args(argv)
    cases = args.cases.split(",")
    if args.repeats < 1 or args.max_tokens < 1 or args.timeout <= 0:
        parser.error("repeats, max-tokens and timeout must be positive")
    if any(case not in {*PROMPTS, "long4k", "long16k"} for case in cases):
        parser.error("unknown case; choose prose,code,long4k,long16k")
    endpoint = endpoint_url(args.endpoint)
    key = os.environ.get(args.api_key_env, "")
    nonce = args.nonce or uuid.uuid4().hex[:12]
    report = {"schema": 1, "label": args.label, "started_at": utc_now(), "endpoint": endpoint,
              "nonce": nonce, "settings": {"cases": cases, "repeats": args.repeats, "max_tokens": args.max_tokens,
              "cache_mode": args.cache_mode, "strata_tune": args.tune_json},
              "measurement_notes": ["Rates use API usage/timings, never stream-fragment counts.",
              "Fresh means a distinct prompt prefix; actual reuse is recorded, and expert/RAM/OS caches are not flushed.",
              "long4k/long16k are fixed approximate sizes; use measured prompt_tokens for comparisons.",
              "First request is not warmed up by this harness; engine startup/load time is outside request timing unless lazy-loaded.",
              "Per-request tune fields may alter output; inspect output hashes and content before accepting speed improvements."],
              "results": [], "summary": {}}
    save_report(args.output, report)
    for case in cases:
        for repetition in range(args.repeats):
            tag = f"{nonce}-{case}-{0 if args.cache_mode == 'reuse' else repetition}"
            prompt = f"[計測識別子 {tag}]\n" + case_prompt(case)
            body = make_body(prompt, args.max_tokens, args.tune_json)
            states = ("fresh_prefix", "repeat_prefix") if args.cache_mode == "paired" else (
                "repeat_prefix" if args.cache_mode == "reuse" and repetition else "fresh_prefix",)
            for state in states:
                before = snapshot(endpoint, key)
                offset = log_position(args.engine_log)
                result = stream_request(endpoint, body, key, args.timeout)
                result.update(case=case, repetition=repetition, cache_state=state,
                              sequence=len(report["results"]), prompt_sha256=digest_text(prompt), request=body)
                result["engine_log"] = read_log(args.engine_log, offset)
                attach_metrics(result, before, snapshot(endpoint, key))
                report["results"].append(result)
                report["summary"] = summarize(report["results"])
                save_report(args.output, report)
                print(json.dumps({k: result[k] for k in ("case", "repetition", "cache_state", "ok", "ttft_s",
                      "elapsed_s", "generated_tokens", "cached_tokens", "decode_tps", "end_to_end_tps")}, ensure_ascii=False), flush=True)
                if not result["ok"]:
                    print(json.dumps(result["error"], ensure_ascii=False), file=sys.stderr)
                    return 1
    report["finished_at"] = utc_now()
    save_report(args.output, report)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
