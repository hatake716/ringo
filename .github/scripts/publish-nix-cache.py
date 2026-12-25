#!/usr/bin/env python3
"""Build, sign, flatten, and publish Ringo custom package Nix binary cache to GitHub Releases
(and optional external Nix stores such as Cloudflare R2 / S3 / Attic).

Designed for hybrid operation between:
1. GitHub Actions sharded matrix builds on the public repository (`--max-jobs 2 --cores 2`)
2. Local maintainer workstations (`--max-jobs 4 --cores 4`)

Key properties:
- Fast-skip deduplication: checks existing `<hash>.narinfo` assets on the target release
  before invoking `nix build`, so packages already uploaded locally are skipped cleanly.
- Matrix planning (`--plan-matrix`) + shard staging (`--stage-dir`) + merged atomic publish
  (`--upload-staged`) for parallel CI execution without race conditions.
- License-safe filtering: excludes `claude-desktop`, `lsfg-vk-dual-gpu`, `installer-iso`,
  any non-free / non-redistributable / NC / ND derivation, and known unfree transitive
  closure paths (`antigravity-cli`, `android-sdk-platform-tools`, etc.).
- Atomic release upload ordering: uploads new `.nar.zst` assets FIRST, `.narinfo` SECOND,
  and `nix-cache-info` LAST so clients never observe dangling `.narinfo` entries.
"""

from __future__ import annotations

import argparse
import ast
import datetime as dt
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

DEFAULT_REPO = "hatake716/ringo"
DEFAULT_TAG = "nix-cache"
DEFAULT_KEY_FILE = Path.home() / ".config/ringo/nix-cache-secret.key"
DEFAULT_MAX_ASSETS = 850
UPLOAD_BATCH_SIZE = 20

EXPLICIT_EXCLUDED_PACKAGES = {
    "claude-desktop",
    "lsfg-vk-dual-gpu",
    "installer-iso",
}

EXCLUDED_CLOSURE_RE = re.compile(
    r"(?:claude-desktop|lsfg-vk-dual-gpu|antigravity-cli|android-sdk-platform-tools|"
    r"android-sdk|google-chrome|spotify|discord|steam-unwrapped)",
    re.IGNORECASE,
)

SHARD_GROUPS: list[tuple[str, set[str]]] = [
    ("linux-ringo", {"linux-ringo", "v4l2loopback-ringo"}),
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
            "steam-dual-gpu",
            "steam-dual-gpu-defaults",
        },
    ),
]


def log(msg: str) -> None:
    print(f"[publish-nix-cache] {msg}", file=sys.stderr, flush=True)


def run_cmd(
    cmd: list[str],
    *,
    capture: bool = False,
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
        stdout=subprocess.PIPE if capture else None,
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


def evaluate_package_licenses(flake_dir: Path) -> dict[str, dict[str, Any]]:
    # IMPORTANT: Do NOT name a JSON attribute `outPath` because builtins.toJSON
    # collapses any attrset containing `outPath` into a plain string.
    expr = f"""
let
  fl = builtins.getFlake "{flake_dir.as_posix()}";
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
in builtins.mapAttrs (n: p: {{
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
}}) ps
"""
    raw = run_cmd(
        ["nix", "eval", "--impure", "--json", "--expr", expr],
        capture=True,
    ).stdout.decode("utf-8")
    return json.loads(raw)


def is_excluded_package(name: str, meta: dict[str, Any]) -> tuple[bool, str]:
    if name in EXPLICIT_EXCLUDED_PACKAGES:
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


def read_nixpkgs_short_rev(flake_lock: Path) -> str:
    try:
        data = json.loads(flake_lock.read_text(encoding="utf-8"))
        rev = data["nodes"]["nixpkgs"]["locked"]["rev"]
        return rev[:12]
    except Exception:
        return "unknown"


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

    cache_info = cache_dir / "nix-cache-info"
    cache_info.write_text(
        "StoreDir: /nix/store\nWantMassQuery: 1\nPriority: 50\n",
        encoding="utf-8",
    )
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
) -> str:
    now = dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%d %H:%M UTC")
    cache_url = f"https://github.com/{repo}/releases/download/{tag}"
    return (
        f"Signed Nix binary cache for Ringo OSS custom packages.\n\n"
        f"- **Updated**: `{now}`\n"
        f"- **nixpkgs rev**: `{nixpkgs_rev}`\n"
        f"- **Cached top-level packages**: {included_count}\n"
        f"- **Uploaded store paths (latest run)**: {uploaded_paths}\n"
        f"- **Latest run compressed NAR size**: {compressed_mib:.1f} MiB (`zstd`)\n"
        f"- **Total release assets**: {total_assets}\n"
        f"- **Excluded (license / unfree)**: {', '.join(f'`{p}`' for p in sorted(excluded_pkgs))}\n"
        f"- **Substituter URL**: `{cache_url}`\n"
        f"- **Public Key**: `{pubkey}`\n"
    )


def plan_matrix(missing_pkgs: list[str]) -> dict[str, Any]:
    missing_set = set(missing_pkgs)
    assigned: set[str] = set()
    include: list[dict[str, str]] = []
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


def publish_cache_dir_to_release(
    *,
    cache_dir: Path,
    nar_files: list[Path],
    narinfo_files: list[Path],
    cache_info: Path,
    existing: dict[str, dict[str, Any]] | None,
    repo: str,
    tag: str,
    max_assets: int,
    nixpkgs_rev: str,
    included_count: int,
    excluded_pkgs: list[str],
    uploaded_paths_count: int,
    pubkey: str,
    dry_run: bool,
) -> int:
    existing_map = existing if existing is not None else {}
    compressed_bytes = sum(p.stat().st_size for p in nar_files)
    compressed_mib = compressed_bytes / (1024 * 1024)
    new_nars = [p for p in nar_files if p.name not in existing_map]
    all_upload_names = {p.name for p in (new_nars + narinfo_files + [cache_info])}
    projected_names = set(existing_map.keys()) | all_upload_names
    top_excluded = sorted(p for p in excluded_pkgs if p != "installer-iso")

    notes = build_release_notes(
        nixpkgs_rev=nixpkgs_rev,
        included_count=included_count,
        excluded_pkgs=top_excluded,
        uploaded_paths=uploaded_paths_count,
        total_assets=min(len(projected_names), max_assets),
        compressed_mib=compressed_mib,
        pubkey=pubkey,
        tag=tag,
        repo=repo,
    )

    if dry_run:
        log("DRY RUN complete — skipping GitHub Release upload.")
        log(f"Would upload: {len(new_nars)} new .nar.zst, {len(narinfo_files)} .narinfo, 1 nix-cache-info")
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

    current_names = {p.name for p in (nar_files + narinfo_files + [cache_info])}
    projected_total = len(set(existing_map.keys()) | all_upload_names)
    if projected_total > max_assets:
        to_remove_count = projected_total - max_assets
        candidates = sorted(
            (meta.get("createdAt", ""), name)
            for name, meta in existing_map.items()
            if name not in current_names
        )
        prune_names = [name for _, name in candidates[:to_remove_count]]
        log(f"Pruning {len(prune_names)} old unused assets to stay <= {max_assets} ...")
        for name in prune_names:
            run_cmd(
                ["gh", "release", "delete-asset", tag, name, "-R", repo, "--yes"],
                capture=True,
            )

    # Strict atomic ordering: NAR blobs FIRST, .narinfo SECOND, nix-cache-info LAST.
    upload_phase(repo, tag, "new .nar.zst", new_nars)
    upload_phase(repo, tag, ".narinfo", narinfo_files)
    upload_phase(repo, tag, "nix-cache-info", [cache_info])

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
    max_assets: int,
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

        if not narinfo_by_name:
            log("No new .narinfo files across staged shard directories; nothing to publish.")
            return 0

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

        cache_info = merged_dir / "nix-cache-info"
        cache_info.write_text(
            "StoreDir: /nix/store\nWantMassQuery: 1\nPriority: 50\n",
            encoding="utf-8",
        )
        run_cmd(["nix", "store", "info", "--store", f"file://{merged_dir.as_posix()}"], capture=True)

        nar_files = sorted(nar_by_name.values())
        narinfo_files = sorted(narinfo_by_name.values())
        if len(nar_files) + len(narinfo_files) + 1 > max_assets:
            raise RuntimeError(
                f"Merged upload needs {len(nar_files) + len(narinfo_files) + 1} assets, "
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
            nixpkgs_rev=nixpkgs_rev,
            included_count=included_count,
            excluded_pkgs=sorted(excluded_pkgs),
            uploaded_paths_count=len(selected_paths) or len(narinfo_files),
            pubkey=pubkey,
            dry_run=dry_run,
        )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Build, sign, and publish Ringo Nix binary cache to GitHub Releases."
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
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--forbidden-literals-from", type=Path, default=None)
    parser.add_argument("--plan-matrix", action="store_true")
    parser.add_argument("--packages", default="", help="Comma-separated package subset to build")
    parser.add_argument("--stage-dir", type=Path, default=None)
    parser.add_argument("--upload-staged", type=Path, nargs="+", default=None)
    parser.add_argument(
        "--target-store",
        default=os.environ.get("RINGO_NIX_CACHE_TARGET_STORE") or "",
        help="Optional additional Nix store URL (e.g. s3://bucket?endpoint=...)",
    )
    args = parser.parse_args()

    key_file = args.key_file.expanduser().resolve()

    if args.upload_staged:
        return merge_and_upload_staged(
            staged_dirs=[p.resolve() for p in args.upload_staged],
            repo=args.repo,
            tag=args.tag,
            key_file=key_file,
            max_assets=args.max_assets,
            dry_run=args.dry_run,
        )

    flake_dir = args.flake.resolve()
    forbidden_literals = load_forbidden_literals(args.forbidden_literals_from)
    nixpkgs_rev = read_nixpkgs_short_rev(flake_dir / "flake.lock")
    log(f"Evaluating licenses for {flake_dir} (nixpkgs rev: {nixpkgs_rev}) ...")
    pkg_meta = evaluate_package_licenses(flake_dir)

    included_pkgs: list[str] = []
    excluded_pkgs: list[str] = []
    for name in sorted(pkg_meta):
        skip, reason = is_excluded_package(name, pkg_meta[name])
        if skip:
            excluded_pkgs.append(name)
            log(f"  EXCLUDE {name}: {reason}")
        else:
            included_pkgs.append(name)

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
        log(f"Force mode enabled: building {len(build_pkgs)} cacheable package(s).")
    else:
        missing_pkgs = [
            name
            for name in candidate_pkgs
            if any(
                f"{store_path_hash(sp)}.narinfo" not in existing_map
                for sp in pkg_meta[name]["storePaths"]
            )
        ]
        build_pkgs = missing_pkgs

    if args.plan_matrix:
        matrix = plan_matrix(build_pkgs)
        log(
            f"Planned {len(matrix['include'])} shard(s) covering "
            f"{len(build_pkgs)}/{len(candidate_pkgs)} package(s)."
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
                        "excluded_pkgs": sorted(p for p in excluded_pkgs if p != "installer-iso"),
                        "selected_paths": [],
                    },
                    indent=2,
                ),
                encoding="utf-8",
            )

    if not build_pkgs:
        log(
            f"All {len(candidate_pkgs)} selected cacheable packages are already cached in "
            f"{args.repo}@{args.tag}; nothing to build or upload."
        )
        write_empty_stage()
        return 0

    log(
        f"Building {len(build_pkgs)} package(s) "
        f"(skipped {len(candidate_pkgs) - len(build_pkgs)} already cached; "
        f"max-jobs={args.max_jobs}, cores={args.cores}): {', '.join(build_pkgs)}"
    )
    build_targets = [f"{flake_dir.as_posix()}#packages.x86_64-linux.{p}^*" for p in build_pkgs]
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
        capture=True,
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
    skipped_already_cached = 0
    for entry, meta in sorted(info_map.items()):
        sigs = meta.get("signatures") or []
        if any(s.startswith("cache.nixos.org-1:") for s in sigs):
            continue
        full_path = entry if entry.startswith("/") else f"{store_dir}/{entry}"
        base = os.path.basename(full_path)
        base_low = base.lower()
        if EXCLUDED_CLOSURE_RE.search(base):
            skipped_unfree_closure.append(base)
            continue
        if any(lit in base_low for lit in forbidden_literals):
            raise RuntimeError(f"Refusing to cache store path containing forbidden literal: {base}")
        if not args.force and f"{store_path_hash(full_path)}.narinfo" in existing_map:
            skipped_already_cached += 1
            continue
        selected_paths.append(full_path)

    if skipped_unfree_closure:
        log(f"Excluded {len(skipped_unfree_closure)} license-restricted closure path(s):")
        for b in sorted(skipped_unfree_closure):
            log(f"  - {b}")
    if skipped_already_cached:
        log(f"Skipped {skipped_already_cached} non-upstream closure path(s) already present in release.")

    if not selected_paths:
        log(
            f"All non-upstream closure paths for {len(build_pkgs)} package(s) are already cached in "
            f"{args.repo}@{args.tag}; nothing to upload."
        )
        write_empty_stage()
        return 0

    if args.target_store:
        copy_to_target_store(
            target_store=args.target_store,
            key_file=key_file,
            selected_paths=selected_paths,
            dry_run=args.dry_run,
        )

    asset_count_needed = len(selected_paths) * 2 + 1
    if asset_count_needed > args.max_assets:
        raise RuntimeError(
            f"Single upload batch needs {asset_count_needed} release assets, exceeding --max-assets={args.max_assets}"
        )

    def prepare_cache_dir(cache_dir: Path) -> tuple[list[Path], list[Path], Path]:
        cache_dir.mkdir(parents=True, exist_ok=True)
        log(f"Signing and exporting {len(selected_paths)} store path(s) (zstd, parallel) ...")
        store_url = (
            f"file://{cache_dir.as_posix()}"
            f"?compression=zstd&parallel-compression=true&priority=50&secret-key={key_file.as_posix()}"
        )
        # Note: `nix copy --no-recursive` rejects paths referencing upstream `cache.nixos.org`
        # paths not present in the destination cache. Copy full closure to temp dir, then
        # strictly prune back to ONLY `selected_paths` before flattening and uploading.
        run_cmd(["nix", "copy", "--to", store_url] + selected_paths)

        keep_hashes = {store_path_hash(p) for p in selected_paths}
        keep_store_paths = set(selected_paths)
        keep_nars: set[str] = set()
        pruned_narinfos = 0
        url_re = re.compile(r"^URL:\s*nar/([^\s]+)\s*$", re.MULTILINE)
        store_path_re = re.compile(r"^StorePath:\s*(/[^\s]+)\s*$", re.MULTILINE)
        for nf in sorted(cache_dir.glob("*.narinfo")):
            stem = nf.name[: -len(".narinfo")]
            if stem not in keep_hashes:
                nf.unlink()
                pruned_narinfos += 1
                continue
            text = nf.read_text(encoding="utf-8")
            sp_match = store_path_re.search(text)
            if not sp_match or sp_match.group(1) not in keep_store_paths:
                nf.unlink()
                pruned_narinfos += 1
                continue
            sp_base = os.path.basename(sp_match.group(1))
            if EXCLUDED_CLOSURE_RE.search(sp_base):
                raise RuntimeError(f"Refusing to keep excluded store path: {sp_base}")
            m = url_re.search(text)
            if not m:
                raise RuntimeError(f"Expected 'URL: nar/...' line missing in {nf.name}")
            keep_nars.add(m.group(1))

        nar_dir = cache_dir / "nar"
        pruned_nars = 0
        if nar_dir.is_dir():
            for entry in sorted(nar_dir.iterdir()):
                if entry.name not in keep_nars:
                    entry.unlink()
                    pruned_nars += 1
        log(
            f"Pruned {pruned_narinfos} upstream/excluded .narinfo and {pruned_nars} NAR files; "
            f"kept {len(keep_nars)} NARs for {len(selected_paths)} path(s)."
        )

        nar_files, narinfo_files, cache_info = flatten_and_verify_cache(cache_dir, key_name)
        compressed_mib = sum(p.stat().st_size for p in nar_files) / (1024 * 1024)
        log(
            f"Flattened cache verified: {len(nar_files)} .nar.zst ({compressed_mib:.1f} MiB), "
            f"{len(narinfo_files)} .narinfo, 1 nix-cache-info"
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
                    "excluded_pkgs": sorted(p for p in excluded_pkgs if p != "installer-iso"),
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
            nixpkgs_rev=nixpkgs_rev,
            included_count=len(included_pkgs),
            excluded_pkgs=excluded_pkgs,
            uploaded_paths_count=len(selected_paths),
            pubkey=pubkey,
            dry_run=args.dry_run,
        )


if __name__ == "__main__":
    raise SystemExit(main())
