#!/usr/bin/env python3
"""Patch VSCodium app resources for builtin Japanese localization without
touching any file covered by product.json checksums."""

from __future__ import annotations

import argparse
import hashlib
import json
import re
from pathlib import Path


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def replace_exact_once(text: str, pattern: re.Pattern[str], repl_fn, label: str) -> str:
    matches = list(pattern.finditer(text))
    if len(matches) != 1:
        raise RuntimeError(
            f"Expected exactly 1 match for {label}, found {len(matches)}"
        )
    m = matches[0]
    replacement = repl_fn(m)
    return text[: m.start()] + replacement + text[m.end() :]


def make_lp_fallback_fn(fn_name: str, arg_name: str, join_fn: str, fs_mod: str) -> str:
    # Reads user languagepacks.json (if present) and fills any missing or stale-store
    # entries from out/ringo-languagepacks.json next to import.meta.dirname.
    return (
        f"async function {fn_name}({arg_name}){{"
        f"let _u={{}};"
        f'try{{_u=JSON.parse(await {fs_mod}.readFile({join_fn}({arg_name},"languagepacks.json"),"utf-8"))||{{}};}}catch{{}}'
        f"try{{"
        f'let _b=JSON.parse(await {fs_mod}.readFile({join_fn}(import.meta.dirname,"ringo-languagepacks.json"),"utf-8"))||{{}};'
        f"for(let _k of Object.keys(_b)){{"
        f"let _cur=_u[_k],_vp=_cur?.translations?.vscode,_ok=!1;"
        f'if(typeof _vp==="string"){{try{{await {fs_mod}.access(_vp);_ok=!0;}}catch{{}}}}'
        f"if(!_ok)_u[_k]=_b[_k];"
        f"}}"
        f"}}catch{{}}"
        f"return Object.keys(_u).length?_u:void 0;"
        f"}}"
    )


def patch_ja_extension_and_manifest(app_dir: Path, ja_ext_dir: Path) -> None:
    pkg_path = ja_ext_dir / "package.json"
    if not pkg_path.is_file():
        raise RuntimeError(f"Missing Japanese language pack manifest: {pkg_path}")

    pkg = json.loads(pkg_path.read_text(encoding="utf-8"))
    pkg.setdefault("engines", {})["vscode"] = "*"
    pkg_path.write_text(
        json.dumps(pkg, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )

    publisher = str(pkg.get("publisher", "MS-CEINTL"))
    name = str(pkg.get("name", "vscode-language-pack-ja"))
    ext_id = f"{publisher}.{name}".lower()
    version = str(pkg["version"])

    localizations = (pkg.get("contributes") or {}).get("localizations") or []
    ja_loc = next(
        (loc for loc in localizations if loc.get("languageId") == "ja"), None
    )
    if ja_loc is None:
        raise RuntimeError(f"No 'ja' localization entry in {pkg_path}")

    translations: dict[str, str] = {}
    for entry in ja_loc.get("translations") or []:
        tid = entry["id"]
        rel = entry["path"]
        resolved = (ja_ext_dir / rel).resolve()
        if not resolved.is_file():
            raise RuntimeError(f"Missing translation file for {tid}: {resolved}")
        translations[tid] = str(resolved)

    if "vscode" not in translations:
        raise RuntimeError("Japanese language pack is missing 'vscode' translation")

    # Matches sharedProcessMain.js updateHash(): md5(ext_id + version)
    pack_hash = hashlib.md5(f"{ext_id}{version}".encode("utf-8")).hexdigest()
    label = ja_loc.get("localizedLanguageName") or ja_loc.get("languageName") or "日本語"

    ringo_lp = {
        "ja": {
            "hash": pack_hash,
            "extensions": [
                {
                    "extensionIdentifier": {"id": ext_id},
                    "version": version,
                }
            ],
            "translations": translations,
            "label": label,
        }
    }
    lp_out = app_dir / "out" / "ringo-languagepacks.json"
    lp_out.write_text(
        json.dumps(ringo_lp, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


def patch_main_impl(main_impl_path: Path) -> None:
    text = main_impl_path.read_text(encoding="utf-8")

    pat_lp = re.compile(
        r'async function (\w+)\((\w+)\)\{let (\w+)=(\w+)\(\2,"languagepacks\.json"\);'
        r'try\{return JSON\.parse\(await (\w+)\.readFile\(\3,"utf-8"\)\)\}catch\{return\}\}'
    )
    text = replace_exact_once(
        text,
        pat_lp,
        lambda m: make_lp_fallback_fn(m.group(1), m.group(2), m.group(4), m.group(5)),
        "mainImpl.js languagepacks.json reader",
    )

    pat_loc = re.compile(
        r"var (\w+)=(\w+)\((\w+)\);(\1&&\(\w+=\w+\(\{userLocale:\1,osLocale:(\w+),)"
    )

    def repl_loc(m: re.Match[str]) -> str:
        qm, yv, qv, rest, sp = m.group(1), m.group(2), m.group(3), m.group(4), m.group(5)
        return (
            f"var {qm}={yv}({qv});"
            f'if(!{qm}){{let _re=(process.env.LC_ALL||process.env.LC_MESSAGES||process.env.LANG||"").toLowerCase();'
            f'if({sp}.startsWith("ja")||_re.startsWith("ja")){qm}="ja";}}'
            f"{rest}"
        )

    text = replace_exact_once(
        text,
        pat_loc,
        repl_loc,
        "mainImpl.js OS locale auto-ja fallback",
    )
    main_impl_path.write_text(text, encoding="utf-8")


def patch_cli_js(cli_path: Path) -> None:
    text = cli_path.read_text(encoding="utf-8")

    pat_lp = re.compile(
        r'async function (\w+)\((\w+)\)\{let (\w+)=(\w+)\(\2,"languagepacks\.json"\);'
        r'try\{return JSON\.parse\(await (\w+)\.readFile\(\3,"utf-8"\)\)\}catch\{return\}\}'
    )
    text = replace_exact_once(
        text,
        pat_lp,
        lambda m: make_lp_fallback_fn(m.group(1), m.group(2), m.group(4), m.group(5)),
        "cli.js languagepacks.json reader",
    )

    # Do not leak cli.js's dummy "en" VSCODE_NLS_CONFIG into the spawned Electron GUI.
    pat_spawn_env = re.compile(
        r'(let (\w+)=\{\.\.\.process\.env,ELECTRON_NO_ATTACH_CONSOLE:"1"\};delete \2\.ELECTRON_RUN_AS_NODE;)'
    )
    text = replace_exact_once(
        text,
        pat_spawn_env,
        lambda m: f"{m.group(1)}delete {m.group(2)}.VSCODE_NLS_CONFIG;",
        "cli.js Electron GUI spawn env cleanup",
    )

    cli_path.write_text(text, encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app-dir", type=Path, required=True)
    parser.add_argument("--ja-ext-dir", type=Path, required=True)
    args = parser.parse_args()

    app_dir = args.app_dir.resolve()
    ja_ext_dir = args.ja_ext_dir.resolve()

    product_path = app_dir / "product.json"
    product = json.loads(product_path.read_text(encoding="utf-8"))
    checksum_targets = list((product.get("checksums") or {}).keys())
    before_hashes = {}
    for rel in checksum_targets:
        target = app_dir / "out" / rel
        if target.is_file():
            before_hashes[rel] = sha256_file(target)

    patch_ja_extension_and_manifest(app_dir, ja_ext_dir)
    patch_main_impl(app_dir / "out" / "mainImpl.js")
    patch_cli_js(app_dir / "out" / "cli.js")

    for rel, old_digest in before_hashes.items():
        new_digest = sha256_file(app_dir / "out" / rel)
        if new_digest != old_digest:
            raise RuntimeError(f"Checksummed file was unexpectedly modified: {rel}")

    print(
        f"Patched VSCodium Japanese NLS successfully ({len(before_hashes)} checksummed files preserved)."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
