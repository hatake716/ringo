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

    # 3. 初期プラグイン 5 本 (実ディレクトリ + 内部ファイルシンボリックリンク配置)
    link_ext() {
      local src="$1"
      local dst="$2"
      test -d "$src"
      rm -rf "$dst"
      mkdir -p "$dst"
      cp -as "$src/." "$dst/"
    }

    link_ext "${nixIdeExt}/share/vscode/extensions/${nixIdeExt.vscodeExtUniqueId}" "$extDir/jnoortheen.nix-ide"
    link_ext "${jetbrainsProductIconTheme}/share/vscode/extensions/fogio.jetbrains-product-icon-theme" "$extDir/fogio.jetbrains-product-icon-theme"
    link_ext "${claudeCodeExt}/share/vscode/extensions/${claudeCodeExt.vscodeExtUniqueId}" "$extDir/anthropic.claude-code"
    link_ext "${openaiChatgptExt}/share/vscode/extensions/openai.chatgpt" "$extDir/openai.chatgpt"
    link_ext "${googleAntigravityExt}/share/vscode/extensions/google.google-antigravity" "$extDir/google.google-antigravity"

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

    # 1. 全 7 拡張が実ディレクトリとして存在し package.json を読むことができる
    for ext in \
      theme-ringo \
      ms-ceintl.vscode-language-pack-ja \
      jnoortheen.nix-ide \
      fogio.jetbrains-product-icon-theme \
      anthropic.claude-code \
      openai.chatgpt \
      google.google-antigravity
    do
      test -d "$extDir/$ext"
      test ! -L "$extDir/$ext"
      test -f "$extDir/$ext/package.json"
    done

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
