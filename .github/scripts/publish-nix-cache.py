#!/usr/bin/env python3
"""Build, sign, flatten, track, and auto-prune Ringo custom package Nix binary cache
on GitHub Releases (and optional external Nix stores such as R2 / S3 / Attic).

Designed for hybrid operation between:
1. GitHub Actions release-gate sharded matrix builds (`--max-jobs 2 --cores 2`)
2. Local maintainer workstations (`--max-jobs 4 --cores 4`)

Key properties:
- Curated coverage: exports `packages.x86_64-linux` (license-filtered OSS packages) and,
  with `--include-cache-extras`, `legacyPackages.x86_64-linux.cacheExtras` (overlay-patched
  upstream packages & Ringo OSS UI artwork/theme assets), never bloating GitHub Releases with
  unfiltered `nixosConfigurations.*.toplevel` closures.
- Upstream fast-skip: skips `cacheExtras` targets already present on `cache.nixos.org`,
  and skips any closure store path carrying a `cache.nixos.org-1:` signature.
- `cache-manifest.json` transitive closure tracking: resolves `.narinfo` `References:` links
  across all active `main` and `stable` packages so already-cached packages' dependencies are
  never pruned.
- 2-stage auto-pruning:
  - Stage 1 (pre-upload cap guard): ensures projected assets stay <= `--max-assets` (900)
    without touching `main` or `stable` protected closures.
  - Stage 2 (post-upload & `--mark-channel` cleanup): after uploading new `.nar.zst`,
    `.narinfo`, `nix-cache-info`, and `cache-manifest.json`, removes unreferenced old
    generations (deleting `.narinfo` BEFORE `.nar.zst`) so ample asset headroom (<1000 cap)
    is always maintained.
"""

from __future__ import annotations

import argparse
import ast
import base64
import datetime as dt
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

DEFAULT_REPO = "hatake716/ringo"
DEFAULT_TAG = "nix-cache"
DEFAULT_KEY_FILE = Path.home() / ".config/ringo/nix-cache-secret.key"
GITHUB_RELEASE_ASSET_LIMIT = 1000
DEFAULT_MAX_ASSETS = 900
DEFAULT_HEADROOM_ASSETS = 200
UPLOAD_BATCH_SIZE = 20
DELETE_MAX_WORKERS = 4
NETWORK_MAX_WORKERS = 8

CACHE_INFO_ASSET_NAME = "nix-cache-info"
MANIFEST_ASSET_NAME = "cache-manifest.json"
CACHE_INFO_CONTENT = "StoreDir: /nix/store\nWantMassQuery: 1\nPriority: 50\n"

EXTRA_PREFIX = "extra:"

EXPLICIT_EXCLUDED_PACKAGES = {
    "antigravity-cli",
    "antigravity-hub",
    "chatgpt",
    "claude-code",
    "claude-desktop",
    "codex",
    "lsfg-vk-dual-gpu",
    "steam-dual-gpu",
    "vscodium-ringo",
    "installer-iso",
}

EXCLUDED_CLOSURE_RE = re.compile(
    r"(?:claude-desktop|claude-code|lsfg-vk-dual-gpu|antigravity-hub|antigravity-cli|"
    r"vscodium-ringo|google-antigravity|"
    r"android-sdk-platform-tools|android-sdk|google-chrome|spotify|discord|"
    r"steam-unwrapped|chatgpt|chatgpt-primary-runtime)",
    re.IGNORECASE,
)

SHARD_GROUPS: list[tuple[str, set[str]]] = [
    ("linux-ringo", {"linux-ringo", "v4l2loopback-ringo"}),
    ("rnix", {"rnix"}),
    ("ringo-shell-rs", {"ringo-shell-rs"}),
    (
        "desktop-gtk-suite",
        {
            "gtk-apps-rs",
            "ringo-files-rs",
            "ringo-terminal-rs",
            "spotlight-rs",
            "cliamp-music-rs",
            "airdrop-rs",
            "about-this-computer-rs",
            "agent-memory-manager-rs",
            "agent-memory-rs",
            "android-mirroring-rs",
            "ringo-calculator-rs",
            "ringo-image-viewer-rs",
            "ringo-pdf-viewer-rs",
            "ringo-software-rs",
            "ringo-text-editor-rs",
            "ringo-tour-rs",
            "system-manager-rs",
            "system-settings-rs",
        },
    ),
    (
        "services-and-strata",
        {
            "services-rs",
            "strata-rs",
            "mcp-nixos-rs",
            "strata-agent",
            "strata-runtime",
            "strata-tokenizer",
            "kdeconnect-rs",
            "steam-dual-gpu-defaults",
        },
    ),
]


def log(msg: str) -> None:
    print(f"[publish-nix-cache] {msg}", file=sys.stderr, flush=True)


def utc_now_iso() -> str:
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def run_cmd(
    cmd: list[str],
    *,
    capture: bool = False,
    capture_stdout_only: bool = False,
    check: bool = True,
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    input_bytes: bytes | None = None,
) -> subprocess.CompletedProcess[bytes]:
    res = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        input=input_bytes,
        stdout=subprocess.PIPE if (capture or capture_stdout_only) else None,
        stderr=subprocess.PIPE if capture else None,
        check=False,
    )
    if check and res.returncode != 0:
        err = res.stderr.decode("utf-8", errors="replace").strip() if res.stderr else ""
        raise RuntimeError(
            f"Command failed ({res.returncode}): {' '.join(cmd)}\n{err}".rstrip()
        )
    return res


def load_forbidden_literals(source_py: Path | None) -> list[str]:
    if source_py is None or not source_py.is_file():
        return []
    tree = ast.parse(source_py.read_text(encoding="utf-8"), filename=str(source_py))
    for node in tree.body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == "FORBIDDEN_LITERALS":
                    val = ast.literal_eval(node.value)
                    if isinstance(val, (list, tuple, set)):
                        return [str(item).lower() for item in val]
    return []


def resolve_public_key(key_file: Path) -> str:
    if not key_file.is_file():
        raise FileNotFoundError(
            f"Signing secret key not found: {key_file}\n"
            "Generate one with: umask 077 && nix key generate-secret --key-name ringo-cache-1 > "
            f"{key_file}"
        )
    mode = key_file.stat().st_mode & 0o777
    if mode & 0o077:
        log(f"WARNING: secret key {key_file} has loose permissions ({oct(mode)}); expected 0600")
    out = run_cmd(
        ["nix", "key", "convert-secret-to-public"],
        capture=True,
        input_bytes=key_file.read_bytes(),
    )
    pubkey = out.stdout.decode("utf-8").strip()
    if ":" not in pubkey:
        raise RuntimeError(f"Unexpected public key format derived from {key_file}")
    return pubkey


def store_path_hash(store_path: str) -> str:
    return os.path.basename(store_path).split("-", 1)[0]


NIXBASE32_ALPHABET = "0123456789abcdfghijklmnpqrsvwxyz"


def nixbase32_encode(raw: bytes) -> str:
    if not raw:
        return ""
    out_len = (len(raw) * 8 - 1) // 5 + 1
    chars: list[str] = []
    for n in range(out_len - 1, -1, -1):
        b = n * 5
        i = b // 8
        j = b % 8
        c = (raw[i] >> j) & 0x1F
        if i + 1 < len(raw):
            c |= (raw[i + 1] << (8 - j)) & 0x1F
        chars.append(NIXBASE32_ALPHABET[c])
    return "".join(chars)


# Pure-Python RFC 8032 Ed25519 signing/verification (stdlib only) for 1-pass Nix cache export.
_ED25519_Q = 2**255 - 19
_ED25519_L = 2**252 + 27742317777372353535851937790883648493
_ED25519_D = (-121665 * pow(121666, _ED25519_Q - 2, _ED25519_Q)) % _ED25519_Q
_ED25519_I = pow(2, (_ED25519_Q - 1) // 4, _ED25519_Q)


def _ed_xrecover(y: int) -> int:
    q = _ED25519_Q
    xx = (y * y - 1) * pow(_ED25519_D * y * y + 1, q - 2, q) % q
    x = pow(xx, (q + 3) // 8, q)
    if (x * x - xx) % q != 0:
        x = (x * _ED25519_I) % q
    if x % 2 != 0:
        x = q - x
    return x


_ED25519_BY = (4 * pow(5, _ED25519_Q - 2, _ED25519_Q)) % _ED25519_Q
_ED25519_BX = _ed_xrecover(_ED25519_BY)
_ED25519_B = (_ED25519_BX, _ED25519_BY, 1, (_ED25519_BX * _ED25519_BY) % _ED25519_Q)


def _ed_add(p: tuple[int, int, int, int], q_pt: tuple[int, int, int, int]) -> tuple[int, int, int, int]:
    q = _ED25519_Q
    x1, y1, z1, t1 = p
    x2, y2, z2, t2 = q_pt
    a = ((y1 - x1) * (y2 - x2)) % q
    b = ((y1 + x1) * (y2 + x2)) % q
    c = (t1 * 2 * _ED25519_D * t2) % q
    d = (z1 * 2 * z2) % q
    e = (b - a) % q
    f = (d - c) % q
    g = (d + c) % q
    h = (b + a) % q
    return ((e * f) % q, (g * h) % q, (f * g) % q, (e * h) % q)


def _ed_double(p: tuple[int, int, int, int]) -> tuple[int, int, int, int]:
    q = _ED25519_Q
    x1, y1, z1, _ = p
    a = (x1 * x1) % q
    b = (y1 * y1) % q
    c = (2 * z1 * z1) % q
    d = (-a) % q
    e = ((x1 + y1) * (x1 + y1) - a - b) % q
    g = (d + b) % q
    f = (g - c) % q
    h = (d - b) % q
    return ((e * f) % q, (g * h) % q, (f * g) % q, (e * h) % q)


def _ed_scalarmult(p: tuple[int, int, int, int], e: int) -> tuple[int, int, int, int]:
    acc = (0, 1, 1, 0)
    cur = p
    k = e
    while k > 0:
        if k & 1:
            acc = _ed_add(acc, cur)
        cur = _ed_double(cur)
        k >>= 1
    return acc


def _ed_encodepoint(p: tuple[int, int, int, int]) -> bytes:
    q = _ED25519_Q
    x, y, z, _ = p
    zi = pow(z, q - 2, q)
    ax = (x * zi) % q
    ay = (y * zi) % q
    encoded = bytearray(ay.to_bytes(32, "little"))
    encoded[31] |= (ax & 1) << 7
    return bytes(encoded)


def _ed_decodepoint(raw: bytes) -> tuple[int, int, int, int]:
    if len(raw) != 32:
        raise ValueError("Ed25519 point must be 32 bytes")
    q = _ED25519_Q
    y_val = int.from_bytes(raw, "little") & ((1 << 255) - 1)
    if y_val >= q:
        raise ValueError("Ed25519 y coordinate out of range")
    x = _ed_xrecover(y_val)
    if (x & 1) != ((raw[31] >> 7) & 1):
        x = q - x
    if (-x * x + y_val * y_val - 1 - _ED25519_D * x * x * y_val * y_val) % q != 0:
        raise ValueError("Point not on Ed25519 curve")
    return (x, y_val, 1, (x * y_val) % q)


def _parse_nix_secret_key(key_text: str) -> tuple[str, bytes, bytes]:
    stripped = key_text.strip()
    if ":" not in stripped:
        raise RuntimeError("Invalid Nix signing secret key format (missing ':')")
    key_name, b64 = stripped.split(":", 1)
    raw = base64.b64decode(b64.strip())
    if len(raw) != 64:
        raise RuntimeError(f"Expected 64-byte Nix Ed25519 secret key, got {len(raw)} bytes")
    return key_name, raw[:32], raw[32:]


def sign_nix_fingerprint(key_text: str, fingerprint: bytes) -> str:
    key_name, seed, expected_pub = _parse_nix_secret_key(key_text)
    h = bytearray(hashlib.sha512(seed).digest())
    h[0] &= 248
    h[31] &= 127
    h[31] |= 64
    a = int.from_bytes(h[:32], "little")
    a_pub = _ed_encodepoint(_ed_scalarmult(_ED25519_B, a))
    if a_pub != expected_pub:
        raise RuntimeError("Nix secret key public part does not match derived Ed25519 key")
    r = int.from_bytes(hashlib.sha512(bytes(h[32:64]) + fingerprint).digest(), "little") % _ED25519_L
    r_bytes = _ed_encodepoint(_ed_scalarmult(_ED25519_B, r))
    k = int.from_bytes(hashlib.sha512(r_bytes + a_pub + fingerprint).digest(), "little") % _ED25519_L
    s = (r + k * a) % _ED25519_L
    sig_bytes = r_bytes + s.to_bytes(32, "little")
    return f"{key_name}:{base64.b64encode(sig_bytes).decode('ascii')}"


def verify_nix_fingerprint(pubkey_text: str, fingerprint: bytes, sig_text: str) -> bool:
    if ":" not in pubkey_text or ":" not in sig_text:
        return False
    pk_name, pk_b64 = pubkey_text.strip().split(":", 1)
    sig_name, sig_b64 = sig_text.strip().split(":", 1)
    if pk_name != sig_name:
        return False
    try:
        pk_bytes = base64.b64decode(pk_b64.strip())
        sig_bytes = base64.b64decode(sig_b64.strip())
        if len(pk_bytes) != 32 or len(sig_bytes) != 64:
            return False
        a_pt = _ed_decodepoint(pk_bytes)
        r_bytes = sig_bytes[:32]
        r_pt = _ed_decodepoint(r_bytes)
        s = int.from_bytes(sig_bytes[32:], "little")
        if s >= _ED25519_L:
            return False
        k = int.from_bytes(hashlib.sha512(r_bytes + pk_bytes + fingerprint).digest(), "little") % _ED25519_L
        lhs = _ed_scalarmult(_ED25519_B, s)
        rhs = _ed_add(r_pt, _ed_scalarmult(a_pt, k))
        return _ed_encodepoint(lhs) == _ed_encodepoint(rhs)
    except Exception:
        return False


_ZSTD_FRAMES_RE = re.compile(r"^# Zstandard Frames:\s*(\d+)\s*$", re.MULTILINE)


def count_zstd_frames(nar_path: Path) -> int:
    res = run_cmd(["zstd", "-lv", str(nar_path)], capture=True)
    text = res.stdout.decode("utf-8", errors="replace")
    m = _ZSTD_FRAMES_RE.search(text)
    if not m:
        raise RuntimeError(f"Could not determine zstd frame count for {nar_path}: {text.strip()}")
    return int(m.group(1))


def _verify_nar_digest(nar_sha: bytes, nar_size: int, expected_nar_hash: str | None, expected_nar_size: int | None, context: str) -> None:
    if expected_nar_size is not None and nar_size != expected_nar_size:
        raise RuntimeError(
            f"NAR size mismatch while repacking {context}: expected {expected_nar_size}, got {nar_size}"
        )
    if expected_nar_hash:
        expected = expected_nar_hash.strip()
        if expected.startswith("sha256:"):
            digest_part = expected[len("sha256:") :]
            if len(digest_part) == 64 and all(c in "0123456789abcdefABCDEF" for c in digest_part):
                actual_str = f"sha256:{nar_sha.hex()}"
                if actual_str != expected.lower():
                    raise RuntimeError(
                        f"NAR sha256 mismatch while repacking {context}: expected {expected}, got {actual_str}"
                    )
                return
        actual_nix32 = f"sha256:{nixbase32_encode(nar_sha)}"
        if actual_nix32 != expected:
            raise RuntimeError(
                f"NAR sha256 mismatch while repacking {context}: expected {expected}, got {actual_nix32}"
            )


def repack_nar_to_single_frame_zstd(
    nar_path: Path,
    *,
    expected_nar_hash: str | None = None,
    expected_nar_size: int | None = None,
) -> tuple[Path, str, int]:
    """Recompress a multi-frame .nar.zst into a strictly single-frame .nar.zst."""
    fd, tmp_raw = tempfile.mkstemp(dir=nar_path.parent, prefix=".repack-", suffix=".nar.zst")
    os.close(fd)
    tmp_out = Path(tmp_raw)
    nar_sha = hashlib.sha256()
    nar_size = 0

    dec: subprocess.Popen[bytes] | None = None
    enc: subprocess.Popen[bytes] | None = None
    try:
        dec = subprocess.Popen(
            ["zstd", "-d", "-c", str(nar_path)],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        enc = subprocess.Popen(
            ["zstd", "-T1", "-3", "-c", "-f", "-o", str(tmp_out)],
            stdin=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert dec.stdout is not None and enc.stdin is not None
        try:
            while True:
                chunk = dec.stdout.read(1024 * 1024)
                if not chunk:
                    break
                nar_sha.update(chunk)
                nar_size += len(chunk)
                enc.stdin.write(chunk)
        finally:
            try:
                enc.stdin.flush()
            except Exception:
                pass
            enc.stdin.close()
            dec.stdout.close()

        enc_err = enc.stderr.read().decode("utf-8", errors="replace").strip() if enc.stderr else ""
        dec_err = dec.stderr.read().decode("utf-8", errors="replace").strip() if dec.stderr else ""
        if enc.stderr is not None:
            enc.stderr.close()
        if dec.stderr is not None:
            dec.stderr.close()
        if dec.wait() != 0:
            raise RuntimeError(f"zstd decompression failed for {nar_path.name}: {dec_err}")
        if enc.wait() != 0:
            raise RuntimeError(f"zstd single-frame compression failed for {nar_path.name}: {enc_err}")

        _verify_nar_digest(
            nar_sha.digest(),
            nar_size,
            expected_nar_hash,
            expected_nar_size,
            nar_path.name,
        )

        frames = count_zstd_frames(tmp_out)
        if frames != 1:
            raise RuntimeError(
                f"Expected single zstd frame after repacking {nar_path.name}, got {frames}"
            )

        file_sha = hashlib.sha256()
        file_size = 0
        with tmp_out.open("rb") as fh:
            while True:
                block = fh.read(1024 * 1024)
                if not block:
                    break
                file_sha.update(block)
                file_size += len(block)

        file_hash_nix32 = nixbase32_encode(file_sha.digest())
        new_path = nar_path.parent / f"{file_hash_nix32}.nar.zst"
        os.replace(tmp_out, new_path)
        return new_path, file_hash_nix32, file_size
    except BaseException:
        for proc in (dec, enc):
            if proc is not None and proc.poll() is None:
                proc.kill()
                proc.wait()
        tmp_out.unlink(missing_ok=True)
        raise


def rewrite_narinfo_for_nar(
    text: str,
    *,
    new_url: str,
    new_file_hash: str,
    new_file_size: int,
) -> str:
    """Rewrite URL/FileHash/FileSize in a .narinfo while preserving signed fields & Sig."""
    had_trailing_nl = text.endswith("\n")
    lines = text.splitlines()
    out_lines: list[str] = []
    saw_url = False
    saw_file_hash = False
    saw_file_size = False

    for line in lines:
        if line.startswith("URL:"):
            out_lines.append(f"URL: {new_url}")
            saw_url = True
        elif line.startswith("FileHash:"):
            out_lines.append(f"FileHash: sha256:{new_file_hash}")
            saw_file_hash = True
        elif line.startswith("FileSize:"):
            out_lines.append(f"FileSize: {new_file_size}")
            saw_file_size = True
        else:
            out_lines.append(line)

    if not saw_url:
        raise RuntimeError("Missing 'URL:' field in .narinfo while rewriting single-frame NAR")
    if not saw_file_hash or not saw_file_size:
        # Insert missing FileHash / FileSize right after URL or Compression if absent.
        enriched: list[str] = []
        inserted = False
        for line in out_lines:
            enriched.append(line)
            if not inserted and line.startswith("URL:"):
                if not saw_file_hash:
                    enriched.append(f"FileHash: sha256:{new_file_hash}")
                if not saw_file_size:
                    enriched.append(f"FileSize: {new_file_size}")
                inserted = True
        out_lines = enriched

    result = "\n".join(out_lines)
    if had_trailing_nl:
        result += "\n"
    return result


def _parse_narinfo_fields(text: str) -> dict[str, str]:
    fields: dict[str, str] = {}
    for line in text.splitlines():
        if ":" in line:
            k, v = line.split(":", 1)
            fields.setdefault(k.strip(), v.strip())
    return fields


def normalize_cache_dir_single_frame_zstd(cache_dir: Path) -> int:
    """Convert any multi-frame .nar.zst files referenced by *.narinfo in `cache_dir` to 1 frame."""
    nar_refs: dict[Path, list[tuple[Path, str, str | None, int | None]]] = {}
    for nf in sorted(cache_dir.glob("*.narinfo")):
        text = nf.read_text(encoding="utf-8")
        fields = _parse_narinfo_fields(text)
        url_val = fields.get("URL", "")
        comp_val = fields.get("Compression", "")
        if not url_val:
            continue
        if comp_val and comp_val != "zstd":
            continue
        if not url_val.endswith(".nar.zst") and comp_val != "zstd":
            continue
        nar_path = (cache_dir / url_val).resolve()
        if not nar_path.is_file():
            raise RuntimeError(f"NAR file referenced by {nf.name} missing: {url_val}")
        url_prefix = f"{os.path.dirname(url_val)}/" if "/" in url_val else ""
        nar_hash = fields.get("NarHash")
        nar_size_raw = fields.get("NarSize")
        nar_size = int(nar_size_raw) if nar_size_raw and nar_size_raw.isdigit() else None
        nar_refs.setdefault(nar_path, []).append((nf, url_prefix, nar_hash, nar_size))

    repacked_count = 0
    obsolete_paths: set[Path] = set()
    kept_paths: set[Path] = set()

    for old_nar, ref_list in sorted(nar_refs.items()):
        frames = count_zstd_frames(old_nar)
        if frames == 1:
            kept_paths.add(old_nar)
            continue
        if frames < 1:
            raise RuntimeError(f"Invalid zstd frame count {frames} for {old_nar.name}")

        exp_hashes = {h for _, _, h, _ in ref_list if h}
        exp_sizes = {s for _, _, _, s in ref_list if s is not None}
        if len(exp_hashes) > 1 or len(exp_sizes) > 1:
            raise RuntimeError(f"Conflicting NarHash/NarSize among .narinfo references to {old_nar.name}")

        exp_hash = next(iter(exp_hashes), None)
        exp_size = next(iter(exp_sizes), None)
        old_size = old_nar.stat().st_size
        new_nar, new_file_hash, new_file_size = repack_nar_to_single_frame_zstd(
            old_nar,
            expected_nar_hash=exp_hash,
            expected_nar_size=exp_size,
        )
        kept_paths.add(new_nar.resolve())
        if new_nar.resolve() != old_nar:
            obsolete_paths.add(old_nar)

        for nf, url_prefix, _, _ in ref_list:
            rewritten = rewrite_narinfo_for_nar(
                nf.read_text(encoding="utf-8"),
                new_url=f"{url_prefix}{new_nar.name}",
                new_file_hash=new_file_hash,
                new_file_size=new_file_size,
            )
            nf.write_text(rewritten, encoding="utf-8")

        repacked_count += 1
        log(
            f"Repacked multi-frame zstd NAR ({frames} -> 1 frame): {old_nar.name} "
            f"({old_size / (1024 * 1024):.2f} MiB) -> {new_nar.name} "
            f"({new_file_size / (1024 * 1024):.2f} MiB)"
        )

    for old_path in obsolete_paths - kept_paths:
        old_path.unlink(missing_ok=True)

    return repacked_count


def target_flake_ref(flake_dir: Path, target_id: str) -> str:
    if target_id.startswith(EXTRA_PREFIX):
        attr = target_id[len(EXTRA_PREFIX) :]
        return f"{flake_dir.as_posix()}#legacyPackages.x86_64-linux.cacheExtras.{attr}^*"
    return f"{flake_dir.as_posix()}#packages.x86_64-linux.{target_id}^*"


def evaluate_package_licenses(
    flake_dir: Path,
    include_extras: bool = False,
) -> dict[str, dict[str, Any]]:
    # IMPORTANT: Do NOT name a JSON attribute `outPath` because builtins.toJSON
    # collapses any attrset containing `outPath` into a plain string.
    extras_expr = (
        """
  hasExtras =
    includeExtras
    && fl ? legacyPackages
    && fl.legacyPackages ? x86_64-linux
    && fl.legacyPackages.x86_64-linux ? cacheExtras;
  extrasMap =
    if hasExtras then
      builtins.listToAttrs (map (n: {
        name = "extra:" + n;
        value = extract "cacheExtras" fl.legacyPackages.x86_64-linux.cacheExtras.${n};
      }) (builtins.attrNames fl.legacyPackages.x86_64-linux.cacheExtras))
    else
      { };
"""
        if include_extras
        else """
  extrasMap = { };
"""
    )
    expr = f"""
let
  fl = builtins.getFlake "{flake_dir.as_posix()}";
  includeExtras = {"true" if include_extras else "false"};
  ps = fl.packages.x86_64-linux;
  licName = p:
    let l = p.meta.license or null;
    in if l == null then "none"
       else if builtins.isList l then builtins.concatStringsSep "," (map (x: x.spdxId or x.shortName or "unknown") l)
       else (l.spdxId or l.shortName or "unknown");
  isFree = p:
    let l = p.meta.license or null;
    in if l == null then true
       else if builtins.isList l then builtins.all (x: x.free or true) l
       else (l.free or true);
  isRedist = p:
    let l = p.meta.license or null;
    in if l == null then true
       else if builtins.isList l then builtins.all (x: x.redistributable or true) l
       else (l.redistributable or true);
  extract = group: p: {{
    inherit group;
    storePath = if builtins.isAttrs p && p ? outPath then p.outPath else null;
    storePaths =
      if builtins.isAttrs p && p ? outputs then
        map (o: p.${{o}}.outPath) p.outputs
      else if builtins.isAttrs p && p ? outPath then
        [ p.outPath ]
      else
        [ ];
    license = if builtins.isAttrs p then licName p else "n/a";
    free = if builtins.isAttrs p then isFree p else true;
    redist = if builtins.isAttrs p then isRedist p else true;
  }};
  pkgMap = builtins.mapAttrs (_n: p: extract "packages" p) (builtins.removeAttrs ps [ "installer-iso" ]);
{extras_expr}
in pkgMap // extrasMap
"""
    raw = run_cmd(
        ["nix", "eval", "--impure", "--json", "--expr", expr],
        capture=True,
    ).stdout.decode("utf-8")
    return json.loads(raw)


def is_excluded_package(name: str, meta: dict[str, Any]) -> tuple[bool, str]:
    bare_name = name[len(EXTRA_PREFIX) :] if name.startswith(EXTRA_PREFIX) else name
    if name in EXPLICIT_EXCLUDED_PACKAGES or bare_name in EXPLICIT_EXCLUDED_PACKAGES:
        return True, "explicit denylist"
    if not meta.get("storePaths"):
        return True, "not a derivation"
    lic = str(meta.get("license") or "")
    lic_upper = lic.upper()
    if not meta.get("free", True):
        return True, f"non-free ({lic})"
    if not meta.get("redist", True):
        return True, f"non-redistributable ({lic})"
    if "UNFREE" in lic_upper or "-NC" in lic_upper or "-ND" in lic_upper or lic_upper in {"NC", "ND"}:
        return True, f"restricted license ({lic})"
    return False, ""


def filter_targets(pkg_meta: dict[str, dict[str, Any]]) -> tuple[list[str], list[str]]:
    included: list[str] = []
    excluded: list[str] = []
    for name in sorted(pkg_meta):
        skip, reason = is_excluded_package(name, pkg_meta[name])
        if skip:
            excluded.append(name)
            log(f"  EXCLUDE {name}: {reason}")
        else:
            included.append(name)
    return included, excluded


def read_nixpkgs_short_rev(flake_lock: Path) -> str:
    try:
        data = json.loads(flake_lock.read_text(encoding="utf-8"))
        rev = data["nodes"]["nixpkgs"]["locked"]["rev"]
        return rev[:12]
    except Exception:
        return "unknown"


def check_upstream_cache_hashes(hashes: list[str]) -> set[str]:
    """Return subset of `hashes` present on https://cache.nixos.org."""
    unique = sorted({h for h in hashes if h})
    if not unique:
        return set()

    def probe(h: str) -> str | None:
        req = urllib.request.Request(
            f"https://cache.nixos.org/{h}.narinfo",
            method="HEAD",
            headers={"User-Agent": "ringo-publish-nix-cache/1"},
        )
        try:
            with urllib.request.urlopen(req, timeout=5) as resp:
                if 200 <= getattr(resp, "status", 0) < 300:
                    return h
        except Exception:
            return None
        return None

    hits: set[str] = set()
    with ThreadPoolExecutor(max_workers=NETWORK_MAX_WORKERS) as pool:
        for res in pool.map(probe, unique):
            if res:
                hits.add(res)
    return hits


def parse_narinfo_meta(text: str, now_iso: str) -> tuple[str, dict[str, Any]] | None:
    store_path = ""
    url = ""
    refs_raw: list[str] = []
    for line in text.splitlines():
        if line.startswith("StorePath:"):
            store_path = line.split(":", 1)[1].strip()
        elif line.startswith("URL:"):
            url = line.split(":", 1)[1].strip()
        elif line.startswith("References:"):
            refs_raw = [tok.strip() for tok in line.split(":", 1)[1].split() if tok.strip()]
    if not store_path.startswith("/nix/store/") or not url:
        return None
    h = store_path_hash(store_path)
    nar_name = os.path.basename(url)
    ref_hashes: list[str] = []
    for ref in refs_raw:
        rh = ref.split("-", 1)[0]
        if rh and rh != h and rh not in ref_hashes:
            ref_hashes.append(rh)
    return h, {
        "storePath": store_path,
        "nar": nar_name,
        "refs": ref_hashes,
        "updatedAt": now_iso,
    }


_GH_TOKEN_CACHE: str | None = None


class _StripAuthRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Strip Authorization/Accept headers when redirected across hosts (e.g. GitHub API -> blob storage)."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        new_req = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new_req is None:
            return None
        old_host = (urllib.parse.urlsplit(req.full_url).hostname or "").lower()
        new_host = (urllib.parse.urlsplit(newurl).hostname or "").lower()
        if old_host != new_host:
            for hdr_dict in (new_req.headers, new_req.unredirected_hdrs):
                for key in list(hdr_dict.keys()):
                    if key.lower() in ("authorization", "accept"):
                        hdr_dict.pop(key, None)
        return new_req


def _github_auth_token() -> str:
    global _GH_TOKEN_CACHE
    env_tok = (os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN") or "").strip()
    if env_tok:
        return env_tok
    if _GH_TOKEN_CACHE is not None:
        return _GH_TOKEN_CACHE
    try:
        res = subprocess.run(
            ["gh", "auth", "token"],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
        _GH_TOKEN_CACHE = res.stdout.strip() if res.returncode == 0 else ""
    except Exception:
        _GH_TOKEN_CACHE = ""
    return _GH_TOKEN_CACHE


def fetch_release_asset_text(meta: dict[str, Any], max_retries: int = 3) -> str | None:
    url = str(meta.get("url") or "").strip()
    api_url = str(meta.get("apiUrl") or "").strip()
    token = _github_auth_token()
    candidates: list[tuple[str, dict[str, str]]] = []
    if token and api_url:
        candidates.append(
            (
                api_url,
                {
                    "Authorization": f"Bearer {token}",
                    "Accept": "application/octet-stream",
                    "X-GitHub-Api-Version": "2022-11-28",
                    "User-Agent": "ringo-publish-nix-cache/1",
                },
            )
        )
    if url:
        candidates.append((url, {"User-Agent": "ringo-publish-nix-cache/1"}))
    if not candidates:
        return None

    opener = urllib.request.build_opener(_StripAuthRedirectHandler())
    for idx, (target_url, hdrs) in enumerate(candidates):
        has_fallback = idx + 1 < len(candidates)
        for attempt in range(1, max_retries + 1):
            req = urllib.request.Request(target_url, headers=hdrs)
            try:
                with opener.open(req, timeout=20) as resp:
                    return resp.read().decode("utf-8")
            except urllib.error.HTTPError as exc:
                if exc.code == 404:
                    return None
                if exc.code in (401, 403) and has_fallback:
                    log(
                        f"INFO: {meta.get('name', target_url)} returned HTTP {exc.code} via API; "
                        "falling back to direct release URL."
                    )
                    break
                if attempt == max_retries:
                    log(f"WARNING: failed downloading {meta.get('name', target_url)} ({exc})")
                    return None
            except Exception as exc:
                if attempt == max_retries:
                    log(f"WARNING: failed downloading {meta.get('name', target_url)}: {exc}")
                    return None
            time.sleep(attempt * 2)
    return None


def empty_manifest() -> dict[str, Any]:
    return {
        "schemaVersion": 1,
        "updatedAt": utc_now_iso(),
        "entries": {},
        "channels": {},
    }


def load_remote_manifest(existing_map: dict[str, dict[str, Any]]) -> dict[str, Any]:
    meta = existing_map.get(MANIFEST_ASSET_NAME)
    if not meta:
        return empty_manifest()
    raw = fetch_release_asset_text(meta)
    if not raw:
        raise RuntimeError(
            f"Failed to download existing {MANIFEST_ASSET_NAME}; aborting to prevent accidental cache pruning"
        )
    try:
        parsed = json.loads(raw)
        if not isinstance(parsed, dict) or parsed.get("schemaVersion") != 1:
            return empty_manifest()
        entries = parsed.get("entries")
        channels = parsed.get("channels")
        return {
            "schemaVersion": 1,
            "updatedAt": str(parsed.get("updatedAt") or utc_now_iso()),
            "entries": dict(entries) if isinstance(entries, dict) else {},
            "channels": dict(channels) if isinstance(channels, dict) else {},
        }
    except Exception as exc:
        log(f"WARNING: could not parse remote {MANIFEST_ASSET_NAME}: {exc}; rebuilding manifest")
        return empty_manifest()


def resolve_manifest_closure(
    *,
    root_hashes: set[str],
    existing_map: dict[str, dict[str, Any]],
    entries: dict[str, dict[str, Any]],
    now_iso: str,
    known_nars: set[str] | None = None,
) -> set[str]:
    """Resolve full transitive non-upstream closure starting from `root_hashes`.

    Walks `entries[h]["refs"]`, fetching any missing `.narinfo` assets from `existing_map`
    on demand, stopping automatically at upstream `cache.nixos.org` hashes (which are
    absent from both `entries` and `existing_map`).
    """
    valid_nars = set(existing_map.keys())
    if known_nars:
        valid_nars |= known_nars

    reachable: set[str] = set()
    frontier = sorted(h for h in root_hashes if h)
    seen: set[str] = set(frontier)
    fetched_count = 0

    while frontier:
        to_fetch = [
            h
            for h in frontier
            if (
                h not in entries
                or (
                    entries[h].get("nar")
                    and entries[h]["nar"] not in valid_nars
                    and f"{h}.narinfo" in existing_map
                )
            )
            and f"{h}.narinfo" in existing_map
        ]
        if to_fetch:

            def fetch_one(h: str) -> tuple[str, dict[str, Any] | None]:
                txt = fetch_release_asset_text(existing_map[f"{h}.narinfo"])
                if not txt:
                    return h, None
                parsed = parse_narinfo_meta(txt, now_iso)
                if not parsed:
                    return h, None
                _, info = parsed
                return h, info

            failed_fetches: list[str] = []
            with ThreadPoolExecutor(max_workers=NETWORK_MAX_WORKERS) as pool:
                for h, info in pool.map(fetch_one, to_fetch):
                    if info is not None:
                        entries[h] = info
                        fetched_count += 1
                    else:
                        failed_fetches.append(h)
            if failed_fetches:
                sample = ", ".join(f"{h}.narinfo" for h in failed_fetches[:5])
                raise RuntimeError(
                    f"Failed to download/parse {len(failed_fetches)} existing .narinfo asset(s) "
                    f"({sample}); aborting to prevent accidental cache pruning"
                )

        next_frontier: list[str] = []
        for h in frontier:
            info = entries.get(h)
            if not isinstance(info, dict):
                continue
            nar_name = str(info.get("nar") or "")
            if not nar_name or nar_name not in valid_nars:
                continue
            reachable.add(h)
            for ref_h in info.get("refs") or []:
                if not ref_h or ref_h in seen:
                    continue
                if ref_h in entries or f"{ref_h}.narinfo" in existing_map:
                    seen.add(ref_h)
                    next_frontier.append(ref_h)
        frontier = next_frontier

    if fetched_count:
        log(f"Indexed {fetched_count} existing .narinfo metadata entry/entries into manifest.")
    return reachable


def collect_root_hashes_from_flake(
    *,
    pkg_meta: dict[str, dict[str, Any]],
    included_pkgs: list[str],
    available_hashes: set[str],
) -> set[str]:
    roots: set[str] = set()
    for name in included_pkgs:
        for sp in pkg_meta[name]["storePaths"]:
            h = store_path_hash(sp)
            if h in available_hashes:
                roots.add(h)
    return roots


def flatten_and_verify_cache(cache_dir: Path, key_name: str) -> tuple[list[Path], list[Path], Path]:
    nar_dir = cache_dir / "nar"
    nar_files: list[Path] = []
    if nar_dir.is_dir():
        for entry in sorted(nar_dir.iterdir()):
            if not entry.is_file():
                continue
            dst = cache_dir / entry.name
            if dst.exists():
                raise RuntimeError(f"Asset name collision while flattening: {dst}")
            shutil.move(str(entry), str(dst))
            nar_files.append(dst)
        if any(nar_dir.iterdir()):
            raise RuntimeError(f"Unexpected leftover entries in {nar_dir}")
        nar_dir.rmdir()

    narinfo_files = sorted(cache_dir.glob("*.narinfo"))
    if not narinfo_files:
        raise RuntimeError("No .narinfo files produced by nix copy")

    url_re = re.compile(r"^URL:\s*nar/([^\s]+)\s*$", re.MULTILINE)
    expected_sig_prefix = f"Sig: {key_name}:"
    for nf in narinfo_files:
        text = nf.read_text(encoding="utf-8")
        if expected_sig_prefix not in text:
            raise RuntimeError(f"Missing signature ({expected_sig_prefix}...) in {nf.name}")
        match = url_re.search(text)
        if not match:
            raise RuntimeError(f"Expected 'URL: nar/...' line missing in {nf.name}")
        target_name = match.group(1)
        if not (cache_dir / target_name).is_file():
            raise RuntimeError(f"Flattened NAR file missing for {nf.name}: {target_name}")
        rewritten = url_re.sub(f"URL: {target_name}", text, count=1)
        nf.write_text(rewritten, encoding="utf-8")

    repacked = normalize_cache_dir_single_frame_zstd(cache_dir)
    if repacked:
        log(f"Normalized {repacked} multi-frame .nar.zst archive(s) to single-frame Zstd.")

    nar_files = sorted(cache_dir.glob("*.nar.zst"))
    flat_url_re = re.compile(r"^URL:\s*([^\s/]+)\s*$", re.MULTILINE)
    referenced_nars: set[str] = set()
    for nf in narinfo_files:
        text = nf.read_text(encoding="utf-8")
        if expected_sig_prefix not in text:
            raise RuntimeError(f"Missing signature ({expected_sig_prefix}...) in {nf.name}")
        m = flat_url_re.search(text)
        if not m:
            raise RuntimeError(f"Expected flat 'URL: <file>' line missing in {nf.name}")
        nar_path = cache_dir / m.group(1)
        if not nar_path.is_file():
            raise RuntimeError(f"Normalized NAR file missing for {nf.name}: {m.group(1)}")
        referenced_nars.add(m.group(1))
    for nar in nar_files:
        frames = count_zstd_frames(nar)
        if frames != 1:
            raise RuntimeError(f"NAR {nar.name} has {frames} zstd frames; expected strictly 1")

    cache_info = cache_dir / CACHE_INFO_ASSET_NAME
    cache_info.write_text(CACHE_INFO_CONTENT, encoding="utf-8")
    return nar_files, narinfo_files, cache_info


def get_release_assets(repo: str, tag: str) -> dict[str, dict[str, Any]] | None:
    res = run_cmd(
        ["gh", "release", "view", tag, "-R", repo, "--json", "assets,tagName"],
        capture=True,
        check=False,
    )
    if res.returncode != 0:
        return None
    data = json.loads(res.stdout.decode("utf-8"))
    return {a["name"]: a for a in data.get("assets", [])}


def gh_upload_batch(repo: str, tag: str, batch: list[Path], max_retries: int = 3) -> None:
    cmd = ["gh", "release", "upload", tag, "-R", repo, "--clobber"] + [str(p) for p in batch]
    for attempt in range(1, max_retries + 1):
        res = run_cmd(cmd, capture=True, check=False)
        if res.returncode == 0:
            return
        err = res.stderr.decode("utf-8", errors="replace").strip()
        if attempt == max_retries:
            raise RuntimeError(f"gh release upload failed after {max_retries} attempts:\n{err}")
        wait_s = attempt * 4
        log(f"Upload batch failed (attempt {attempt}/{max_retries}), retrying in {wait_s}s: {err}")
        time.sleep(wait_s)


def upload_phase(repo: str, tag: str, label: str, files: list[Path]) -> None:
    if not files:
        return
    total_batches = (len(files) + UPLOAD_BATCH_SIZE - 1) // UPLOAD_BATCH_SIZE
    log(f"Uploading {label}: {len(files)} file(s) in {total_batches} batch(es) ...")
    for idx in range(0, len(files), UPLOAD_BATCH_SIZE):
        batch = files[idx : idx + UPLOAD_BATCH_SIZE]
        log(f"  {label} batch {idx // UPLOAD_BATCH_SIZE + 1}/{total_batches} ({len(batch)} files)")
        gh_upload_batch(repo, tag, batch)


def gh_delete_asset(repo: str, tag: str, name: str, max_retries: int = 3) -> None:
    cmd = ["gh", "release", "delete-asset", tag, name, "-R", repo, "--yes"]
    for attempt in range(1, max_retries + 1):
        res = run_cmd(cmd, capture=True, check=False)
        if res.returncode == 0:
            return
        err = res.stderr.decode("utf-8", errors="replace").strip()
        err_low = err.lower()
        if "404" in err_low or "not found" in err_low or "no asset" in err_low:
            return
        if attempt == max_retries:
            raise RuntimeError(f"gh release delete-asset {name} failed:\n{err}")
        time.sleep(attempt * 3)


def delete_assets_ordered(repo: str, tag: str, names: list[str]) -> None:
    """Delete stale assets safely: remove `.narinfo` pointers FIRST, then `.nar.zst` blobs."""
    if not names:
        return
    narinfos = sorted(n for n in names if n.endswith(".narinfo"))
    others = sorted(n for n in names if not n.endswith(".narinfo"))

    if narinfos:
        log(f"Deleting {len(narinfos)} old .narinfo asset(s) first ...")
        with ThreadPoolExecutor(max_workers=DELETE_MAX_WORKERS) as pool:
            list(pool.map(lambda n: gh_delete_asset(repo, tag, n), narinfos))
    if others:
        log(f"Deleting {len(others)} old NAR/other asset(s) ...")
        with ThreadPoolExecutor(max_workers=DELETE_MAX_WORKERS) as pool:
            list(pool.map(lambda n: gh_delete_asset(repo, tag, n), others))


def build_release_notes(
    *,
    nixpkgs_rev: str,
    included_count: int,
    excluded_pkgs: list[str],
    uploaded_paths: int,
    total_assets: int,
    compressed_mib: float,
    pubkey: str,
    tag: str,
    repo: str,
    main_count: int = 0,
    stable_count: int = 0,
) -> str:
    now = dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%d %H:%M UTC")
    cache_url = f"https://github.com/{repo}/releases/download/{tag}"
    free_slots = max(0, GITHUB_RELEASE_ASSET_LIMIT - total_assets)
    return (
        f"Signed Nix binary cache for Ringo OSS custom packages & curated UI/patched extras.\n\n"
        f"- **Updated**: `{now}`\n"
        f"- **nixpkgs rev**: `{nixpkgs_rev}`\n"
        f"- **Cached targets (packages + cacheExtras)**: {included_count}\n"
        f"- **Tracked active closures**: `main` = {main_count} paths, `stable` = {stable_count} paths\n"
        f"- **Uploaded store paths (latest run)**: {uploaded_paths}\n"
        f"- **Latest run compressed NAR size**: {compressed_mib:.1f} MiB (`zstd`)\n"
        f"- **Total release assets**: {total_assets} / {GITHUB_RELEASE_ASSET_LIMIT} ({free_slots} free)\n"
        f"- **Excluded (license / unfree)**: {', '.join(f'`{p}`' for p in sorted(excluded_pkgs))}\n"
        f"- **Substituter URL**: `{cache_url}`\n"
        f"- **Public Key**: `{pubkey}`\n"
    )


def plan_matrix(missing_pkgs: list[str]) -> dict[str, Any]:
    missing_set = set(missing_pkgs)
    assigned: set[str] = set()
    include: list[dict[str, str]] = []

    extras = sorted(p for p in missing_set if p.startswith(EXTRA_PREFIX))
    if extras:
        include.append({"shard": "cache-extras", "packages": ",".join(extras)})
        assigned.update(extras)

    for shard_name, group_pkgs in SHARD_GROUPS:
        matched = sorted(p for p in missing_set if p in group_pkgs)
        if matched:
            include.append({"shard": shard_name, "packages": ",".join(matched)})
            assigned.update(matched)

    remainder = sorted(p for p in missing_pkgs if p not in assigned)
    if remainder:
        include.append({"shard": "misc-and-patched", "packages": ",".join(remainder)})
    return {"include": include}


def copy_to_target_store(
    *,
    target_store: str,
    key_file: Path,
    selected_paths: list[str],
    dry_run: bool,
) -> None:
    if not target_store or not selected_paths:
        return
    if dry_run:
        log(f"DRY RUN: would sign & copy {len(selected_paths)} path(s) to {target_store}")
        return
    log(f"Signing {len(selected_paths)} path(s) and copying to external target store {target_store} ...")
    run_cmd(["nix", "store", "sign", "--key-file", str(key_file)] + selected_paths)
    run_cmd(["nix", "copy", "--to", target_store] + selected_paths)
    log(f"External target store sync complete: {target_store}")


def collect_deps_artifacts_paths(flake_dir: Path, target_pkgs: list[str]) -> list[str]:
    """Return existing local `/nix/store` cargoDepsArtifacts paths for external store caching."""
    bare = [p for p in target_pkgs if not p.startswith(EXTRA_PREFIX)]
    if not bare:
        return []
    expr = f"""
let
  fl = builtins.getFlake "{flake_dir.as_posix()}";
  ps = fl.packages.x86_64-linux;
  names = {json.dumps(bare)};
in
builtins.filter (x: x != null) (map (n:
  let p = ps.${{n}} or null; in
  if p != null && p ? cargoDepsArtifacts && p.cargoDepsArtifacts != null then
    p.cargoDepsArtifacts.outPath
  else
    null
) names)
"""
    res = run_cmd(["nix", "eval", "--impure", "--json", "--expr", expr], capture=True, check=False)
    if res.returncode != 0:
        return []
    try:
        paths = json.loads(res.stdout.decode("utf-8"))
    except Exception:
        return []
    return sorted({p for p in paths if isinstance(p, str) and p.startswith("/nix/store/") and os.path.exists(p)})


def export_single_path_one_pass(
    *,
    cache_dir: Path,
    store_dir: str,
    full_path: str,
    meta: dict[str, Any],
    key_text: str,
    pubkey: str,
) -> tuple[Path, Path]:
    """Stream `nix store dump-path` directly into single-frame `zstd -T1 -3` and write signed `.narinfo`."""
    store_prefix = store_dir.rstrip("/") + "/"
    refs_basenames = sorted(
        {
            r[len(store_prefix) :] if r.startswith(store_prefix) else os.path.basename(r)
            for r in (meta.get("references") or [])
            if r
        }
    )
    deriver_raw = meta.get("deriver")
    deriver_base = os.path.basename(deriver_raw) if isinstance(deriver_raw, str) and deriver_raw else None

    fd, tmp_raw = tempfile.mkstemp(dir=cache_dir, prefix=".nar-", suffix=".nar.zst")
    os.close(fd)
    tmp_nar = Path(tmp_raw)
    nar_sha = hashlib.sha256()
    nar_size = 0

    dump: subprocess.Popen[bytes] | None = None
    enc: subprocess.Popen[bytes] | None = None
    try:
        dump = subprocess.Popen(
            ["nix", "store", "dump-path", full_path],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        enc = subprocess.Popen(
            ["zstd", "-T1", "-3", "-c", "-f", "-o", str(tmp_nar)],
            stdin=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        assert dump.stdout is not None and enc.stdin is not None
        try:
            while True:
                chunk = dump.stdout.read(1024 * 1024)
                if not chunk:
                    break
                nar_sha.update(chunk)
                nar_size += len(chunk)
                enc.stdin.write(chunk)
        finally:
            try:
                enc.stdin.flush()
            except Exception:
                pass
            enc.stdin.close()
            dump.stdout.close()

        enc_err = enc.stderr.read().decode("utf-8", errors="replace").strip() if enc.stderr else ""
        dump_err = dump.stderr.read().decode("utf-8", errors="replace").strip() if dump.stderr else ""
        if enc.stderr is not None:
            enc.stderr.close()
        if dump.stderr is not None:
            dump.stderr.close()
        if dump.wait() != 0:
            raise RuntimeError(f"nix store dump-path failed for {full_path}: {dump_err}")
        if enc.wait() != 0:
            raise RuntimeError(f"zstd compression failed for {full_path}: {enc_err}")

        exp_nar_size = meta.get("narSize")
        if isinstance(exp_nar_size, int) and nar_size != exp_nar_size:
            raise RuntimeError(
                f"NAR size mismatch for {full_path}: expected {exp_nar_size}, got {nar_size}"
            )

        file_sha = hashlib.sha256()
        file_size = 0
        with tmp_nar.open("rb") as fh:
            while True:
                block = fh.read(1024 * 1024)
                if not block:
                    break
                file_sha.update(block)
                file_size += len(block)

        file_hash_nix32 = nixbase32_encode(file_sha.digest())
        nar_hash_nix32 = f"sha256:{nixbase32_encode(nar_sha.digest())}"
        final_nar = cache_dir / f"{file_hash_nix32}.nar.zst"
        os.replace(tmp_nar, final_nar)
        tmp_nar = final_nar

        frames = count_zstd_frames(final_nar)
        if frames != 1:
            raise RuntimeError(f"NAR {final_nar.name} has {frames} zstd frames; expected 1")

        ref_full_paths = [f"{store_prefix}{b}" for b in refs_basenames]
        fingerprint = f"1;{full_path};{nar_hash_nix32};{nar_size};{','.join(ref_full_paths)}"
        sig_line = sign_nix_fingerprint(key_text, fingerprint.encode("utf-8"))
        if not verify_nix_fingerprint(pubkey, fingerprint.encode("utf-8"), sig_line):
            raise RuntimeError(f"Internal Ed25519 signature verification failed for {full_path}")

        narinfo_lines = [
            f"StorePath: {full_path}",
            f"URL: {final_nar.name}",
            "Compression: zstd",
            f"FileHash: sha256:{file_hash_nix32}",
            f"FileSize: {file_size}",
            f"NarHash: {nar_hash_nix32}",
            f"NarSize: {nar_size}",
            f"References: {' '.join(refs_basenames)}" if refs_basenames else "References: ",
        ]
        if deriver_base:
            narinfo_lines.append(f"Deriver: {deriver_base}")
        narinfo_lines.append(f"Sig: {sig_line}")

        narinfo_path = cache_dir / f"{store_path_hash(full_path)}.narinfo"
        narinfo_path.write_text("\n".join(narinfo_lines) + "\n", encoding="utf-8")
        return final_nar, narinfo_path
    except BaseException:
        for proc in (dump, enc):
            if proc is not None and proc.poll() is None:
                proc.kill()
                proc.wait()
        tmp_nar.unlink(missing_ok=True)
        raise


def compute_protected_plan(
    *,
    flake_dir: Path | None,
    include_extras: bool,
    partial_upload: bool,
    existing_map: dict[str, dict[str, Any]],
    uploaded_entries: dict[str, dict[str, Any]],
    known_nars: set[str],
    mark_channel: str,
    now_iso: str,
) -> tuple[dict[str, Any], set[str], int, list[str], str]:
    """Load remote manifest, merge `uploaded_entries`, resolve active closures, and
    return `(manifest, protected_assets, included_count, excluded_pkgs, nixpkgs_rev)`.
    """
    manifest = load_remote_manifest(existing_map)
    entries: dict[str, dict[str, Any]] = manifest["entries"]
    for h, info in uploaded_entries.items():
        entries[h] = info

    channels: dict[str, Any] = manifest["channels"]
    prev_main_hashes = set((channels.get("main") or {}).get("hashes") or [])
    prev_stable_hashes = set((channels.get("stable") or {}).get("hashes") or [])

    included_count = 0
    excluded_pkgs: list[str] = []
    nixpkgs_rev = "unknown"

    if flake_dir is not None and (flake_dir / "flake.nix").is_file():
        nixpkgs_rev = read_nixpkgs_short_rev(flake_dir / "flake.lock")
        pkg_meta = evaluate_package_licenses(flake_dir, include_extras=include_extras)
        included_pkgs, excluded_pkgs = filter_targets(pkg_meta)
        included_count = len(included_pkgs)
        available_hashes = {
            name[: -len(".narinfo")] for name in existing_map if name.endswith(".narinfo")
        } | set(uploaded_entries.keys())
        flake_root_hashes = collect_root_hashes_from_flake(
            pkg_meta=pkg_meta,
            included_pkgs=included_pkgs,
            available_hashes=available_hashes,
        )
        resolved_flake_hashes = resolve_manifest_closure(
            root_hashes=flake_root_hashes,
            existing_map=existing_map,
            entries=entries,
            now_iso=now_iso,
            known_nars=known_nars,
        )
        if flake_root_hashes and not resolved_flake_hashes:
            raise RuntimeError(
                f"Resolved 0 reachable hashes from {len(flake_root_hashes)} flake root(s); "
                "aborting to prevent accidental cache pruning"
            )
        if partial_upload:
            prev_main_resolved = resolve_manifest_closure(
                root_hashes=prev_main_hashes,
                existing_map=existing_map,
                entries=entries,
                now_iso=now_iso,
                known_nars=known_nars,
            )
            main_hashes = prev_main_resolved | resolved_flake_hashes | set(uploaded_entries.keys())
        else:
            main_hashes = resolved_flake_hashes
        main_roots = sorted(flake_root_hashes)
    else:
        combined_roots = prev_main_hashes | set(uploaded_entries.keys())
        main_hashes = resolve_manifest_closure(
            root_hashes=combined_roots,
            existing_map=existing_map,
            entries=entries,
            now_iso=now_iso,
            known_nars=known_nars,
        )
        main_roots = sorted(combined_roots)

    channels["main"] = {
        "rev": nixpkgs_rev,
        "updatedAt": now_iso,
        "roots": main_roots,
        "hashes": sorted(main_hashes),
    }

    if mark_channel:
        stable_hashes = set(main_hashes)
        channels[mark_channel] = {
            "rev": nixpkgs_rev,
            "updatedAt": now_iso,
            "roots": main_roots,
            "hashes": sorted(stable_hashes),
        }
    else:
        stable_hashes = resolve_manifest_closure(
            root_hashes=prev_stable_hashes,
            existing_map=existing_map,
            entries=entries,
            now_iso=now_iso,
            known_nars=known_nars,
        )
        if prev_stable_hashes:
            channels["stable"] = {
                "rev": (channels.get("stable") or {}).get("rev", "unknown"),
                "updatedAt": (channels.get("stable") or {}).get("updatedAt", now_iso),
                "roots": sorted(prev_stable_hashes & set((channels.get("stable") or {}).get("roots") or prev_stable_hashes)),
                "hashes": sorted(stable_hashes),
            }

    protected_hashes = main_hashes | stable_hashes
    # Trim manifest entries to protected hashes so cache-manifest.json stays compact.
    manifest["entries"] = {h: entries[h] for h in sorted(protected_hashes) if h in entries}
    manifest["updatedAt"] = now_iso

    protected_assets: set[str] = {CACHE_INFO_ASSET_NAME, MANIFEST_ASSET_NAME}
    for h in protected_hashes:
        protected_assets.add(f"{h}.narinfo")
        info = manifest["entries"].get(h)
        if info and info.get("nar"):
            protected_assets.add(str(info["nar"]))

    return manifest, protected_assets, included_count, excluded_pkgs, nixpkgs_rev


def select_stage1_prune_candidates(
    *,
    existing_map: dict[str, dict[str, Any]],
    protected_assets: set[str],
    to_remove_count: int,
) -> list[str]:
    candidates = sorted(
        (meta.get("createdAt", ""), name)
        for name, meta in existing_map.items()
        if name not in protected_assets
    )
    if len(candidates) < to_remove_count:
        raise RuntimeError(
            f"Projected assets exceed max_assets even after removing all {len(candidates)} "
            f"unprotected assets (need to remove {to_remove_count}). Refusing to break protected "
            "main/stable closures."
        )
    return [name for _, name in candidates[:to_remove_count]]


def publish_cache_dir_to_release(
    *,
    cache_dir: Path | None,
    nar_files: list[Path],
    narinfo_files: list[Path],
    cache_info: Path | None,
    existing: dict[str, dict[str, Any]] | None,
    repo: str,
    tag: str,
    max_assets: int,
    headroom_assets: int,
    nixpkgs_rev: str,
    included_count: int,
    excluded_pkgs: list[str],
    uploaded_paths_count: int,
    pubkey: str,
    flake_dir: Path | None,
    include_extras: bool,
    partial_upload: bool,
    auto_prune: bool,
    mark_channel: str,
    dry_run: bool,
) -> int:
    now_iso = utc_now_iso()
    existing_map = dict(existing) if existing is not None else {}

    uploaded_entries: dict[str, dict[str, Any]] = {}
    for nf in narinfo_files:
        parsed = parse_narinfo_meta(nf.read_text(encoding="utf-8"), now_iso)
        if parsed:
            uploaded_entries[parsed[0]] = parsed[1]

    known_nars = {p.name for p in nar_files}
    manifest, protected_assets, resolved_inc, resolved_exc, resolved_rev = compute_protected_plan(
        flake_dir=flake_dir,
        include_extras=include_extras,
        partial_upload=partial_upload,
        existing_map=existing_map,
        uploaded_entries=uploaded_entries,
        known_nars=known_nars,
        mark_channel=mark_channel,
        now_iso=now_iso,
    )
    if resolved_inc > included_count:
        included_count = resolved_inc
    if resolved_exc and not excluded_pkgs:
        excluded_pkgs = resolved_exc
    if nixpkgs_rev == "unknown" and resolved_rev != "unknown":
        nixpkgs_rev = resolved_rev

    compressed_bytes = sum(p.stat().st_size for p in nar_files)
    compressed_mib = compressed_bytes / (1024 * 1024)
    new_nars = [p for p in nar_files if p.name not in existing_map]

    with tempfile.TemporaryDirectory(prefix="ringo-manifest-") as tmp_meta_raw:
        meta_dir = Path(tmp_meta_raw)
        if cache_info is None:
            cache_info = meta_dir / CACHE_INFO_ASSET_NAME
            cache_info.write_text(CACHE_INFO_CONTENT, encoding="utf-8")
        manifest_path = (cache_dir if cache_dir is not None else meta_dir) / MANIFEST_ASSET_NAME
        manifest_path.write_text(
            json.dumps(manifest, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )

        all_upload_names = {p.name for p in (new_nars + narinfo_files + [cache_info, manifest_path])}
        projected_names = set(existing_map.keys()) | all_upload_names
        stage2_stale = sorted(n for n in projected_names if n not in protected_assets)
        projected_after_prune = (
            len(projected_names) - len(stage2_stale) if auto_prune else len(projected_names)
        )
        if projected_after_prune > max_assets:
            raise RuntimeError(
                f"Active protected assets ({projected_after_prune}) exceed --max-assets={max_assets}"
            )

        top_excluded = sorted(
            p for p in excluded_pkgs if p not in {"installer-iso", f"{EXTRA_PREFIX}installer-iso"}
        )
        main_count = len((manifest["channels"].get("main") or {}).get("hashes") or [])
        stable_count = len((manifest["channels"].get("stable") or {}).get("hashes") or [])

        notes = build_release_notes(
            nixpkgs_rev=nixpkgs_rev,
            included_count=included_count,
            excluded_pkgs=top_excluded,
            uploaded_paths=uploaded_paths_count,
            total_assets=projected_after_prune,
            compressed_mib=compressed_mib,
            pubkey=pubkey,
            tag=tag,
            repo=repo,
            main_count=main_count,
            stable_count=stable_count,
        )

        if dry_run:
            log("DRY RUN complete — skipping GitHub Release upload/prune.")
            log(
                f"Would upload: {len(new_nars)} new .nar.zst, {len(narinfo_files)} .narinfo, "
                f"1 {CACHE_INFO_ASSET_NAME}, 1 {MANIFEST_ASSET_NAME}"
            )
            log(
                f"Protected closures: main={main_count}, stable={stable_count}, "
                f"protected_assets={len(protected_assets)}"
            )
            if auto_prune:
                log(
                    f"Would prune {len(stage2_stale)} stale asset(s) post-upload; "
                    f"projected final release assets: {projected_after_prune} / "
                    f"{GITHUB_RELEASE_ASSET_LIMIT} ({GITHUB_RELEASE_ASSET_LIMIT - projected_after_prune} free)"
                )
            else:
                log(
                    f"Auto-prune disabled; projected release assets: {len(projected_names)} / "
                    f"{GITHUB_RELEASE_ASSET_LIMIT}"
                )
            print(notes)
            return 0

        if existing is None:
            log(f"Creating release {tag} in {repo} ...")
            run_cmd(
                [
                    "gh",
                    "release",
                    "create",
                    tag,
                    "-R",
                    repo,
                    "--target",
                    "main",
                    "--latest=false",
                    "--title",
                    "Ringo Nix Binary Cache",
                    "--notes",
                    notes,
                ]
            )
            existing_map = {}

        # Stage 1: pre-upload cap guard — stay <= max_assets while keeping main|stable safe.
        projected_pre_upload = set(existing_map.keys()) | all_upload_names
        if len(projected_pre_upload) > max_assets:
            to_remove_count = len(projected_pre_upload) - max_assets
            stage1_prune = select_stage1_prune_candidates(
                existing_map=existing_map,
                protected_assets=protected_assets,
                to_remove_count=to_remove_count,
            )
            log(
                f"Stage 1 pre-upload prune: deleting {len(stage1_prune)} old unprotected "
                f"asset(s) to stay <= {max_assets} ..."
            )
            delete_assets_ordered(repo, tag, stage1_prune)
            for name in stage1_prune:
                existing_map.pop(name, None)

        # Strict atomic ordering:
        # 1. new .nar.zst FIRST
        # 2. .narinfo SECOND
        # 3. nix-cache-info THIRD
        # 4. cache-manifest.json FOURTH
        upload_phase(repo, tag, "new .nar.zst", new_nars)
        upload_phase(repo, tag, ".narinfo", narinfo_files)
        if CACHE_INFO_ASSET_NAME not in existing_map or narinfo_files:
            upload_phase(repo, tag, CACHE_INFO_ASSET_NAME, [cache_info])
        upload_phase(repo, tag, MANIFEST_ASSET_NAME, [manifest_path])

        # Stage 2: post-upload cleanup of old generations not in main|stable.
        current_names_after_upload = set(existing_map.keys()) | all_upload_names
        final_count = len(current_names_after_upload)
        if auto_prune:
            post_stale = sorted(n for n in current_names_after_upload if n not in protected_assets)
            if post_stale:
                log(
                    f"Stage 2 auto-prune: deleting {len(post_stale)} stale/orphaned asset(s) "
                    f"(keeping {len(protected_assets)} active main/stable assets) ..."
                )
                delete_assets_ordered(repo, tag, post_stale)
                current_names_after_upload -= set(post_stale)
            final_count = len(current_names_after_upload)

        free_slots = GITHUB_RELEASE_ASSET_LIMIT - final_count
        log(
            f"Total release assets: {final_count} / {GITHUB_RELEASE_ASSET_LIMIT} "
            f"({free_slots} free)"
        )
        if final_count > max_assets:
            raise RuntimeError(
                f"Release asset count {final_count} exceeded --max-assets={max_assets}"
            )
        if mark_channel and free_slots < headroom_assets:
            log(
                f"WARNING: free asset headroom ({free_slots}) is below target "
                f"--headroom-assets={headroom_assets}"
            )

        notes = build_release_notes(
            nixpkgs_rev=nixpkgs_rev,
            included_count=included_count,
            excluded_pkgs=top_excluded,
            uploaded_paths=uploaded_paths_count,
            total_assets=final_count,
            compressed_mib=compressed_mib,
            pubkey=pubkey,
            tag=tag,
            repo=repo,
            main_count=main_count,
            stable_count=stable_count,
        )
        run_cmd(
            ["gh", "release", "edit", tag, "-R", repo, "--notes", notes],
            capture=True,
        )
        log(f"Published binary cache to https://github.com/{repo}/releases/tag/{tag}")
        return 0


def merge_and_upload_staged(
    *,
    staged_dirs: list[Path],
    repo: str,
    tag: str,
    key_file: Path,
    flake_dir: Path | None,
    include_extras: bool,
    max_assets: int,
    headroom_assets: int,
    auto_prune: bool,
    mark_channel: str,
    partial_upload: bool = False,
    dry_run: bool,
) -> int:
    pubkey = resolve_public_key(key_file)
    key_name = pubkey.split(":", 1)[0]
    existing = get_release_assets(repo, tag)

    with tempfile.TemporaryDirectory(prefix="ringo-nix-cache-merge-") as tmp_raw:
        merged_dir = Path(tmp_raw) / "merged"
        merged_dir.mkdir(parents=True, exist_ok=True)
        nar_by_name: dict[str, Path] = {}
        narinfo_by_name: dict[str, Path] = {}
        selected_paths: set[str] = set()
        excluded_pkgs: set[str] = set()
        nixpkgs_rev = "unknown"
        included_count = 0

        for sdir in staged_dirs:
            if not sdir.is_dir():
                raise RuntimeError(f"Staged directory not found: {sdir}")
            meta_file = sdir / "meta.json"
            if meta_file.is_file():
                meta = json.loads(meta_file.read_text(encoding="utf-8"))
                nixpkgs_rev = meta.get("nixpkgs_rev") or nixpkgs_rev
                included_count = max(included_count, int(meta.get("included_count", 0)))
                excluded_pkgs.update(meta.get("excluded_pkgs") or [])
                selected_paths.update(meta.get("selected_paths") or [])
            for nf in sorted(sdir.glob("*.narinfo")):
                dst = merged_dir / nf.name
                shutil.copy2(nf, dst)
                narinfo_by_name[nf.name] = dst
            for nar in sorted(sdir.glob("*.nar.zst")):
                dst = merged_dir / nar.name
                if not dst.exists():
                    shutil.copy2(nar, dst)
                nar_by_name[nar.name] = dst

        has_flake = flake_dir is not None and (flake_dir / "flake.nix").is_file()
        if not narinfo_by_name:
            if not has_flake:
                log("No new .narinfo files across staged shard directories; nothing to publish.")
                return 0
            log(
                "No new .narinfo files across staged shard directories; reconciling manifest "
                "and pruning stale assets ..."
            )
            return publish_cache_dir_to_release(
                cache_dir=None,
                nar_files=[],
                narinfo_files=[],
                cache_info=None,
                existing=existing,
                repo=repo,
                tag=tag,
                max_assets=max_assets,
                headroom_assets=headroom_assets,
                nixpkgs_rev=nixpkgs_rev,
                included_count=included_count,
                excluded_pkgs=sorted(excluded_pkgs),
                uploaded_paths_count=0,
                pubkey=pubkey,
                flake_dir=flake_dir,
                include_extras=include_extras,
                partial_upload=partial_upload,
                auto_prune=auto_prune,
                mark_channel=mark_channel,
                dry_run=dry_run,
            )

        url_re = re.compile(r"^URL:\s*([^\s]+)\s*$", re.MULTILINE)
        expected_sig_prefix = f"Sig: {key_name}:"
        for nf in narinfo_by_name.values():
            text = nf.read_text(encoding="utf-8")
            if expected_sig_prefix not in text:
                raise RuntimeError(f"Missing signature ({expected_sig_prefix}...) in {nf.name}")
            m = url_re.search(text)
            if not m:
                raise RuntimeError(f"Expected 'URL: ...' line missing in {nf.name}")
            nar_name = os.path.basename(m.group(1))
            if nar_name not in nar_by_name:
                raise RuntimeError(f"Staged NAR missing for {nf.name}: {nar_name}")

        cache_info = merged_dir / CACHE_INFO_ASSET_NAME
        cache_info.write_text(CACHE_INFO_CONTENT, encoding="utf-8")
        run_cmd(["nix", "store", "info", "--store", f"file://{merged_dir.as_posix()}"], capture=True)

        nar_files = sorted(nar_by_name.values())
        narinfo_files = sorted(narinfo_by_name.values())
        for nar in nar_files:
            if nar.name.endswith(".nar.zst"):
                frames = count_zstd_frames(nar)
                if frames != 1:
                    raise RuntimeError(
                        f"Staged NAR {nar.name} has {frames} zstd frames; expected strictly 1"
                    )
        if len(nar_files) + len(narinfo_files) + 2 > max_assets:
            raise RuntimeError(
                f"Merged upload needs {len(nar_files) + len(narinfo_files) + 2} assets, "
                f"exceeding --max-assets={max_assets}"
            )

        return publish_cache_dir_to_release(
            cache_dir=merged_dir,
            nar_files=nar_files,
            narinfo_files=narinfo_files,
            cache_info=cache_info,
            existing=existing,
            repo=repo,
            tag=tag,
            max_assets=max_assets,
            headroom_assets=headroom_assets,
            nixpkgs_rev=nixpkgs_rev,
            included_count=included_count,
            excluded_pkgs=sorted(excluded_pkgs),
            uploaded_paths_count=len(selected_paths) or len(narinfo_files),
            pubkey=pubkey,
            flake_dir=flake_dir if has_flake else None,
            include_extras=include_extras,
            partial_upload=partial_upload,
            auto_prune=auto_prune,
            mark_channel=mark_channel,
            dry_run=dry_run,
        )


def _download_asset_file(url: str, dest: Path, max_retries: int = 3) -> None:
    for attempt in range(1, max_retries + 1):
        req = urllib.request.Request(url, headers={"User-Agent": "ringo-publish-nix-cache/1"})
        try:
            with urllib.request.urlopen(req, timeout=60) as resp, dest.open("wb") as out:
                shutil.copyfileobj(resp, out, length=1024 * 1024)
            return
        except Exception as exc:
            if attempt == max_retries:
                raise RuntimeError(f"Failed downloading release asset {dest.name} from {url}: {exc}") from exc
            time.sleep(attempt * 2)


def repack_release_multiframe_assets(*, repo: str, tag: str, dry_run: bool) -> int:
    """Inspect all .nar.zst assets on a GitHub Release and repack multi-frame ones to 1 frame."""
    existing = get_release_assets(repo, tag)
    if existing is None:
        raise RuntimeError(f"Release {tag} not found in {repo}")

    narinfo_assets = sorted(name for name in existing if name.endswith(".narinfo"))
    if not narinfo_assets:
        log(f"No .narinfo assets found on {repo}@{tag}.")
        return 0

    manifest = load_remote_manifest(existing)
    now_iso = utc_now_iso()

    with tempfile.TemporaryDirectory(prefix="ringo-repack-cache-") as tmp_raw:
        work_dir = Path(tmp_raw)
        log(f"Downloading {len(narinfo_assets)} .narinfo asset(s) from {repo}@{tag} ...")

        def fetch_nf(name: str) -> tuple[Path, str]:
            txt = fetch_release_asset_text(existing[name])
            if txt is None:
                raise RuntimeError(f"Failed to download {name} from {repo}@{tag}")
            p = work_dir / name
            p.write_text(txt, encoding="utf-8")
            return p, txt

        with ThreadPoolExecutor(max_workers=NETWORK_MAX_WORKERS) as pool:
            nf_items = list(pool.map(fetch_nf, narinfo_assets))

        nar_to_refs: dict[str, list[tuple[Path, dict[str, str]]]] = {}
        all_referenced_nars: set[str] = set()
        for nf_path, txt in nf_items:
            fields = _parse_narinfo_fields(txt)
            url_val = fields.get("URL", "")
            nar_name = os.path.basename(url_val)
            if nar_name:
                all_referenced_nars.add(nar_name)
            comp_val = fields.get("Compression", "")
            if nar_name and (nar_name.endswith(".nar.zst") or comp_val == "zstd"):
                nar_to_refs.setdefault(nar_name, []).append((nf_path, fields))

        missing_nars = [n for n in sorted(nar_to_refs) if n not in existing]
        if missing_nars:
            log(f"WARNING: {len(missing_nars)} .narinfo reference(s) point to missing release assets: {missing_nars[:5]}")

        present_nars = [n for n in sorted(nar_to_refs) if n in existing]
        log(f"Checking zstd frame counts for {len(present_nars)} .nar.zst release asset(s) ...")

        new_nar_paths: list[Path] = []
        updated_narinfos: list[Path] = []
        obsolete_nars: list[str] = []

        def inspect_and_repack(nar_name: str) -> tuple[str, int, Path | None, int, str, int, list[tuple[Path, dict[str, str]]]]:
            local_nar = work_dir / nar_name
            _download_asset_file(str(existing[nar_name]["url"]), local_nar)
            frames = count_zstd_frames(local_nar)
            old_size = local_nar.stat().st_size
            if frames <= 1:
                local_nar.unlink(missing_ok=True)
                return nar_name, frames, None, old_size, "", old_size, nar_to_refs[nar_name]

            if dry_run:
                local_nar.unlink(missing_ok=True)
                return nar_name, frames, local_nar, old_size, "", old_size, nar_to_refs[nar_name]

            refs = nar_to_refs[nar_name]
            exp_hashes = {f.get("NarHash") for _, f in refs if f.get("NarHash")}
            exp_sizes = {
                int(f["NarSize"])
                for _, f in refs
                if f.get("NarSize") and f["NarSize"].isdigit()
            }
            if len(exp_hashes) > 1 or len(exp_sizes) > 1:
                raise RuntimeError(f"Conflicting NarHash/NarSize references for {nar_name}")
            repacked_path, file_hash, new_size = repack_nar_to_single_frame_zstd(
                local_nar,
                expected_nar_hash=next(iter(exp_hashes), None),
                expected_nar_size=next(iter(exp_sizes), None),
            )
            if repacked_path != local_nar:
                local_nar.unlink(missing_ok=True)
            return nar_name, frames, repacked_path, old_size, file_hash, new_size, refs

        with ThreadPoolExecutor(max_workers=4) as pool:
            inspected = list(pool.map(inspect_and_repack, present_nars))

        multiframe_found = 0
        for nar_name, frames, repacked_path, old_size, file_hash, new_size, refs in inspected:
            if frames <= 1:
                continue
            multiframe_found += 1
            if dry_run:
                log(
                    f"  DRY RUN would repack {nar_name} ({frames} frames, "
                    f"{old_size / (1024 * 1024):.2f} MiB, {len(refs)} .narinfo)"
                )
                continue

            assert repacked_path is not None
            new_nar_paths.append(repacked_path)
            all_referenced_nars.add(repacked_path.name)
            if repacked_path.name != nar_name:
                obsolete_nars.append(nar_name)
            for nf_path, _fields in refs:
                orig_text = nf_path.read_text(encoding="utf-8")
                rewritten = rewrite_narinfo_for_nar(
                    orig_text,
                    new_url=repacked_path.name,
                    new_file_hash=file_hash,
                    new_file_size=new_size,
                )
                if "Sig:" in orig_text and "Sig:" not in rewritten:
                    raise RuntimeError(f"Lost Sig while rewriting {nf_path.name}")
                nf_path.write_text(rewritten, encoding="utf-8")
                updated_narinfos.append(nf_path)
                h = nf_path.name[: -len(".narinfo")]
                parsed = parse_narinfo_meta(rewritten, now_iso)
                if parsed:
                    manifest.setdefault("entries", {})[h] = parsed[1]

            log(
                f"  Repacked {nar_name} ({frames} frames, {old_size / (1024 * 1024):.2f} MiB) -> "
                f"{repacked_path.name} (1 frame, {new_size / (1024 * 1024):.2f} MiB)"
            )

        if multiframe_found == 0:
            log(f"All {len(present_nars)} .nar.zst assets on {repo}@{tag} are already 1-frame Zstd.")
            return 0

        if dry_run:
            log(f"DRY RUN: {multiframe_found} multi-frame .nar.zst asset(s) need repacking.")
            return 0

        manifest["updatedAt"] = now_iso
        manifest_path = work_dir / MANIFEST_ASSET_NAME
        manifest_path.write_text(
            json.dumps(manifest, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )

        # Ensure we do not delete a NAR name that is still referenced by another updated/unchanged narinfo.
        still_referenced: set[str] = set()
        for nf_path, _ in nf_items:
            fields = _parse_narinfo_fields(nf_path.read_text(encoding="utf-8"))
            nar_name = os.path.basename(fields.get("URL", ""))
            if nar_name:
                still_referenced.add(nar_name)
        safe_delete = sorted(n for n in set(obsolete_nars) if n not in still_referenced and n in existing)

        upload_nars = [p for p in {p.name: p for p in new_nar_paths}.values()]
        upload_phase(repo, tag, "single-frame .nar.zst", upload_nars)
        upload_phase(repo, tag, "updated .narinfo", sorted(set(updated_narinfos)))
        upload_phase(repo, tag, MANIFEST_ASSET_NAME, [manifest_path])
        if safe_delete:
            delete_assets_ordered(repo, tag, safe_delete)

        log(
            f"Completed single-frame Zstd repack of {multiframe_found} archive(s) on {repo}@{tag} "
            f"(uploaded {len(upload_nars)} NARs, {len(updated_narinfos)} .narinfos; deleted {len(safe_delete)} old NARs)."
        )
        return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Build, sign, track, and auto-prune Ringo Nix binary cache on GitHub Releases."
    )
    parser.add_argument("--flake", type=Path, default=Path("."))
    parser.add_argument("--repo", default=DEFAULT_REPO)
    parser.add_argument("--tag", default=DEFAULT_TAG)
    parser.add_argument(
        "--key-file",
        type=Path,
        default=Path(os.environ.get("RINGO_NIX_CACHE_KEY_FILE") or DEFAULT_KEY_FILE),
    )
    parser.add_argument("--max-jobs", type=int, default=4)
    parser.add_argument("--cores", type=int, default=4)
    parser.add_argument("--max-assets", type=int, default=DEFAULT_MAX_ASSETS)
    parser.add_argument("--headroom-assets", type=int, default=DEFAULT_HEADROOM_ASSETS)
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--forbidden-literals-from", type=Path, default=None)
    parser.add_argument("--plan-matrix", action="store_true")
    parser.add_argument("--include-cache-extras", action="store_true")
    parser.add_argument("--mark-channel", default="")
    parser.add_argument("--repack-multiframe", action="store_true")
    parser.add_argument("--no-auto-prune", action="store_true")
    parser.add_argument(
        "--partial",
        action="store_true",
        help="Preserve existing main/stable channel roots when publishing a package subset",
    )
    parser.add_argument("--packages", default="", help="Comma-separated package subset to build")
    parser.add_argument("--stage-dir", type=Path, default=None)
    parser.add_argument("--upload-staged", type=Path, nargs="+", default=None)
    parser.add_argument(
        "--target-store",
        default=os.environ.get("RINGO_NIX_CACHE_TARGET_STORE") or "",
        help="Optional additional Nix store URL (e.g. s3://bucket?endpoint=...)",
    )
    parser.add_argument(
        "--include-deps-artifacts",
        action="store_true",
        help="Also copy cargoDepsArtifacts to --target-store (never uploaded to GitHub Releases)",
    )
    args = parser.parse_args()

    if args.repack_multiframe:
        return repack_release_multiframe_assets(
            repo=args.repo,
            tag=args.tag,
            dry_run=args.dry_run,
        )

    key_file = args.key_file.expanduser().resolve()
    auto_prune = not args.no_auto_prune
    flake_dir = args.flake.resolve()

    if args.upload_staged:
        return merge_and_upload_staged(
            staged_dirs=[p.resolve() for p in args.upload_staged],
            repo=args.repo,
            tag=args.tag,
            key_file=key_file,
            flake_dir=flake_dir,
            include_extras=args.include_cache_extras,
            max_assets=args.max_assets,
            headroom_assets=args.headroom_assets,
            auto_prune=auto_prune,
            mark_channel=args.mark_channel.strip(),
            partial_upload=args.partial,
            dry_run=args.dry_run,
        )

    mark_channel = args.mark_channel.strip()
    if mark_channel:
        pubkey = resolve_public_key(key_file)
        existing = get_release_assets(args.repo, args.tag)
        nixpkgs_rev = read_nixpkgs_short_rev(flake_dir / "flake.lock")
        log(f"Marking channel '{mark_channel}' and pruning stale assets for {flake_dir} ...")
        return publish_cache_dir_to_release(
            cache_dir=None,
            nar_files=[],
            narinfo_files=[],
            cache_info=None,
            existing=existing,
            repo=args.repo,
            tag=args.tag,
            max_assets=args.max_assets,
            headroom_assets=args.headroom_assets,
            nixpkgs_rev=nixpkgs_rev,
            included_count=0,
            excluded_pkgs=[],
            uploaded_paths_count=0,
            pubkey=pubkey,
            flake_dir=flake_dir,
            include_extras=args.include_cache_extras,
            partial_upload=False,
            auto_prune=auto_prune,
            mark_channel=mark_channel,
            dry_run=args.dry_run,
        )

    forbidden_literals = load_forbidden_literals(args.forbidden_literals_from)
    nixpkgs_rev = read_nixpkgs_short_rev(flake_dir / "flake.lock")
    log(
        f"Evaluating licenses for {flake_dir} (nixpkgs rev: {nixpkgs_rev}, "
        f"include_extras={args.include_cache_extras}) ..."
    )
    pkg_meta = evaluate_package_licenses(flake_dir, include_extras=args.include_cache_extras)
    included_pkgs, excluded_pkgs = filter_targets(pkg_meta)

    if not included_pkgs:
        raise RuntimeError("No cacheable packages found after license filtering")

    requested_subset: list[str] = []
    if args.packages.strip():
        requested_subset = [p.strip() for p in args.packages.split(",") if p.strip()]
        unknown = [p for p in requested_subset if p not in pkg_meta]
        if unknown:
            raise RuntimeError(f"Unknown package(s) in --packages: {', '.join(unknown)}")
        candidate_pkgs = [p for p in included_pkgs if p in set(requested_subset)]
    else:
        candidate_pkgs = list(included_pkgs)

    existing = get_release_assets(args.repo, args.tag)
    existing_map = existing if existing is not None else {}

    if args.force:
        build_pkgs = list(candidate_pkgs)
        log(f"Force mode enabled: building {len(build_pkgs)} cacheable target(s).")
    else:
        unseen_extra_hashes = [
            store_path_hash(sp)
            for name in candidate_pkgs
            if name.startswith(EXTRA_PREFIX)
            for sp in pkg_meta[name]["storePaths"]
            if f"{store_path_hash(sp)}.narinfo" not in existing_map
        ]
        upstream_hits = check_upstream_cache_hashes(unseen_extra_hashes)
        if upstream_hits:
            log(
                f"Detected {len(upstream_hits)} cacheExtras output(s) already served by "
                "cache.nixos.org; skipping them."
            )
        missing_pkgs = [
            name
            for name in candidate_pkgs
            if any(
                f"{store_path_hash(sp)}.narinfo" not in existing_map
                and (not name.startswith(EXTRA_PREFIX) or store_path_hash(sp) not in upstream_hits)
                for sp in pkg_meta[name]["storePaths"]
            )
        ]
        build_pkgs = missing_pkgs

    if args.plan_matrix:
        matrix = plan_matrix(build_pkgs)
        log(
            f"Planned {len(matrix['include'])} shard(s) covering "
            f"{len(build_pkgs)}/{len(candidate_pkgs)} target(s)."
        )
        print(json.dumps(matrix))
        return 0

    pubkey = resolve_public_key(key_file)
    key_name = pubkey.split(":", 1)[0]
    log(f"Using signing key identity: {pubkey}")

    def write_empty_stage() -> None:
        if args.stage_dir:
            args.stage_dir.mkdir(parents=True, exist_ok=True)
            (args.stage_dir / "meta.json").write_text(
                json.dumps(
                    {
                        "nixpkgs_rev": nixpkgs_rev,
                        "included_count": len(included_pkgs),
                        "excluded_pkgs": sorted(
                            p
                            for p in excluded_pkgs
                            if p not in {"installer-iso", f"{EXTRA_PREFIX}installer-iso"}
                        ),
                        "selected_paths": [],
                    },
                    indent=2,
                ),
                encoding="utf-8",
            )

    def reconcile_if_direct() -> int:
        if args.stage_dir:
            write_empty_stage()
            return 0
        return publish_cache_dir_to_release(
            cache_dir=None,
            nar_files=[],
            narinfo_files=[],
            cache_info=None,
            existing=existing,
            repo=args.repo,
            tag=args.tag,
            max_assets=args.max_assets,
            headroom_assets=args.headroom_assets,
            nixpkgs_rev=nixpkgs_rev,
            included_count=len(included_pkgs),
            excluded_pkgs=excluded_pkgs,
            uploaded_paths_count=0,
            pubkey=pubkey,
            flake_dir=flake_dir,
            include_extras=args.include_cache_extras,
            partial_upload=bool(requested_subset),
            auto_prune=auto_prune,
            mark_channel="",
            dry_run=args.dry_run,
        )

    if not build_pkgs:
        log(
            f"All {len(candidate_pkgs)} selected cacheable target(s) are already cached in "
            f"{args.repo}@{args.tag}."
        )
        return reconcile_if_direct()

    log(
        f"Building {len(build_pkgs)} target(s) "
        f"(skipped {len(candidate_pkgs) - len(build_pkgs)} already cached; "
        f"max-jobs={args.max_jobs}, cores={args.cores}): {', '.join(build_pkgs)}"
    )
    build_targets = [target_flake_ref(flake_dir, p) for p in build_pkgs]
    build_res = run_cmd(
        [
            "nix",
            "build",
            "--no-link",
            "--print-out-paths",
            "--no-update-lock-file",
            "--max-jobs",
            str(args.max_jobs),
            "--cores",
            str(args.cores),
        ]
        + build_targets,
        capture_stdout_only=True,
    )
    built_paths = [
        line.strip()
        for line in build_res.stdout.decode("utf-8").splitlines()
        if line.strip().startswith("/nix/store/")
    ]
    if not built_paths:
        raise RuntimeError("nix build returned no /nix/store output paths")

    log(f"Computing closure for {len(built_paths)} built output(s) ...")
    closure = [
        p.strip()
        for p in run_cmd(["nix-store", "-qR"] + built_paths, capture=True)
        .stdout.decode("utf-8")
        .splitlines()
        if p.strip()
    ]
    info_raw = run_cmd(
        ["nix", "path-info", "--json", "--json-format", "2"] + closure,
        capture=True,
    ).stdout.decode("utf-8")
    info_data = json.loads(info_raw)
    store_dir = info_data.get("storeDir", "/nix/store").rstrip("/")
    info_map: dict[str, dict[str, Any]] = info_data["info"]

    selected_paths: list[str] = []
    skipped_unfree_closure: list[str] = []
    excluded_closure_hashes: set[str] = set()
    non_upstream_meta_by_hash: dict[str, tuple[str, dict[str, Any]]] = {}
    skipped_already_cached = 0
    for entry, meta in sorted(info_map.items()):
        sigs = meta.get("signatures") or []
        if any(s.startswith("cache.nixos.org-1:") for s in sigs):
            continue
        full_path = entry if entry.startswith("/") else f"{store_dir}/{entry}"
        base = os.path.basename(full_path)
        base_low = base.lower()
        h = store_path_hash(full_path)
        non_upstream_meta_by_hash[h] = (full_path, meta)
        if EXCLUDED_CLOSURE_RE.search(base):
            skipped_unfree_closure.append(base)
            excluded_closure_hashes.add(h)
            continue
        if any(lit in base_low for lit in forbidden_literals):
            raise RuntimeError(f"Refusing to cache store path containing forbidden literal: {base}")
        if not args.force and f"{h}.narinfo" in existing_map:
            skipped_already_cached += 1
            continue
        selected_paths.append(full_path)

    if skipped_unfree_closure:
        log(f"Excluded {len(skipped_unfree_closure)} license-restricted closure path(s):")
        for b in sorted(skipped_unfree_closure):
            log(f"  - {b}")
    if skipped_already_cached:
        log(f"Skipped {skipped_already_cached} non-upstream closure path(s) already present in release.")

    selected_hashes = {store_path_hash(p) for p in selected_paths}
    cached_hashes = {
        name[: -len(".narinfo")] for name in existing_map if name.endswith(".narinfo")
    }
    dangling_refs: list[str] = []
    for full_path in selected_paths:
        h = store_path_hash(full_path)
        _, meta = non_upstream_meta_by_hash[h]
        for ref in meta.get("references") or []:
            ref_hash = store_path_hash(ref)
            if ref_hash == h:
                continue
            if ref_hash in excluded_closure_hashes:
                dangling_refs.append(
                    f"{os.path.basename(full_path)} -> {os.path.basename(ref)} (excluded unfree/NC-ND dep)"
                )
            elif (
                ref_hash in non_upstream_meta_by_hash
                and ref_hash not in selected_hashes
                and (args.force or ref_hash not in cached_hashes)
            ):
                dangling_refs.append(
                    f"{os.path.basename(full_path)} -> {os.path.basename(ref)} (uncached non-upstream dep)"
                )
    if dangling_refs:
        raise RuntimeError(
            "Closure completeness check FAILED — refusing to upload paths with dangling runtime "
            "references:\n  - " + "\n  - ".join(sorted(set(dangling_refs)))
        )

    if not selected_paths:
        log(
            f"All non-upstream closure paths for {len(build_pkgs)} target(s) are already cached in "
            f"{args.repo}@{args.tag}."
        )
        return reconcile_if_direct()

    if args.target_store:
        extra_deps_paths: list[str] = []
        if args.include_deps_artifacts:
            extra_deps_paths = collect_deps_artifacts_paths(flake_dir, build_pkgs)
            if extra_deps_paths:
                log(
                    f"Including {len(extra_deps_paths)} cargoDepsArtifacts path(s) for "
                    f"external target store {args.target_store}."
                )
        copy_to_target_store(
            target_store=args.target_store,
            key_file=key_file,
            selected_paths=selected_paths + extra_deps_paths,
            dry_run=args.dry_run,
        )

    asset_count_needed = len(selected_paths) * 2 + 2
    if asset_count_needed > args.max_assets:
        raise RuntimeError(
            f"Single upload batch needs {asset_count_needed} release assets, exceeding --max-assets={args.max_assets}"
        )

    key_text = key_file.read_text(encoding="utf-8")

    def prepare_cache_dir(cache_dir: Path) -> tuple[list[Path], list[Path], Path]:
        cache_dir.mkdir(parents=True, exist_ok=True)
        log(
            f"1-pass streaming dump, single-frame zstd compression, and Ed25519 signing for "
            f"{len(selected_paths)} store path(s) ..."
        )

        def export_one(sp: str) -> tuple[Path, Path]:
            h = store_path_hash(sp)
            _, meta = non_upstream_meta_by_hash[h]
            return export_single_path_one_pass(
                cache_dir=cache_dir,
                store_dir=store_dir,
                full_path=sp,
                meta=meta,
                key_text=key_text,
                pubkey=pubkey,
            )

        workers = min(4, max(1, os.cpu_count() or 2), len(selected_paths))
        with ThreadPoolExecutor(max_workers=workers) as pool:
            results = list(pool.map(export_one, selected_paths))

        nar_files = sorted({nar for nar, _ in results}, key=lambda p: p.name)
        narinfo_files = sorted((nf for _, nf in results), key=lambda p: p.name)
        cache_info = cache_dir / CACHE_INFO_ASSET_NAME
        cache_info.write_text(CACHE_INFO_CONTENT, encoding="utf-8")

        compressed_mib = sum(p.stat().st_size for p in nar_files) / (1024 * 1024)
        log(
            f"1-pass cache verified: {len(nar_files)} .nar.zst ({compressed_mib:.1f} MiB), "
            f"{len(narinfo_files)} .narinfo, 1 {CACHE_INFO_ASSET_NAME}"
        )

        run_cmd(["nix", "store", "info", "--store", f"file://{cache_dir.as_posix()}"], capture=True)
        sigs_out = run_cmd(
            ["nix", "path-info", "--store", f"file://{cache_dir.as_posix()}", "--sigs", selected_paths[0]],
            capture=True,
        ).stdout.decode("utf-8")
        if f"{key_name}:" not in sigs_out:
            raise RuntimeError(f"Self-check failed: missing {key_name}: signature on {selected_paths[0]}")
        log("Local cache self-check passed.")
        return nar_files, narinfo_files, cache_info

    if args.stage_dir:
        stage_dir = args.stage_dir.resolve()
        prepare_cache_dir(stage_dir)
        (stage_dir / "meta.json").write_text(
            json.dumps(
                {
                    "nixpkgs_rev": nixpkgs_rev,
                    "included_count": len(included_pkgs),
                    "excluded_pkgs": sorted(
                        p
                        for p in excluded_pkgs
                        if p not in {"installer-iso", f"{EXTRA_PREFIX}installer-iso"}
                    ),
                    "selected_paths": selected_paths,
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        log(f"Staged cache shard into {stage_dir}")
        return 0

    with tempfile.TemporaryDirectory(prefix="ringo-nix-cache-stage-") as tmp_raw:
        cache_dir = Path(tmp_raw) / "cache"
        nar_files, narinfo_files, cache_info = prepare_cache_dir(cache_dir)
        return publish_cache_dir_to_release(
            cache_dir=cache_dir,
            nar_files=nar_files,
            narinfo_files=narinfo_files,
            cache_info=cache_info,
            existing=existing,
            repo=args.repo,
            tag=args.tag,
            max_assets=args.max_assets,
            headroom_assets=args.headroom_assets,
            nixpkgs_rev=nixpkgs_rev,
            included_count=len(included_pkgs),
            excluded_pkgs=excluded_pkgs,
            uploaded_paths_count=len(selected_paths),
            pubkey=pubkey,
            flake_dir=flake_dir,
            include_extras=args.include_cache_extras,
            partial_upload=bool(requested_subset) or args.partial,
            auto_prune=auto_prune,
            mark_channel="",
            dry_run=args.dry_run,
        )


if __name__ == "__main__":
    raise SystemExit(main())
