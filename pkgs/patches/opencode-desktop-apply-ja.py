#!/usr/bin/env python3
"""OpenCode Desktop の未翻訳日本語キーを前方互換に補完するスクリプト。"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

PLACEHOLDER_RE = re.compile(r"\{\{[^{}]+\}\}")
CORE_LAYERS = ("fill", "official", "intl", "rune")


def load_json_dict(path: Path) -> dict[str, str]:
    if not path.is_file():
        return {}
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise ValueError(f"{path}: JSON object を期待しました")
    result: dict[str, str] = {}
    for k, v in data.items():
        if not isinstance(k, str) or not isinstance(v, str):
            raise ValueError(f"{path}: キーと値は文字列である必要があります ({k!r})")
        result[k] = v
    return result


def write_json_dict(path: Path, data: dict[str, str]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )


def assert_placeholders_match(scope: str, key: str, en_val: str, ja_val: str) -> None:
    if not ja_val.strip():
        raise ValueError(f"{scope} {key}: 日本語訳が空です")
    en_ph = sorted(PLACEHOLDER_RE.findall(en_val))
    ja_ph = sorted(PLACEHOLDER_RE.findall(ja_val))
    if en_ph != ja_ph:
        raise ValueError(
            f"{scope} {key}: プレースホルダーが一致しません "
            f"(en={en_ph}, ja={ja_ph})"
        )


def apply_translations(fill_path: Path, desktop_root: Path) -> tuple[int, dict[str, int]]:
    raw_fill = json.loads(fill_path.read_text(encoding="utf-8"))
    if not isinstance(raw_fill, dict):
        raise ValueError(f"{fill_path}: トップレベルは JSON object である必要があります")
    core_fill = raw_fill.get("core", {})
    plugins_fill = raw_fill.get("plugins", {})
    if not isinstance(core_fill, dict) or not isinstance(plugins_fill, dict):
        raise ValueError(f"{fill_path}: 'core' と 'plugins' は JSON object である必要があります")

    core_en: dict[str, str] = {}
    core_ja: dict[str, str] = {}
    core_added = 0
    core_locales_dir = desktop_root / "crates" / "opencode-i18n" / "locales"
    if core_locales_dir.is_dir():
        for layer in CORE_LAYERS:
            core_en.update(load_json_dict(core_locales_dir / layer / "en.json"))
            core_ja.update(load_json_dict(core_locales_dir / layer / "ja.json"))

        core_fill_path = core_locales_dir / "fill" / "ja.json"
        existing_core_fill = load_json_dict(core_fill_path)
        for key in sorted(core_fill):
            ja_val = core_fill[key]
            if not isinstance(ja_val, str):
                raise ValueError(f"core {key}: 値が文字列ではありません")
            if key not in core_en or key in core_ja:
                continue
            assert_placeholders_match("core", key, core_en[key], ja_val)
            existing_core_fill[key] = ja_val
            core_ja[key] = ja_val
            core_added += 1

        if core_added > 0:
            write_json_dict(core_fill_path, existing_core_fill)

    plugin_added: dict[str, int] = {}
    plugins_dir = desktop_root / "plugins"
    if plugins_dir.is_dir():
        for pdir in sorted(p for p in plugins_dir.iterdir() if p.is_dir()):
            ldir = pdir / "locales"
            if not ldir.is_dir():
                continue
            pid = pdir.name
            p_en: dict[str, str] = {}
            p_ja: dict[str, str] = {}
            for rel, target in (
                ("fill/en.json", p_en),
                ("en.json", p_en),
                ("fill/ja.json", p_ja),
                ("ja.json", p_ja),
            ):
                target.update(load_json_dict(ldir / rel))

            p_fill_path = ldir / "fill" / "ja.json"
            existing_p_fill = load_json_dict(p_fill_path)
            p_explicit = plugins_fill.get(pid, {})
            if not isinstance(p_explicit, dict):
                raise ValueError(f"plugins.{pid}: JSON object を期待しました")

            added_count = 0
            for key in sorted(p_en):
                if key in p_ja:
                    continue
                prefixed = f"plugin.{pid}.{key}"
                inherited_ok = (
                    prefixed in core_ja
                    and (not core_en or core_en.get(prefixed) == p_en[key])
                    and sorted(PLACEHOLDER_RE.findall(p_en[key]))
                    == sorted(PLACEHOLDER_RE.findall(core_ja[prefixed]))
                )
                if inherited_ok:
                    ja_val = core_ja[prefixed]
                    assert_placeholders_match(f"plugin:{pid}(inherited)", key, p_en[key], ja_val)
                    existing_p_fill[key] = ja_val
                    added_count += 1
                elif key in p_explicit:
                    ja_val = p_explicit[key]
                    if not isinstance(ja_val, str):
                        raise ValueError(f"plugins.{pid}.{key}: 値が文字列ではありません")
                    assert_placeholders_match(f"plugin:{pid}", key, p_en[key], ja_val)
                    existing_p_fill[key] = ja_val
                    added_count += 1

            if added_count > 0:
                write_json_dict(p_fill_path, existing_p_fill)
                plugin_added[pid] = added_count

    return core_added, plugin_added


def main() -> int:
    if len(sys.argv) not in (2, 3):
        print(f"usage: {sys.argv[0]} FILL_JSON [DESKTOP_ROOT]", file=sys.stderr)
        return 2
    fill_path = Path(sys.argv[1])
    desktop_root = Path(sys.argv[2]) if len(sys.argv) == 3 else Path(".")
    core_added, plugin_added = apply_translations(fill_path, desktop_root)
    total_plugins = sum(plugin_added.values())
    details = ", ".join(f"{k}={v}" for k, v in sorted(plugin_added.items()))
    print(f"opencode-desktop ja l10n applied: core={core_added}, plugins={total_plugins} ({details})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
