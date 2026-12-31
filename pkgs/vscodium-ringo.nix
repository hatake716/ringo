# 機能追加版 VSCodium (`vscodium-ringo`)
# - Ringo 外観テーマ連携 (`ringo.theme-ringo`: Ringo Dark / Ringo Light)
# - 日本語化パッチ (`ms-ceintl.vscode-language-pack-ja` 同梱 + OS ロケール自動 `ja` 切替、`product.json` checksums 無改変)
# - 初期プラグイン 5 本同梱:
#   1. jnoortheen.nix-ide
#   2. fogio.jetbrains-product-icon-theme
#   3. anthropic.claude-code
#   4. openai.chatgpt (Codex 公式拡張)
#   5. google.google-antigravity (Google Antigravity 公式拡張)
{
  lib,
  stdenv,
  fetchurl,
  unzip,
  autoPatchelfHook,
  zlib,
  alsa-lib,
  openssl,
  python3,
  bash,
  upstreamPkgs,
  ...
}:

let
  mkOpenVsxExtension =
    {
      publisher,
      name,
      version,
      url,
      hash,
      extraNativeBuildInputs ? [ ],
      extraBuildInputs ? [ ],
      dontPatchELF ? true,
      postInstall ? "",
      preFixup ? "",
      doInstallCheck ? false,
      installCheckPhase ? "",
    }:
    stdenv.mkDerivation {
      pname = "vscode-extension-${publisher}-${name}";
      inherit version dontPatchELF doInstallCheck;

      src = fetchurl {
        inherit url hash;
      };

      nativeBuildInputs = [ unzip ] ++ extraNativeBuildInputs;
      buildInputs = extraBuildInputs;

      unpackPhase = ''
        runHook preUnpack
        unzip -q "$src"
        runHook postUnpack
      '';

      sourceRoot = "extension";
      dontConfigure = true;
      dontBuild = true;
      dontStrip = true;
      strictDeps = true;

      installPhase = ''
        runHook preInstall
        dest="$out/share/vscode/extensions/${publisher}.${name}"
        mkdir -p "$dest"
        cp -a . "$dest/"
        chmod -R u+rwX,go+rX,go-w "$dest"
        ${postInstall}
        runHook postInstall
      '';

      inherit preFixup installCheckPhase;

      meta = {
        platforms = [ "x86_64-linux" ];
      };
    };

  jetbrainsProductIconTheme = mkOpenVsxExtension {
    publisher = "fogio";
    name = "jetbrains-product-icon-theme";
    version = "1.2.1";
    url = "https://open-vsx.org/api/fogio/jetbrains-product-icon-theme/1.2.1/file/fogio.jetbrains-product-icon-theme-1.2.1.vsix";
    hash = "sha256-n6Mzs7mjqgaoIP7o/m7/moDfUPDONqQ5DtQuc6EUlLE=";
  };

  googleAntigravityExt = mkOpenVsxExtension {
    publisher = "google";
    name = "google-antigravity";
    version = "1.14.0";
    url = "https://open-vsx.org/api/Google/google-antigravity/1.14.0/file/Google.google-antigravity-1.14.0.vsix";
    hash = "sha256-8B2vzI1/zx6PIxeN0N5/F4xbFIXDMczYfgP+ubfqDaE=";
  };

  openaiChatgptExt = mkOpenVsxExtension {
    publisher = "openai";
    name = "chatgpt";
    version = "26.51218.102019";
    url = "https://open-vsx.org/api/openai/chatgpt/linux-x64/26.51218.102019/file/openai.chatgpt-26.51218.102019@linux-x64.vsix";
    hash = "sha256-1EpTcvxokovxjut0JuzzwIW8zNeeFZPYl39mOCo/+nQ=";
    extraNativeBuildInputs = [ autoPatchelfHook ];
    extraBuildInputs = [
      (lib.getLib stdenv.cc.cc)
      zlib
      alsa-lib
      openssl
    ];
    dontPatchELF = false;
    postInstall = ''
      for bin in \
        "$dest/bin/linux-x86_64/codex" \
        "$dest/bin/linux-x86_64/codex-code-mode-host" \
        "$dest/bin/linux-x86_64/codex-resources/voice/bin/codex-voice-host"
      do
        if [ -f "$bin" ]; then
          chmod +x "$bin"
        fi
      done
    '';
    preFixup = ''
      voice_lib="$out/share/vscode/extensions/openai.chatgpt/bin/linux-x86_64/codex-resources/voice/lib"
      if [ -d "$voice_lib" ]; then
        addAutoPatchelfSearchPath "$voice_lib"
      fi
    '';
    doInstallCheck = true;
    installCheckPhase = ''
      runHook preInstallCheck
      "$out/share/vscode/extensions/openai.chatgpt/bin/linux-x86_64/codex" --version
      runHook postInstallCheck
    '';
  };

  jaLangPack = upstreamPkgs.vscode-extensions.ms-ceintl.vscode-language-pack-ja;
  nixIdeExt = upstreamPkgs.vscode-extensions.jnoortheen.nix-ide;
  claudeCodeExt = upstreamPkgs.vscode-extensions.anthropic.claude-code;

  ringoThemeSrc = ../desktop/ringo/themes/vscodium;
  patchScript = ./patches/vscodium-ringo-patch.py;
in
upstreamPkgs.vscodium.overrideAttrs (old: {
  pname = "vscodium-ringo";

  postInstall = (old.postInstall or "") + ''
    appDir="$out/lib/vscode/resources/app"
    extDir="$appDir/extensions"

    # 1. Ringo 外観テーマ拡張 (`ringo.theme-ringo`)
    rm -rf "$extDir/theme-ringo"
    mkdir -p "$extDir/theme-ringo"
    cp -a "${ringoThemeSrc}/." "$extDir/theme-ringo/"
    chmod -R u+rwX,go+rX,go-w "$extDir/theme-ringo"

    # 2. 日本語言語パック (`ms-ceintl.vscode-language-pack-ja`)
    jaSrc="${jaLangPack}/share/vscode/extensions/${jaLangPack.vscodeExtUniqueId}"
    jaDst="$extDir/ms-ceintl.vscode-language-pack-ja"
    test -d "$jaSrc"
    rm -rf "$jaDst"
    mkdir -p "$jaDst"
    cp -a "$jaSrc/." "$jaDst/"
    chmod -R u+rwX,go+rX,go-w "$jaDst"

    # 3. 初期プラグイン 5 本
    # Node.js 拡張ホストは require("vscode") 呼び出し元を realpath で解決し、
    # $out/lib/vscode/resources/app/extensions/<ext> 配下の拡張 ID へ対応付ける。
    # extension.js 等を外部 store へのシンボリックリンクにすると nullExtensionDescription に
    # 誤判定されて URI ハンドラ登録で衝突するため、JS/JSON 資産は実ファイルとしてコピーし、
    # 大容量のネイティブバイナリ・ブラウザ用 Webview 資産のみシンボリックリンクで維持する。
    install_ext() {
      local src="$1"
      local dst="$2"
      shift 2
      ${python3}/bin/python3 - "$src" "$dst" "$@" <<'PY'
import os
import shutil
import sys
from pathlib import Path

src_root = Path(sys.argv[1]).resolve()
dst_root = Path(sys.argv[2])
if not src_root.is_dir():
    raise FileNotFoundError(f"extension source directory not found: {src_root}")

symlink_subs = []
for raw_sub in sys.argv[3:]:
    clean = raw_sub.strip("/")
    rel_sub = Path(clean)
    if not clean or rel_sub.is_absolute() or ".." in rel_sub.parts:
        raise ValueError(f"invalid symlink subpath: {raw_sub!r}")
    if not (src_root / rel_sub).exists():
        raise FileNotFoundError(f"missing symlink subpath {rel_sub} in {src_root}")
    symlink_subs.append(rel_sub)

if dst_root.is_symlink() or dst_root.is_file():
    dst_root.unlink()
elif dst_root.exists():
    shutil.rmtree(dst_root)

def is_under_symlink_sub(rel: Path) -> bool:
    return any(rel == s or s in rel.parents for s in symlink_subs)

def copy_tree(src_dir: Path, dst_dir: Path, rel_dir: Path) -> None:
    dst_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(dst_dir, 0o755)
    for entry in src_dir.iterdir():
        rel = rel_dir / entry.name
        dst_entry = dst_dir / entry.name
        in_symlink = is_under_symlink_sub(rel)
        if entry.is_dir() and not (in_symlink and entry.is_symlink()):
            next_src = entry.resolve() if entry.is_symlink() else entry
            copy_tree(next_src, dst_entry, rel)
        elif in_symlink:
            os.symlink(os.path.realpath(entry), dst_entry)
        else:
            real_src = Path(os.path.realpath(entry))
            shutil.copyfile(real_src, dst_entry)
            perm = 0o755 if (real_src.stat().st_mode & 0o111) else 0o644
            os.chmod(dst_entry, perm)

copy_tree(src_root, dst_root, Path("."))
PY
    }

    install_ext "${nixIdeExt}/share/vscode/extensions/${nixIdeExt.vscodeExtUniqueId}" "$extDir/jnoortheen.nix-ide"
    install_ext "${jetbrainsProductIconTheme}/share/vscode/extensions/fogio.jetbrains-product-icon-theme" "$extDir/fogio.jetbrains-product-icon-theme"
    install_ext "${claudeCodeExt}/share/vscode/extensions/${claudeCodeExt.vscodeExtUniqueId}" "$extDir/anthropic.claude-code" "resources/native-binary"
    install_ext "${openaiChatgptExt}/share/vscode/extensions/openai.chatgpt" "$extDir/openai.chatgpt" "bin" "webview"
    install_ext "${googleAntigravityExt}/share/vscode/extensions/google.google-antigravity" "$extDir/google.google-antigravity"

    # 4. 日本語化パッチ適用 (product.json の checksums 対象ファイルは無改変)
    ${python3}/bin/python3 ${patchScript} \
      --app-dir "$appDir" \
      --ja-ext-dir "$jaDst"
  '';

  postFixup = (old.postFixup or "") + ''
    for sh_script in "$out/bin/.codium-wrapped" "$out/lib/vscode/bin/codium"; do
      if [ -f "$sh_script" ] && [ ! -L "$sh_script" ]; then
        sed -i "1s|^#!/usr/bin/env sh\$|#!${bash}/bin/sh|" "$sh_script"
      fi
    done
    desktop="$out/share/applications/codium.desktop"
    test -f "$desktop"
    ${python3}/bin/python3 - "$desktop" <<'PY'
from pathlib import Path
import sys

p = Path(sys.argv[1])
lines = p.read_text(encoding="utf-8").splitlines(keepends=True)

def insert_after(src_lines, prefix, entry):
    key = entry.split("=", 1)[0] + "="
    in_entry = False
    for line in src_lines:
        stripped = line.strip()
        if stripped.startswith("["):
            in_entry = (stripped == "[Desktop Entry]")
        elif in_entry and line.startswith(key):
            return src_lines
    out = []
    in_entry = False
    inserted = False
    for line in src_lines:
        stripped = line.strip()
        if stripped.startswith("["):
            if in_entry and not inserted:
                out.append(entry + "\n")
                inserted = True
            in_entry = (stripped == "[Desktop Entry]")
        out.append(line)
        if in_entry and not inserted and line.startswith(prefix):
            out.append(entry + "\n")
            inserted = True
    if in_entry and not inserted:
        out.append(entry + "\n")
        inserted = True
    if not inserted:
        raise RuntimeError(f"missing [Desktop Entry] section for {entry!r}")
    return out

lines = insert_after(lines, "GenericName=", "GenericName[ja]=テキストエディター")
lines = insert_after(lines, "Comment=", "Comment[ja]=Ringo テーマ連携・日本語対応コードエディター")
p.write_text("".join(lines), encoding="utf-8")
PY
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    appDir="$out/lib/vscode/resources/app"
    extDir="$appDir/extensions"

    # 1. 全 7 拡張が実ディレクトリとして存在し package.json / JS ファイルが実体配置されている
    ${python3}/bin/python3 - "$extDir" <<'PY'
import json
import os
import sys
from pathlib import Path

ext_root = Path(sys.argv[1])
exts = [
    "theme-ringo",
    "ms-ceintl.vscode-language-pack-ja",
    "jnoortheen.nix-ide",
    "fogio.jetbrains-product-icon-theme",
    "anthropic.claude-code",
    "openai.chatgpt",
    "google.google-antigravity",
]

for name in exts:
    ext_dir = ext_root / name
    assert ext_dir.is_dir() and not ext_dir.is_symlink(), f"extension dir missing or symlink: {ext_dir}"
    real_ext = os.path.realpath(ext_dir)
    pkg_json = ext_dir / "package.json"
    assert pkg_json.is_file() and not pkg_json.is_symlink(), f"package.json missing or symlink: {pkg_json}"
    meta = json.loads(pkg_json.read_text(encoding="utf-8"))

    main_rel = meta.get("main")
    if isinstance(main_rel, str) and main_rel:
        main_path = ext_dir / main_rel
        if not main_path.exists() and not main_path.suffix:
            main_path = Path(str(main_path) + ".js")
        assert main_path.is_file(), f"missing main entry: {main_path}"
        assert not main_path.is_symlink(), f"main entry must not be symlink: {main_path}"
        real_main = os.path.realpath(main_path)
        assert real_main.startswith(real_ext + os.sep), f"main realpath escapes ext_dir: {real_main}"

    for p in ext_dir.rglob("*"):
        if p.suffix not in (".js", ".cjs", ".mjs"):
            continue
        rel = p.relative_to(ext_dir)
        if name == "openai.chatgpt" and rel.parts and rel.parts[0] == "webview":
            continue
        assert p.is_file() and not p.is_symlink(), f"JS file must not be symlink: {p}"
        real_p = os.path.realpath(p)
        assert real_p.startswith(real_ext + os.sep), f"JS realpath escapes ext_dir: {real_p}"

for heavy in [
    ext_root / "anthropic.claude-code/resources/native-binary/claude",
    ext_root / "openai.chatgpt/bin/linux-x86_64/codex",
    ext_root / "openai.chatgpt/webview/index.html",
]:
    assert heavy.exists(), f"missing bundled runtime asset: {heavy}"
    assert Path(os.path.realpath(heavy)).exists(), f"broken symlink target: {heavy}"
PY

    # 2. 日本語言語パックマニフェスト・翻訳ファイル実在確認
    test -f "$appDir/out/ringo-languagepacks.json"
    ${python3}/bin/python3 - "$appDir" <<'PY'
import json, sys
from pathlib import Path
app = Path(sys.argv[1])
lp = json.loads((app / "out/ringo-languagepacks.json").read_text(encoding="utf-8"))
assert "ja" in lp, lp.keys()
vs_tr = Path(lp["ja"]["translations"]["vscode"])
assert vs_tr.is_file(), f"missing {vs_tr}"
main_impl = (app / "out/mainImpl.js").read_text(encoding="utf-8")
assert "ringo-languagepacks.json" in main_impl
cli_js = (app / "out/cli.js").read_text(encoding="utf-8")
assert "ringo-languagepacks.json" in cli_js
PY

    # 3. バンドル Electron Node で日本語 NLS メッセージ生成スモークテスト
    ELECTRON_RUN_AS_NODE=1 "$out/lib/vscode/codium" -e '
const fs = require("fs");
const path = require("path");
const appOut = process.argv[1];
const lp = JSON.parse(fs.readFileSync(path.join(appOut, "ringo-languagepacks.json"), "utf8"));
const keys = JSON.parse(fs.readFileSync(path.join(appOut, "nls.keys.json"), "utf8"));
const msgs = JSON.parse(fs.readFileSync(path.join(appOut, "nls.messages.json"), "utf8"));
const ja = JSON.parse(fs.readFileSync(lp.ja.translations.vscode, "utf8"));
const translated = [];
let idx = 0;
for (const [mod, klist] of keys) {
  const tr = ja.contents[mod];
  for (const k of klist) {
    translated.push((tr && tr[k]) || msgs[idx]);
    idx++;
  }
}
const joined = translated.join("\n");
if (!joined.includes("ファイル(&&F)") || !joined.includes("設定")) {
  throw new Error("Expected Japanese UI strings missing from generated NLS messages");
}
' "$appDir/out"

    # 4. .desktop の日本語エントリ配置確認 ([Desktop Entry] 内のみ、Action 節には置かない)
    ${python3}/bin/python3 - "$out/share/applications/codium.desktop" <<'PY'
from pathlib import Path
import sys

text = Path(sys.argv[1]).read_text(encoding="utf-8")
parts = text.split("[Desktop Action")
entry_section = parts[0]
assert "[Desktop Entry]" in entry_section, "missing [Desktop Entry]"
assert "GenericName[ja]=テキストエディター" in entry_section, "GenericName[ja] missing from [Desktop Entry]"
assert "Comment[ja]=Ringo テーマ連携・日本語対応コードエディター" in entry_section, "Comment[ja] missing from [Desktop Entry]"
for action_tail in parts[1:]:
    assert "GenericName[ja]=" not in action_tail, "GenericName[ja] leaked into [Desktop Action]"
    assert "Comment[ja]=" not in action_tail, "Comment[ja] leaked into [Desktop Action]"
PY

    # 5. CLI 起動確認
    "$out/bin/codium" --version | grep -q "${old.version}"
    runHook postInstallCheck
  '';

  passthru = (old.passthru or { }) // {
    bundledExtensions = [
      jaLangPack
      nixIdeExt
      jetbrainsProductIconTheme
      claudeCodeExt
      openaiChatgptExt
      googleAntigravityExt
    ];
  };

  meta = old.meta // {
    description = "VSCodium with Ringo theme sync, Japanese localization patch, and preinstalled AI/Nix extensions";
    # 同梱拡張 (anthropic.claude-code, openai.chatgpt, google.google-antigravity) が
    # プロプライエタリ／Unfree のため、バイナリキャッシュ誤配信防止として unfree を明示する。
    license = lib.licenses.unfree;
  };
})
