#!/usr/bin/env python3
"""Ringo dedicated Linux kernel (linux-ringo v4) auto-update, cache check, and sync CLI.

Zero external dependencies (Python 3 standard library only).
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

RELEASES_URL = "https://www.kernel.org/releases.json"
ALLOWED_KERNEL_HOSTS = {"cdn.kernel.org", "www.kernel.org"}
DEFAULT_CACHE_REPO = "hatake716/ringo"
DEFAULT_CACHE_TAG = "nix-cache"
DEFAULT_TRUSTED_KEY_PREFIX = "Sig: ringo-cache-1:"
DEFAULT_PUBLIC_SOURCE_URL = (
    "https://raw.githubusercontent.com/hatake716/ringo/stable/pkgs/linux-ringo/source.json"
)
SOURCE_JSON_REL = Path("pkgs/linux-ringo/source.json")
USER_AGENT = "ringo-kernel-updater/1"

STABLE_VERSION_RE = re.compile(r"^\d+\.\d+(?:\.\d+)?$")
SRI_SHA256_RE = re.compile(r"^sha256-[A-Za-z0-9+/=]{44}$")
HEX_SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")
LOCAL_VERSION_RE = re.compile(r"^-[A-Za-z0-9._-]+$")


class KernelUpdateError(RuntimeError):
    """Raised on validation, network, or subprocess errors."""


def normalize_kernel_version(raw: str) -> tuple[str, str, str, str]:
    """Return (src_version, full_version, branch, major_series) for a stable kernel version.

    Strictly rejects release candidates (-rc), linux-next, or non-numeric suffixes.
    """
    v = raw.strip()
    if not STABLE_VERSION_RE.match(v):
        raise KernelUpdateError(f"Unsupported or non-stable kernel version: {raw!r}")
    parts = v.split(".")
    if len(parts) == 2:
        major, minor = parts
        patch = "0"
        src_version = f"{major}.{minor}"
        full_version = f"{major}.{minor}.0"
    elif len(parts) == 3:
        major, minor, patch = parts
        full_version = f"{major}.{minor}.{patch}"
        src_version = f"{major}.{minor}" if patch == "0" else full_version
    else:
        raise KernelUpdateError(f"Unsupported kernel version format: {raw!r}")
    branch = f"{major}.{minor}"
    major_series = major
    return src_version, full_version, branch, major_series


def version_tuple(v: str) -> tuple[int, int, int]:
    """Convert a stable version string (X.Y or X.Y.Z) into a comparable 3-int tuple."""
    _, full_version, _, _ = normalize_kernel_version(v)
    a, b, c = full_version.split(".")
    return (int(a), int(b), int(c))


def validate_kernel_url(url: str, expected_src_version: str | None = None) -> str:
    """Ensure kernel source URL is HTTPS on an official kernel.org host."""
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme != "https":
        raise KernelUpdateError(f"Kernel URL must use HTTPS: {url!r}")
    if parsed.username or parsed.password:
        raise KernelUpdateError(f"Kernel URL must not contain credentials: {url!r}")
    host = (parsed.hostname or "").lower()
    if host not in ALLOWED_KERNEL_HOSTS:
        raise KernelUpdateError(f"Disallowed kernel host {host!r} in URL: {url!r}")
    filename = os.path.basename(parsed.path)
    if not filename.startswith("linux-") or not filename.endswith(".tar.xz"):
        raise KernelUpdateError(f"Unexpected kernel tarball filename in URL: {url!r}")
    if expected_src_version is not None:
        expected_name = f"linux-{expected_src_version}.tar.xz"
        if filename != expected_name:
            raise KernelUpdateError(
                f"Kernel tarball filename mismatch: expected {expected_name}, got {filename}"
            )
    return url


def validate_sri_sha256(sri: str) -> str:
    if not SRI_SHA256_RE.match(sri):
        raise KernelUpdateError(f"Invalid Nix SRI sha256 hash: {sri!r}")
    return sri


def hex_sha256_to_sri(digest_hex: str) -> str:
    cleaned = digest_hex.strip()
    if not HEX_SHA256_RE.match(cleaned):
        raise KernelUpdateError(f"Invalid SHA-256 hex digest: {digest_hex!r}")
    return "sha256-" + base64.b64encode(bytes.fromhex(cleaned)).decode("ascii")


def load_source_json(path: Path) -> dict[str, Any]:
    if not path.is_file():
        raise KernelUpdateError(f"Kernel source definition not found: {path}")
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise KernelUpdateError(f"Invalid source.json object: {path}")
    validate_source_dict(data)
    return data


def validate_source_dict(data: dict[str, Any]) -> None:
    for key in ("version", "srcVersion", "branch", "localVersion", "url", "hash"):
        if not isinstance(data.get(key), str) or not data[key].strip():
            raise KernelUpdateError(f"source.json missing string field {key!r}")
    src_v, full_v, branch, _ = normalize_kernel_version(data["version"])
    if data["srcVersion"] != src_v:
        raise KernelUpdateError(
            f"source.json srcVersion mismatch: expected {src_v}, got {data['srcVersion']}"
        )
    if data["branch"] != branch:
        raise KernelUpdateError(
            f"source.json branch mismatch: expected {branch}, got {data['branch']}"
        )
    if full_v != data["version"]:
        raise KernelUpdateError(
            f"source.json version must be normalized X.Y.Z: expected {full_v}, got {data['version']}"
        )
    if not LOCAL_VERSION_RE.match(data["localVersion"]):
        raise KernelUpdateError(f"Invalid localVersion: {data['localVersion']!r}")
    validate_kernel_url(data["url"], expected_src_version=src_v)
    validate_sri_sha256(data["hash"])
    track = data.get("track", "latest")
    if track not in {"latest", "branch"}:
        raise KernelUpdateError(f"Invalid track: {track!r}")


def write_source_json_atomic(path: Path, data: dict[str, Any]) -> None:
    validate_source_dict(data)
    rendered = json.dumps(data, indent=2, sort_keys=True) + "\n"
    path.parent.mkdir(parents=True, exist_ok=True)
    mode = (path.stat().st_mode & 0o777) if path.exists() else 0o644
    fd, tmp_name = tempfile.mkstemp(prefix=".source.json.", dir=str(path.parent))
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(rendered)
            fh.flush()
            os.fsync(fh.fileno())
        os.chmod(tmp_path, mode)
        os.replace(tmp_path, path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def http_get_text(url: str, *, timeout: float = 20.0) -> str:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.read().decode("utf-8", errors="replace")


def parse_sha256sums_asc(text: str, filename: str) -> str | None:
    """Extract SHA-256 checksum for `filename` from kernel.org sha256sums.asc."""
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or line.startswith("-"):
            continue
        parts = line.split()
        if len(parts) != 2:
            continue
        digest_hex, target = parts
        target = target.lstrip("*")
        if target == filename and HEX_SHA256_RE.match(digest_hex):
            return hex_sha256_to_sri(digest_hex)
    return None


def _build_candidate_dict(
    raw_version: str,
    *,
    source_url: str | None = None,
    moniker: str = "stable",
    released: str = "",
) -> dict[str, Any]:
    src_v, full_v, branch, major = normalize_kernel_version(raw_version)
    url = source_url or f"https://cdn.kernel.org/pub/linux/kernel/v{major}.x/linux-{src_v}.tar.xz"
    validate_kernel_url(url, expected_src_version=src_v)
    return {
        "version": full_v,
        "srcVersion": src_v,
        "branch": branch,
        "majorSeries": major,
        "moniker": moniker,
        "released": released,
        "url": url,
    }


def parse_releases_json(
    data: dict[str, Any],
    current: dict[str, Any],
    *,
    track: str = "latest",
    exclude_versions: set[str] | None = None,
    wanted: str | None = None,
) -> list[dict[str, Any]]:
    """Return prioritized list of stable upgrade candidates from kernel.org releases.json."""
    if track not in {"latest", "branch"}:
        raise KernelUpdateError(f"Unsupported track: {track!r}")

    excluded_norm: set[str] = set()
    for item in exclude_versions or set():
        tok = item.strip()
        if not tok:
            continue
        try:
            _, norm_v, _, _ = normalize_kernel_version(tok)
            excluded_norm.add(norm_v)
        except KernelUpdateError:
            excluded_norm.add(tok)

    releases = data.get("releases")
    if not isinstance(releases, list):
        raise KernelUpdateError("releases.json missing 'releases' array")

    releases_by_full: dict[str, dict[str, Any]] = {}
    for entry in releases:
        if not isinstance(entry, dict):
            continue
        if entry.get("iseol") is True:
            continue
        moniker = str(entry.get("moniker") or "").lower()
        if moniker not in {"mainline", "stable", "longterm"}:
            continue
        raw_ver = str(entry.get("version") or "").strip()
        src_url = entry.get("source")
        if not isinstance(src_url, str) or not src_url.strip():
            continue
        try:
            src_v, full_v, _, _ = normalize_kernel_version(raw_ver)
            validate_kernel_url(src_url, expected_src_version=src_v)
        except KernelUpdateError:
            continue
        rel_obj = entry.get("released")
        released_date = ""
        if isinstance(rel_obj, dict) and isinstance(rel_obj.get("isodate"), str):
            released_date = rel_obj["isodate"]
        releases_by_full[full_v] = _build_candidate_dict(
            full_v,
            source_url=src_url,
            moniker=moniker,
            released=released_date,
        )

    if wanted:
        _, wanted_full, _, _ = normalize_kernel_version(wanted)
        if wanted_full in releases_by_full:
            return [releases_by_full[wanted_full]]
        return [_build_candidate_dict(wanted_full, moniker="manual")]

    cur_tuple = version_tuple(current["version"])
    cur_branch = current["branch"]

    candidates: list[dict[str, Any]] = []
    seen: set[str] = set()

    def maybe_add(cand: dict[str, Any]) -> None:
        v = cand["version"]
        if v in seen or v in excluded_norm:
            return
        if version_tuple(v) <= cur_tuple:
            return
        seen.add(v)
        candidates.append(cand)

    if track == "latest":
        latest_stable = data.get("latest_stable")
        latest_raw = ""
        if isinstance(latest_stable, dict):
            latest_raw = str(latest_stable.get("version") or "").strip()
        if latest_raw:
            try:
                _, latest_full, _, _ = normalize_kernel_version(latest_raw)
                latest_entry = releases_by_full.get(latest_full)
                if latest_entry is not None:
                    maybe_add(latest_entry)
            except KernelUpdateError:
                pass
        # Also include any non-EOL mainline/stable strictly newer than current, newest first.
        newer_all = [
            c
            for c in releases_by_full.values()
            if c["moniker"] in {"mainline", "stable"}
        ]
        newer_all.sort(key=lambda c: version_tuple(c["version"]), reverse=True)
        for c in newer_all:
            if c["branch"] != cur_branch:
                maybe_add(c)
        for c in newer_all:
            if c["branch"] == cur_branch:
                maybe_add(c)
    else:
        branch_cands = [
            c
            for c in releases_by_full.values()
            if c["branch"] == cur_branch and c["moniker"] in {"mainline", "stable", "longterm"}
        ]
        branch_cands.sort(key=lambda c: version_tuple(c["version"]), reverse=True)
        for c in branch_cands:
            maybe_add(c)

    return candidates


def resolve_tarball_hash(
    candidate: dict[str, Any],
    *,
    prefetch_fallback: bool = True,
    sums_text_override: str | None = None,
) -> str:
    """Resolve Nix SRI sha256 hash via kernel.org sha256sums.asc, with nix prefetch fallback."""
    major = candidate["majorSeries"]
    src_v = candidate["srcVersion"]
    filename = f"linux-{src_v}.tar.xz"
    sums_url = f"https://cdn.kernel.org/pub/linux/kernel/v{major}.x/sha256sums.asc"

    sums_text = sums_text_override
    if sums_text is None:
        try:
            sums_text = http_get_text(sums_url, timeout=20.0)
        except Exception as exc:
            if not prefetch_fallback:
                raise KernelUpdateError(f"Failed to fetch {sums_url}: {exc}") from exc
            sums_text = None

    if sums_text is not None:
        sri = parse_sha256sums_asc(sums_text, filename)
        if sri is not None:
            return sri

    if not prefetch_fallback:
        raise KernelUpdateError(f"Checksum for {filename} not found in {sums_url}")

    validate_kernel_url(candidate["url"], expected_src_version=src_v)
    proc = subprocess.run(
        ["nix", "store", "prefetch-file", "--json", "--hash-type", "sha256", candidate["url"]],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise KernelUpdateError(
            f"nix store prefetch-file failed for {candidate['url']}: {proc.stderr.strip()}"
        )
    meta = json.loads(proc.stdout)
    sri = str(meta.get("hash") or "")
    return validate_sri_sha256(sri)


def compute_recipe_hash(root: Path) -> str:
    """Compute deterministic SHA-256 over the Ringo kernel recipe, excluding source.json/updater."""
    h = hashlib.sha256()
    recipe_files: list[Path] = []
    main_nix = root / "pkgs/linux-ringo.nix"
    if main_nix.is_file():
        recipe_files.append(main_nix)
    base_dir = root / "pkgs/linux-ringo"
    for sub in ("c", "tests", "patches"):
        sub_dir = base_dir / sub
        if not sub_dir.is_dir():
            continue
        for p in sorted(sub_dir.rglob("*")):
            if p.is_file() and "__pycache__" not in p.parts and "target" not in p.parts:
                recipe_files.append(p)
    for p in sorted(recipe_files, key=lambda x: x.relative_to(root).as_posix()):
        rel = p.relative_to(root).as_posix()
        h.update(rel.encode("utf-8"))
        h.update(b"\0")
        h.update(p.read_bytes())
        h.update(b"\0")
    return h.hexdigest()


def evaluate_kernel_store_paths(
    root: Path,
    *,
    runtime_only: bool = False,
    variant: str = "cpu",
) -> dict[str, list[str]]:
    """Evaluate store paths for linux-ringo (outputs) and v4l2loopback-ringo in flake `root`."""
    if variant == "cpu":
        sel_k = "fl.packages.x86_64-linux.linux-ringo.passthru.cpu or fl.packages.x86_64-linux.linux-ringo"
        sel_v = "fl.packages.x86_64-linux.v4l2loopback-ringo.passthru.cpu or fl.packages.x86_64-linux.v4l2loopback-ringo"
    else:
        sel_k = "fl.packages.x86_64-linux.linux-ringo"
        sel_v = "fl.packages.x86_64-linux.v4l2loopback-ringo"
    expr = f"""
let
  fl = builtins.getFlake "{root.resolve().as_posix()}";
  k = {sel_k};
  v = {sel_v};
  wanted = {"[ \"out\" \"modules\" ]" if runtime_only else "k.outputs"};
in {{
  linux-ringo = map (o: k.${{o}}.outPath) (builtins.filter (o: builtins.elem o wanted) k.outputs);
  v4l2loopback-ringo = [ v.outPath ];
}}
"""
    proc = subprocess.run(
        ["nix", "eval", "--impure", "--json", "--expr", expr],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise KernelUpdateError(f"nix eval failed:\n{proc.stderr.strip()}")
    return json.loads(proc.stdout)


def evaluate_candidate_kernel_store_paths(
    root: Path,
    candidate_source: dict[str, Any],
    *,
    runtime_only: bool = True,
) -> dict[str, list[str]]:
    """Non-destructively evaluate linux-ringo + v4l2loopback-ringo store paths for a candidate source.json."""
    lock_path = root / "flake.lock"
    if not lock_path.is_file():
        raise KernelUpdateError(f"flake.lock not found: {lock_path}")
    lock = json.loads(lock_path.read_text(encoding="utf-8"))
    k_node = lock.get("nodes", {}).get("nixpkgs-kernel", {}).get("locked")
    if not isinstance(k_node, dict) or k_node.get("type") != "github":
        raise KernelUpdateError("flake.lock missing github nixpkgs-kernel node")
    owner = k_node["owner"]
    repo = k_node["repo"]
    rev = k_node["rev"]
    nar_hash = k_node.get("narHash", "")

    with tempfile.TemporaryDirectory(prefix="ringo-kernel-eval-") as tmp_raw:
        tmp_dir = Path(tmp_raw)
        shutil.copy2(root / "pkgs/linux-ringo.nix", tmp_dir / "linux-ringo.nix")
        shutil.copy2(root / "pkgs/v4l2loopback-ringo.nix", tmp_dir / "v4l2loopback-ringo.nix")
        src_pkg_dir = root / "pkgs/linux-ringo"
        dst_pkg_dir = tmp_dir / "linux-ringo"
        shutil.copytree(
            src_pkg_dir,
            dst_pkg_dir,
            ignore=shutil.ignore_patterns("target", "__pycache__", "*.pyc"),
        )
        write_source_json_atomic(dst_pkg_dir / "source.json", candidate_source)

        fetch_args = f'owner = "{owner}"; repo = "{repo}"; rev = "{rev}";'
        if nar_hash:
            fetch_args += f' hash = "{nar_hash}";'
        expr = f"""
let
  npSrc = builtins.fetchTree {{
    type = "github";
    {fetch_args}
  }};
  kPkgs = import npSrc {{
    system = "x86_64-linux";
    config = {{
      allowUnfree = true;
      problems.handlers.libguestfs.broken = "warn";
    }};
  }};
  linuxRingo = kPkgs.callPackage {tmp_dir.as_posix()}/linux-ringo.nix {{
    stdenv = kPkgs.stdenv;
  }};
  localPackages = {{
    linux-ringo = linuxRingo // {{
      passthru = (linuxRingo.passthru or {{ }}) // {{
        linuxPackages = kPkgs.linuxPackagesFor linuxRingo;
      }};
    }};
  }};
  v4l2 = kPkgs.callPackage {tmp_dir.as_posix()}/v4l2loopback-ringo.nix {{
    inherit localPackages;
  }};
  wanted = {"[ \"out\" \"modules\" ]" if runtime_only else "linuxRingo.outputs"};
in {{
  linux-ringo = map (o: linuxRingo.${{o}}.outPath) (builtins.filter (o: builtins.elem o wanted) linuxRingo.outputs);
  v4l2loopback-ringo = [ v4l2.outPath ];
}}
"""
        proc = subprocess.run(
            ["nix", "eval", "--impure", "--json", "--expr", expr],
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            raise KernelUpdateError(f"Candidate nix eval failed:\n{proc.stderr.strip()}")
        return json.loads(proc.stdout)


def store_path_hash(store_path: str) -> str:
    return os.path.basename(store_path).split("-", 1)[0]


def check_cache_presence(
    paths_by_pkg: dict[str, list[str]],
    *,
    repo: str = DEFAULT_CACHE_REPO,
    tag: str = DEFAULT_CACHE_TAG,
    allow_local_store: bool = False,
    trusted_sig_prefix: str = DEFAULT_TRUSTED_KEY_PREFIX,
) -> dict[str, Any]:
    all_paths: list[str] = []
    for pkg_paths in paths_by_pkg.values():
        for sp in pkg_paths:
            if sp not in all_paths:
                all_paths.append(sp)

    present: list[str] = []
    local_present: list[str] = []
    missing: list[str] = []

    for sp in all_paths:
        if allow_local_store and os.path.exists(sp):
            local_present.append(sp)
            present.append(sp)
            continue
        h = store_path_hash(sp)
        narinfo_url = f"https://github.com/{repo}/releases/download/{tag}/{h}.narinfo"
        req = urllib.request.Request(narinfo_url, headers={"User-Agent": USER_AGENT})
        try:
            with urllib.request.urlopen(req, timeout=15.0) as resp:
                body = resp.read().decode("utf-8", errors="replace")
                if getattr(resp, "status", 0) == 200 and trusted_sig_prefix in body:
                    present.append(sp)
                else:
                    missing.append(sp)
        except urllib.error.HTTPError as exc:
            if exc.code == 404:
                missing.append(sp)
            else:
                raise KernelUpdateError(
                    f"HTTP {exc.code} while checking cache asset {narinfo_url}"
                ) from exc
        except Exception as exc:
            raise KernelUpdateError(f"Failed checking cache asset {narinfo_url}: {exc}") from exc

    return {
        "cached": len(missing) == 0 and len(all_paths) > 0,
        "repo": repo,
        "tag": tag,
        "packages": paths_by_pkg,
        "present": present,
        "localPresent": local_present,
        "missing": missing,
    }


def detect_adaptive_cores() -> int:
    avail = os.cpu_count() or 2
    mem_kib = 0
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("MemTotal:"):
                mem_kib = int(line.split()[1])
                break
    except OSError:
        mem_kib = 0
    if mem_kib >= 16 * 1024 * 1024:
        return avail
    return min(4, avail)


def run_git(
    root: Path,
    args: list[str],
    *,
    timeout: float = 15.0,
    check: bool = False,
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["GIT_TERMINAL_PROMPT"] = "0"
    return subprocess.run(
        ["git", "-C", str(root), *args],
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=check,
    )


def merge_nixpkgs_kernel_node(local_lock_path: Path, remote_lock_raw: str) -> bool:
    """Update only nodes.nixpkgs-kernel in local flake.lock if remote is strictly newer."""
    if not local_lock_path.is_file():
        return False
    local_lock = json.loads(local_lock_path.read_text(encoding="utf-8"))
    remote_lock = json.loads(remote_lock_raw)
    l_node = local_lock.get("nodes", {}).get("nixpkgs-kernel")
    r_node = remote_lock.get("nodes", {}).get("nixpkgs-kernel")
    if not isinstance(l_node, dict) or not isinstance(r_node, dict):
        return False
    l_lm = int((l_node.get("locked") or {}).get("lastModified") or 0)
    r_lm = int((r_node.get("locked") or {}).get("lastModified") or 0)
    if r_lm <= l_lm:
        return False
    local_lock["nodes"]["nixpkgs-kernel"] = r_node
    rendered = json.dumps(local_lock, indent=2, sort_keys=True) + "\n"
    fd, tmp_name = tempfile.mkstemp(prefix=".flake.lock.", dir=str(local_lock_path.parent))
    tmp_path = Path(tmp_name)
    mode = local_lock_path.stat().st_mode & 0o777
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(rendered)
            fh.flush()
            os.fsync(fh.fileno())
        os.chmod(tmp_path, mode)
        os.replace(tmp_path, local_lock_path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise
    return True


def cmd_check(args: argparse.Namespace) -> int:
    root = args.root.resolve()
    current = load_source_json(root / SOURCE_JSON_REL)
    track = args.track or current.get("track", "latest")
    exclude = {x.strip() for x in (args.exclude_versions or "").split(",") if x.strip()}

    if args.releases_file:
        releases_data = json.loads(args.releases_file.read_text(encoding="utf-8"))
    else:
        releases_data = json.loads(http_get_text(RELEASES_URL, timeout=20.0))

    candidates = parse_releases_json(
        releases_data,
        current,
        track=track,
        exclude_versions=exclude,
        wanted=args.version,
    )
    if args.resolve_hash:
        for cand in candidates:
            cand["hash"] = resolve_tarball_hash(cand, prefetch_fallback=not args.no_prefetch)

    recipe_hash = compute_recipe_hash(root)
    payload = {
        "current": current,
        "track": track,
        "recipeHash": recipe_hash,
        "updateAvailable": bool(candidates),
        "candidate": candidates[0] if candidates else None,
        "candidates": candidates,
    }
    if args.json:
        print(json.dumps(payload, indent=2, sort_keys=True))
    else:
        cur_mod = f"{current['version']}{current['localVersion']}"
        if candidates:
            top = candidates[0]
            print(f"Update available: {cur_mod} -> {top['version']}{current['localVersion']} ({top['moniker']})")
            if top.get("hash"):
                print(f"  hash: {top['hash']}")
            print(f"  url:  {top['url']}")
            if len(candidates) > 1:
                others = ", ".join(c["version"] for c in candidates[1:])
                print(f"  fallback candidates: {others}")
        else:
            print(f"Up to date: {cur_mod} (track={track})")
    return 0


def cmd_apply(args: argparse.Namespace) -> int:
    root = args.root.resolve()
    src_path = root / SOURCE_JSON_REL
    current = load_source_json(src_path)

    src_v, full_v, branch, major = normalize_kernel_version(args.version)
    if args.src_version and args.src_version != src_v:
        raise KernelUpdateError(f"--src-version mismatch: expected {src_v}, got {args.src_version}")

    url = args.url or f"https://cdn.kernel.org/pub/linux/kernel/v{major}.x/linux-{src_v}.tar.xz"
    validate_kernel_url(url, expected_src_version=src_v)

    sri_hash = args.hash
    if not sri_hash:
        cand = _build_candidate_dict(full_v, source_url=url)
        sri_hash = resolve_tarball_hash(cand, prefetch_fallback=not args.no_prefetch)
    validate_sri_sha256(sri_hash)

    local_ver = args.local_version or current["localVersion"]
    track = args.track or current.get("track", "latest")
    moniker = args.moniker or current.get("moniker", "stable")
    released = args.released if args.released is not None else ""

    updated = {
        "branch": branch,
        "hash": sri_hash,
        "localVersion": local_ver,
        "moniker": moniker,
        "released": released,
        "srcVersion": src_v,
        "track": track,
        "url": url,
        "version": full_v,
    }
    write_source_json_atomic(src_path, updated)
    print(f"Updated {SOURCE_JSON_REL}: {current['version']}{current['localVersion']} -> {full_v}{local_ver}")
    return 0


def cmd_recipe_hash(args: argparse.Namespace) -> int:
    print(compute_recipe_hash(args.root.resolve()))
    return 0


def cmd_check_cache(args: argparse.Namespace) -> int:
    root = args.root.resolve()
    paths_by_pkg = evaluate_kernel_store_paths(
        root,
        runtime_only=args.runtime_only,
        variant=args.variant,
    )
    result = check_cache_presence(
        paths_by_pkg,
        repo=args.repo,
        tag=args.tag,
        allow_local_store=args.allow_local_store,
    )
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=True))
    else:
        status = "CACHED" if result["cached"] else "MISSING"
        print(f"Kernel cache status ({args.repo}@{args.tag}, variant={args.variant}): {status}")
        if result["missing"]:
            print("Missing store paths:")
            for sp in result["missing"]:
                print(f"  - {sp}")
    return 0 if result["cached"] else 1


def cmd_build(args: argparse.Namespace) -> int:
    root = args.root.resolve()
    cores = args.cores if args.cores is not None else detect_adaptive_cores()
    max_jobs = args.max_jobs
    if args.cpu:
        targets = [
            f"{root.as_posix()}#legacyPackages.x86_64-linux.linux-ringo-cpu^*",
            f"{root.as_posix()}#legacyPackages.x86_64-linux.v4l2loopback-ringo-cpu",
        ]
        variant_label = "CPU (linux-ringo-cpu)"
    else:
        targets = [
            f"{root.as_posix()}#packages.x86_64-linux.linux-ringo^*",
            f"{root.as_posix()}#packages.x86_64-linux.v4l2loopback-ringo",
        ]
        variant_label = "default (packages.linux-ringo)"
    cmd = [
        "nix",
        "build",
        "--no-link",
        "--no-update-lock-file",
        "--max-jobs",
        str(max_jobs),
        "--cores",
        str(cores),
        *targets,
    ]
    print(f"Building {variant_label} & v4l2loopback (--max-jobs {max_jobs} --cores {cores}) ...", flush=True)
    proc = subprocess.run(cmd, cwd=str(root), check=False)
    if proc.returncode != 0:
        return proc.returncode

    if args.run_checks:
        checks = [
            ["nix", "flake", "check", "--no-build", "--no-update-lock-file", root.as_posix()],
            [
                "nix",
                "build",
                "--no-link",
                "--no-update-lock-file",
                f"{root.as_posix()}#checks.x86_64-linux.ringo-bore-rs",
                f"{root.as_posix()}#checks.x86_64-linux.host-schema-compat",
            ],
            [sys.executable, "-m", "unittest", "tests/test_host_upgrade_compat.py", "-v"],
        ]
        for chk in checks:
            print(f"Running: {' '.join(chk)}", flush=True)
            res = subprocess.run(chk, cwd=str(root), check=False)
            if res.returncode != 0:
                return res.returncode
    return 0


def _emit_sync_result(args: argparse.Namespace, payload: dict[str, Any]) -> int:
    if args.json:
        print(json.dumps(payload, indent=2, sort_keys=True))
    else:
        print(payload["message"])
    return 0


def cmd_sync_local(args: argparse.Namespace) -> int:
    root = args.root.resolve()
    src_path = root / SOURCE_JSON_REL
    current = load_source_json(src_path)
    cur_label = f"{current['version']}{current['localVersion']}"
    has_git = (root / ".git").exists()

    dirty_files: set[str] = set()
    if has_git:
        st = run_git(root, ["status", "--porcelain"])
        if st.returncode == 0:
            for line in st.stdout.splitlines():
                if len(line) >= 4:
                    rel = line[3:].strip()
                    if " -> " in rel:
                        rel = rel.split(" -> ", 1)[1].strip()
                    dirty_files.add(rel)

    if SOURCE_JSON_REL.as_posix() in dirty_files:
        return _emit_sync_result(
            args,
            {
                "status": "skipped-dirty",
                "changed": False,
                "previous": cur_label,
                "current": cur_label,
                "message": f"カーネル同期スキップ: {SOURCE_JSON_REL} にローカル未コミット変更があります（{cur_label} を維持）。",
            },
        )

    fetched_remote = False
    remote_ref = f"{args.remote}/{args.branch}"
    if has_git and not args.no_git_ff:
        try:
            fetch_res = run_git(root, ["fetch", "--quiet", args.remote, args.branch], timeout=15.0)
            fetched_remote = fetch_res.returncode == 0
        except subprocess.TimeoutExpired:
            fetched_remote = False

    if has_git and not args.no_git_ff and fetched_remote:
        head_res = run_git(root, ["rev-parse", "HEAD"])
        rem_res = run_git(root, ["rev-parse", remote_ref])
        if head_res.returncode == 0 and rem_res.returncode == 0:
            head_sha = head_res.stdout.strip()
            rem_sha = rem_res.stdout.strip()
            anc = run_git(root, ["merge-base", "--is-ancestor", "HEAD", remote_ref])
            if head_sha != rem_sha and anc.returncode == 0:
                diff_res = run_git(root, ["diff", "--name-only", f"HEAD..{remote_ref}"])
                changed_files = {
                    line.strip() for line in diff_res.stdout.splitlines() if line.strip()
                }
                allowed_ff = {SOURCE_JSON_REL.as_posix(), "flake.lock"}
                if (
                    diff_res.returncode == 0
                    and changed_files
                    and SOURCE_JSON_REL.as_posix() in changed_files
                    and changed_files.issubset(allowed_ff)
                    and not (changed_files & dirty_files)
                ):
                    ff_res = run_git(root, ["merge", "--ff-only", remote_ref])
                    if ff_res.returncode == 0:
                        updated = load_source_json(src_path)
                        new_label = f"{updated['version']}{updated['localVersion']}"
                        return _emit_sync_result(
                            args,
                            {
                                "status": "updated-ff",
                                "changed": True,
                                "previous": cur_label,
                                "current": new_label,
                                "message": f"カーネル定義を早送り同期しました ({remote_ref}): {cur_label} → {new_label}",
                            },
                        )

    # Fallback: read candidate source.json from fetched git remote ref or public stable raw URL.
    cand_raw: str | None = None
    cand_origin = ""
    remote_lock_raw: str | None = None
    if has_git and fetched_remote:
        show_src = run_git(root, ["show", f"{remote_ref}:{SOURCE_JSON_REL.as_posix()}"])
        if show_src.returncode == 0 and show_src.stdout.strip():
            cand_raw = show_src.stdout
            cand_origin = remote_ref
        show_lock = run_git(root, ["show", f"{remote_ref}:flake.lock"])
        if show_lock.returncode == 0 and show_lock.stdout.strip():
            remote_lock_raw = show_lock.stdout

    if cand_raw is None:
        try:
            cand_raw = http_get_text(args.public_url, timeout=15.0)
            cand_origin = args.public_url
        except Exception as exc:
            msg = f"カーネル更新確認をスキップしました（ネットワーク/取得エラー: {exc}）。現行 {cur_label} を維持します。"
            if args.strict:
                raise KernelUpdateError(msg) from exc
            return _emit_sync_result(
                args,
                {
                    "status": "skipped-offline",
                    "changed": False,
                    "previous": cur_label,
                    "current": cur_label,
                    "message": msg,
                },
            )

    candidate = json.loads(cand_raw)
    if not isinstance(candidate, dict):
        raise KernelUpdateError(f"Invalid candidate source.json from {cand_origin}")
    validate_source_dict(candidate)

    new_label = f"{candidate['version']}{candidate['localVersion']}"
    if version_tuple(candidate["version"]) <= version_tuple(current["version"]):
        return _emit_sync_result(
            args,
            {
                "status": "up-to-date",
                "changed": False,
                "previous": cur_label,
                "current": cur_label,
                "message": f"カーネル定義は最新です: {cur_label}",
            },
        )

    if not args.no_cache_check:
        try:
            paths_by_pkg = evaluate_candidate_kernel_store_paths(
                root, candidate, runtime_only=True
            )
            cache_res = check_cache_presence(
                paths_by_pkg,
                repo=args.repo,
                tag=args.tag,
                allow_local_store=True,
            )
        except Exception as exc:
            msg = f"カーネルキャッシュ確認をスキップしました（{exc}）。現行 {cur_label} を維持します。"
            if args.strict:
                raise KernelUpdateError(msg) from exc
            return _emit_sync_result(
                args,
                {
                    "status": "skipped-cache-check-error",
                    "changed": False,
                    "previous": cur_label,
                    "current": cur_label,
                    "message": msg,
                },
            )
        if not cache_res["cached"]:
            return _emit_sync_result(
                args,
                {
                    "status": "skipped-uncached",
                    "changed": False,
                    "previous": cur_label,
                    "current": cur_label,
                    "candidate": new_label,
                    "missing": cache_res["missing"],
                    "message": (
                        f"新カーネル {new_label} のビルド済みキャッシュが未公開のため、"
                        f"ローカルビルド回避として同期をスキップしました（現行 {cur_label} を維持）。"
                    ),
                },
            )

    write_source_json_atomic(src_path, candidate)
    merged_kernel_input = False
    if remote_lock_raw and "flake.lock" not in dirty_files:
        try:
            merged_kernel_input = merge_nixpkgs_kernel_node(root / "flake.lock", remote_lock_raw)
        except Exception:
            merged_kernel_input = False

    suffix = "（nixpkgs-kernel ロックも更新）" if merged_kernel_input else ""
    return _emit_sync_result(
        args,
        {
            "status": "updated-source",
            "changed": True,
            "previous": cur_label,
            "current": new_label,
            "origin": cand_origin,
            "mergedNixpkgsKernel": merged_kernel_input,
            "message": f"カーネル定義を同期しました ({cand_origin}): {cur_label} → {new_label}{suffix}",
        },
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Ringo Linux kernel v4 auto-update & sync CLI.")
    sub = parser.add_subparsers(dest="command", required=True)

    p_check = sub.add_parser("check", help="Check kernel.org for newer stable kernel releases.")
    p_check.add_argument("--root", type=Path, default=Path("."))
    p_check.add_argument("--track", choices=["latest", "branch"], default=None)
    p_check.add_argument("--version", default=None)
    p_check.add_argument("--exclude-versions", default="")
    p_check.add_argument("--resolve-hash", action="store_true")
    p_check.add_argument("--no-prefetch", action="store_true")
    p_check.add_argument("--releases-file", type=Path, default=None)
    p_check.add_argument("--json", action="store_true")
    p_check.set_defaults(func=cmd_check)

    p_apply = sub.add_parser("apply", help="Atomically update pkgs/linux-ringo/source.json.")
    p_apply.add_argument("--root", type=Path, default=Path("."))
    p_apply.add_argument("--version", required=True)
    p_apply.add_argument("--src-version", default=None)
    p_apply.add_argument("--hash", default=None)
    p_apply.add_argument("--url", default=None)
    p_apply.add_argument("--moniker", default=None)
    p_apply.add_argument("--released", default=None)
    p_apply.add_argument("--track", choices=["latest", "branch"], default=None)
    p_apply.add_argument("--local-version", default=None)
    p_apply.add_argument("--no-prefetch", action="store_true")
    p_apply.set_defaults(func=cmd_apply)

    p_rhash = sub.add_parser("recipe-hash", help="Print deterministic SHA-256 of the kernel recipe.")
    p_rhash.add_argument("--root", type=Path, default=Path("."))
    p_rhash.set_defaults(func=cmd_recipe_hash)

    p_cache = sub.add_parser("check-cache", help="Verify linux-ringo & v4l2loopback-ringo in nix-cache.")
    p_cache.add_argument("--root", type=Path, default=Path("."))
    p_cache.add_argument("--repo", default=DEFAULT_CACHE_REPO)
    p_cache.add_argument("--tag", default=DEFAULT_CACHE_TAG)
    p_cache.add_argument("--runtime-only", action="store_true")
    p_cache.add_argument("--variant", choices=["cpu", "default"], default="cpu")
    p_cache.add_argument("--allow-local-store", action="store_true")
    p_cache.add_argument("--json", action="store_true")
    p_cache.set_defaults(func=cmd_check_cache)

    p_build = sub.add_parser("build", help="Build linux-ringo & v4l2loopback-ringo with adaptive cores.")
    p_build.add_argument("--root", type=Path, default=Path("."))
    p_build.add_argument("--run-checks", action="store_true")
    p_build.add_argument("--cpu", action="store_true", help="Build standard CPU GCC kernel variant instead of host default")
    p_build.add_argument("--max-jobs", type=int, default=1)
    p_build.add_argument("--cores", type=int, default=None)
    p_build.set_defaults(func=cmd_build)

    p_sync = sub.add_parser("sync-local", help="Safely sync cached kernel source.json into a dev repo.")
    p_sync.add_argument("--root", type=Path, default=Path("."))
    p_sync.add_argument("--remote", default="origin")
    p_sync.add_argument("--branch", default="master")
    p_sync.add_argument("--public-url", default=DEFAULT_PUBLIC_SOURCE_URL)
    p_sync.add_argument("--repo", default=DEFAULT_CACHE_REPO)
    p_sync.add_argument("--tag", default=DEFAULT_CACHE_TAG)
    p_sync.add_argument("--no-git-ff", action="store_true")
    p_sync.add_argument("--no-cache-check", action="store_true")
    p_sync.add_argument("--strict", action="store_true")
    p_sync.add_argument("--json", action="store_true")
    p_sync.set_defaults(func=cmd_sync_local)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return int(args.func(args))
    except KernelUpdateError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
