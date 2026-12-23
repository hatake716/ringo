#!/usr/bin/env python3
"""Fetch and prepare yasono-enpitsu/Qwen4-35B-A3B-Enpitsu-JA v2.1 for this host."""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys

HF_REPO = "yasono-enpitsu/Qwen4-35B-A3B-Enpitsu-JA"
HF_REVISION = "2745f6800d2293dd7bd0fd868721a489c7ecbc20"

# Unbound v1.4 / Enpitsu-JA v2.1 keeps the stock Q8_0 PLE weights unchanged
# (verified identical SHA-256 to nokeepai/Qwen4-35B-A3B-Unbound-Strata).
PLE_FALLBACK_REPO = "strata-engine/Qwen4-35B-A3B-Strata"
PLE_FALLBACK_REVISION = "7075570aadec5c33168c9295521d032bc2b83c48"

SHARD1_NAME = "Qwen4-35B-A3B-Enpitsu-JA-v2.1-Q4_K_M-00001-of-00002.gguf"
SHARD1_BYTES = 23_984_939_136
SHARD1_SHA256 = "0440c9d7527de0e4d0afd4c7e19b0bc2fd4afa511b419d9e4df3faf626e83adf"

TRUNK_NAME = "trunk40-Enpitsu-JA-v2.1-Q4_K_M.gguf"
TRUNK_BYTES = 23_498_153_120

MMPROJ_REMOTE = "mmproj-BF16.gguf"
MMPROJ_NAME = "mmproj-BF16.gguf"
MMPROJ_BYTES = 902_822_592
MMPROJ_SHA256 = "0b6ddbf8bf4aa1ed9534457cd2cb694b16bea0914410e41c454dc6938018237e"

PLE_NAME = "Qwen4-35B-A3B-PLE-Q8_0.gguf"
PLE_BYTES = 21_760_423_792
PLE_SHA256 = "d40e5a44c5859d1a9c215c219feb1108d212898f8f3b74565703e3147d7bbf56"

TERMINAL = Path.home() / "src/Strata-0.2.37/terminal"
MODELS_ROOT = Path(os.environ.get("XDG_DATA_HOME", str(Path.home() / ".local/share"))) / "strata/models/qwen4-35b-a3b"
PREP_DIR = MODELS_ROOT / "gguf" / "enpitsu-ja-v2.1"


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
    if not TERMINAL.is_dir():
        raise RuntimeError(f"Expected Strata 0.2.37 terminal checkout at {TERMINAL}")
    sys.path.insert(0, str(TERMINAL))

    from strata_control import qwen4_family

    MODELS_ROOT.mkdir(parents=True, exist_ok=True)
    PREP_DIR.mkdir(parents=True, exist_ok=True)

    shard1 = PREP_DIR / SHARD1_NAME
    mmproj = PREP_DIR / MMPROJ_NAME
    ple = MODELS_ROOT / PLE_NAME

    ensure_file(shard1, HF_REPO, HF_REVISION, SHARD1_NAME, SHARD1_BYTES, SHARD1_SHA256)
    ensure_file(mmproj, HF_REPO, HF_REVISION, MMPROJ_REMOTE, MMPROJ_BYTES, MMPROJ_SHA256)
    ensure_file(ple, PLE_FALLBACK_REPO, PLE_FALLBACK_REVISION, PLE_NAME, PLE_BYTES, PLE_SHA256)

    trunk = PREP_DIR / TRUNK_NAME
    trunk_ready = trunk.is_file() and (TRUNK_BYTES is None and trunk.stat().st_size > 0 or trunk.stat().st_size == TRUNK_BYTES)
    if not trunk_ready:
        trunk_tmp = PREP_DIR / f".{TRUNK_NAME}.tmp"
        trunk_tmp.unlink(missing_ok=True)
        run_step([sys.executable, str(TERMINAL / "tools" / "qwen4_split_gguf.py"), "--gguf", str(shard1), "--out", str(trunk_tmp)])
        os.replace(trunk_tmp, trunk)
    if TRUNK_BYTES is not None and trunk.stat().st_size != TRUNK_BYTES:
        raise RuntimeError(f"size mismatch for {trunk}: got {trunk.stat().st_size}, expected {TRUNK_BYTES}")
    with trunk.open("rb") as stream:
        if stream.read(4) != b"GGUF":
            raise RuntimeError(f"invalid GGUF header in {trunk}")
    print(f"ok: {trunk.name} ({trunk.stat().st_size} B)")

    pack_dir = PREP_DIR / "pack"
    if not all((pack_dir / name).is_file() and (pack_dir / name).stat().st_size > 0 for name in ("index.txt", "dense.bin", "native_experts.txt")):
        pack_tmp = PREP_DIR / ".pack.tmp"
        shutil.rmtree(pack_tmp, ignore_errors=True)
        run_step([sys.executable, str(TERMINAL / "tools" / "iq_pack.py"), "--gguf", str(trunk), "--out", str(pack_tmp), "--compat-bf16"])
        if pack_dir.exists():
            shutil.rmtree(pack_dir)
        os.replace(pack_tmp, pack_dir)

    tok_dir = pack_dir / "tokenizer"
    tok_dir.mkdir(parents=True, exist_ok=True)
    shared_tok = MODELS_ROOT / "tokenizer"
    shared_tok.mkdir(parents=True, exist_ok=True)
    for name, (expected_bytes, expected_sha) in qwen4_family.TOKENIZER_FILES.items():
        src = shared_tok / name
        ensure_file(src, PLE_FALLBACK_REPO, PLE_FALLBACK_REVISION, f"{qwen4_family.TOKENIZER_DIR}/{name}", expected_bytes, expected_sha)
        dest = tok_dir / name
        if not dest.is_file() or dest.stat().st_size == 0:
            shutil.copyfile(src, dest)
    for name in ("vocab.json", "merges.txt", "token_type.json", "chat_template.jinja", "tokenizer.json"):
        p = tok_dir / name
        if not p.is_file() or p.stat().st_size == 0:
            raise RuntimeError(f"missing tokenizer file: {p}")
    print(f"ok: {pack_dir}")

    mtp_dir = PREP_DIR / "mtp-rt-blk40"
    if not all((mtp_dir / name).is_file() and (mtp_dir / name).stat().st_size > 0 for name in ("dense.bin", "dense.txt", "experts.bin", "experts.txt")):
        mtp_tmp = PREP_DIR / ".mtp-rt-blk40.tmp"
        shutil.rmtree(mtp_tmp, ignore_errors=True)
        run_step([sys.executable, str(TERMINAL / "tools" / "qwen4_mtp_rt.py"), "--gguf", str(shard1), "--out", str(mtp_tmp), "--experts", "native"])
        draft_vocab = TERMINAL / "data" / "draft_vocab.bin"
        if draft_vocab.is_file():
            shutil.copyfile(draft_vocab, mtp_tmp / "draft_vocab.bin")
        if mtp_dir.exists():
            shutil.rmtree(mtp_dir)
        os.replace(mtp_tmp, mtp_dir)
    print(f"ok: {mtp_dir}")

    profile = PREP_DIR / "expert-profile-40x256.bin"
    if not profile.is_file() or profile.stat().st_size != 81944:
        qwen4_family.write_uniform_profile(profile)
    print(f"ok: {profile} ({profile.stat().st_size} B)")
    print(f"prepared: {PREP_DIR}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
