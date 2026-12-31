#!/usr/bin/env python3
"""Fetch and prepare ISTA-DASLab Muse-Glimmer-1.5-30B-GSQ-RCO-IQ3_S for this host."""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import subprocess

HF_REPO = "ISTA-DASLab/Muse-Glimmer-1.5-30B-GSQ-RCO-GGUF"
MAIN_REVISION = "910b6e20c9764098ef08b708df2e2be98a3c8394"

GGUF_NAME = "Muse-Glimmer-1.5-30B-GSQ-RCO-IQ3_S.gguf"
GGUF_BYTES = 13_442_362_880
GGUF_SHA256 = "646f88d3fc5837a5d1c2a5e698c26669c800ca3a693ad069301708849ea984a5"

DFLASH_NAME = "dflash-Muse-Glimmer-1.5-30B-Q4_K.gguf"
DFLASH_BYTES = 1_883_988_992
DFLASH_SHA256 = "0293c28e24edb27727b0609e0bcf26a19dc1b9b3d19bdf5f34274e08a0be1745"

MMPROJ_NAME = "mmproj-Muse-Glimmer-1.5-30B-Q8_0.gguf"
MMPROJ_BYTES = 2_055_298_080
MMPROJ_SHA256 = "8934867026bc5c3a34ae42a2fc56b122c30c4e3e8c6724c3ec5ab598371dc107"

TERMINAL = Path.home() / "src/Strata-0.2.47/terminal"
DATA_HOME = Path(os.environ.get("XDG_DATA_HOME", str(Path.home() / ".local/share")))
MODELS_ROOT = DATA_HOME / "strata/models/glimmer"
TOK_DIR = DATA_HOME / "strata/packs/glimmer-gsq-rco-iq3_s/tokenizer"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        while chunk := stream.read(16 * 1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def download_file(url: str, target: Path, expected_bytes: int) -> None:
    import requests

    target.parent.mkdir(parents=True, exist_ok=True)
    part = target.with_name(target.name + ".part")
    offset = part.stat().st_size if part.is_file() else 0
    if offset > expected_bytes:
        part.unlink(missing_ok=True)
        offset = 0
    headers = {"User-Agent": "strata-restore/1.0"}
    if offset > 0:
        headers["Range"] = f"bytes={offset}-"
    with requests.get(url, headers=headers, stream=True, timeout=(30, 120)) as resp:
        if offset > 0 and resp.status_code == 200:
            offset = 0
        resp.raise_for_status()
        mode = "r+b" if offset > 0 and resp.status_code == 206 else "wb"
        written = offset if mode == "r+b" else 0
        next_log = ((written // (1024 * 1024 * 1024)) + 1) * 1024 * 1024 * 1024
        with part.open(mode) as stream:
            if mode == "r+b":
                stream.seek(written)
            for chunk in resp.iter_content(chunk_size=4 * 1024 * 1024):
                if not chunk:
                    continue
                stream.write(chunk)
                written += len(chunk)
                if written >= next_log or written == expected_bytes:
                    pct = (written / expected_bytes) * 100.0 if expected_bytes else 100.0
                    print(f"  {target.name}: {written / 1e9:.2f} / {expected_bytes / 1e9:.2f} GB ({pct:.1f}%)", flush=True)
                    next_log += 1024 * 1024 * 1024
    os.replace(part, target)


def ensure_file(
    target: Path,
    repo_id: str,
    revision: str,
    remote_path: str,
    expected_bytes: int,
    expected_sha256: str,
) -> None:
    if target.is_file() and target.stat().st_size == expected_bytes and sha256_file(target) == expected_sha256:
        print(f"ok: {target.name}", flush=True)
        return
    url = f"https://huggingface.co/{repo_id}/resolve/{revision}/{remote_path}"
    print(f"fetching: {repo_id}@{revision[:12]}:{remote_path} -> {target}", flush=True)
    download_file(url, target, expected_bytes)
    if target.stat().st_size != expected_bytes:
        raise RuntimeError(f"size mismatch for {target}: got {target.stat().st_size}, expected {expected_bytes}")
    actual_sha = sha256_file(target)
    if actual_sha != expected_sha256:
        raise RuntimeError(f"sha256 mismatch for {target}: got {actual_sha}, expected {expected_sha256}")
    print(f"verified: {target.name}", flush=True)


def run_step(cmd: list[str]) -> None:
    print(f"+ {' '.join(cmd)}", flush=True)
    subprocess.run(cmd, check=True)


def main() -> int:
    engine = TERMINAL / "engine/glimmer/strata-glimmer"
    if not engine.is_file():
        raise RuntimeError(f"Expected Strata 0.2.47 strata-glimmer at {engine}")

    MODELS_ROOT.mkdir(parents=True, exist_ok=True)
    gguf = MODELS_ROOT / GGUF_NAME
    dflash = MODELS_ROOT / DFLASH_NAME
    mmproj = MODELS_ROOT / MMPROJ_NAME

    ensure_file(gguf, HF_REPO, MAIN_REVISION, GGUF_NAME, GGUF_BYTES, GGUF_SHA256)
    ensure_file(dflash, HF_REPO, MAIN_REVISION, DFLASH_NAME, DFLASH_BYTES, DFLASH_SHA256)
    ensure_file(mmproj, HF_REPO, MAIN_REVISION, MMPROJ_NAME, MMPROJ_BYTES, MMPROJ_SHA256)

    req_tok = ("vocab.json", "merges.txt", "token_type.json", "tokenizer.json", "chat_template.jinja")
    if not all((TOK_DIR / name).is_file() and (TOK_DIR / name).stat().st_size > 0 for name in req_tok):
        TOK_DIR.mkdir(parents=True, exist_ok=True)
        run_step([str(engine), "--export-tokenizer", str(gguf), str(TOK_DIR)])
    for name in req_tok:
        p = TOK_DIR / name
        if not p.is_file() or p.stat().st_size == 0:
            raise RuntimeError(f"missing tokenizer file: {p}")
    print(f"ok: {TOK_DIR}", flush=True)
    print(f"prepared: {MODELS_ROOT}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
