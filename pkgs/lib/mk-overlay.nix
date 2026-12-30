{ crane ? null, kernelPkgs ? null }:
final: prev:
let
  # nixpkgs (cdaea047fcab) で clangStdenv が Clang 23 へ上がったことにより、
  # hardware.enableAllFirmware -> facetimehd-calibration -> unrar-wrapper -> unar
  # 経由で参照される gnustep-base 1.29.0 のビルドが 2 箇所で失敗する:
  #   1. configure の config.constant-string-class.m が -Wincompatible-pointer-types で失敗
  #   2. Headers/Foundation/NSBackgroundActivityScheduler.h が ivar に BLOCK_SCOPE (__block) を付与
  # 上流 nixpkgs が gnustep-base を更新・修正したら自動無効化されるよう版でガードする。
  # 注意: オーバーレイのトップレベル属性名に `// optionalAttrs` を使うと
  # fixpoint 解決前に `prev.clangStdenv` が評価され無限再帰するため、値側で遅延評価する。
  needsGnustepBaseClangFix =
    prev ? gnustep-base
    && prev ? clangStdenv
    && prev.lib.versionAtLeast (prev.clangStdenv.cc.version or "0") "22"
    && prev.lib.versionOlder (prev.gnustep-base.version or "999") "1.30.0";
in
{
  localPackages = import ../default.nix {
    pkgs = final;
    upstreamPkgs = prev;
    inherit crane kernelPkgs;
  };

  gnustep-base =
    if needsGnustepBaseClangFix then
      prev.gnustep-base.overrideAttrs (old: {
        postPatch = (old.postPatch or "") + ''
          if grep -q 'BLOCK_SCOPE GSScheduledBlock _block;' Headers/Foundation/NSBackgroundActivityScheduler.h; then
            substituteInPlace Headers/Foundation/NSBackgroundActivityScheduler.h \
              --replace-fail "BLOCK_SCOPE GSScheduledBlock _block;" "GSScheduledBlock _block;"
          fi
        '';
        env = (old.env or { }) // {
          NIX_CFLAGS_COMPILE = prev.lib.concatStringsSep " " (
            prev.lib.filter (s: s != "") [
              (old.env.NIX_CFLAGS_COMPILE or "")
              "-Wno-error=incompatible-pointer-types"
            ]
          );
        };
      })
    else
      prev.gnustep-base;

  # nixpkgs (cdaea047fcab) で python3Packages.flit-core が 4.2.0 へ上がった一方、
  # hardware.logitech.wireless -> solaar -> hid-parser 0.1.0 は pyproject.toml で
  # flit_core <4 を要求するためビルドが失敗する。flit-core_3 へ差し替えて版でガードする。
  pythonPackagesExtensions = (prev.pythonPackagesExtensions or [ ]) ++ [
    (pyFinal: pyPrev: {
      hid-parser =
        let
          needsFlitCore3 =
            pyPrev ? hid-parser
            && pyPrev ? flit-core
            && pyPrev ? flit-core_3
            && prev.lib.versionAtLeast (pyPrev.flit-core.version or "0") "4"
            && prev.lib.versionOlder (pyPrev.hid-parser.version or "999") "0.2.0";
        in
        if needsFlitCore3 then
          pyPrev.hid-parser.override { flit-core = pyFinal.flit-core_3; }
        else
          pyPrev.hid-parser;
    })
  ];

  # nixpkgs (cdaea047fcab) の python314.doc は sphinxHook (sphinxRoot = "Doc") を
  # ソースルートから実行するため、Doc/conf.py の相対パス tools/static/search_scorer.js が
  # 解決できず Sphinx 9.2.0 で失敗する。python314 本体の drvPath は変えずに passthru.doc
  # のみを補正して再ビルドを回避する。
  python314 =
    if prev ? python314 && prev.python314 ? doc then
      prev.python314 // {
        doc = prev.python314.doc.overrideAttrs (old: {
          postPatch = (old.postPatch or "") + ''
            if grep -q 'html_search_scorer = "tools/static/search_scorer.js"' Doc/conf.py; then
              substituteInPlace Doc/conf.py \
                --replace-fail 'html_search_scorer = "tools/static/search_scorer.js"' \
                               'html_search_scorer = "Doc/tools/static/search_scorer.js"'
            fi
          '';
        });
      }
    else
      prev.python314;

  # Ringo デスクトップと OpenCode 向けの共通オーバーレイをここへ集約し、
  # standalonePkgs (flake.nix packages) と NixOS 構成の drvPath 一致を保つ。
  whitesur-icon-theme =
    if prev ? whitesur-icon-theme then
      prev.whitesur-icon-theme.override {
        boldPanelIcons = true;
      }
    else
      prev.whitesur-icon-theme;

  librepods =
    if prev ? librepods then
      prev.librepods.overrideAttrs (old: {
        postPatch = (old.postPatch or "") + ''
          cp ${../../desktop/ringo/themes/librepods.svg} assets/librepods.svg
          ${prev.buildPackages.librsvg}/bin/rsvg-convert -w 512 -h 512 \
            -o assets/airpods.png assets/librepods.svg
        '';
      })
    else
      prev.librepods;

  opencode =
    if
      prev ? opencode
      && prev.stdenv.hostPlatform.system == "x86_64-linux"
      && prev.opencode.version == "2.2.5"
      && prev.opencode.node_modules.outputHash == "sha256-xfOVcw1+waLVNhFDwzOtzxrUSQEogvn88YomydOlhwc="
    then
      prev.opencode.overrideAttrs (old: {
        node_modules = old.node_modules.overrideAttrs (_: {
          outputHash = "sha256-prx9dX7kUvs/E3zopkaPk5LXh3xJAy5sZeum/W8L7cA=";
        });
      })
    else
      prev.opencode;

  gamemode =
    if prev ? gamemode then
      final.localPackages.gamemode-ringo
    else
      prev.gamemode;

  antigravity-cli =
    if prev ? antigravity-cli then
      final.localPackages.antigravity-cli
    else
      prev.antigravity-cli;

  antigravity-hub =
    if prev ? antigravity-hub then
      final.localPackages.antigravity-hub
    else
      prev.antigravity-hub;

  chatgpt =
    if prev ? chatgpt then
      final.localPackages.chatgpt
    else
      prev.chatgpt;

  claude-code =
    if prev ? claude-code then
      final.localPackages.claude-code
    else
      prev.claude-code;

  codex =
    if prev ? codex then
      final.localPackages.codex
    else
      prev.codex;
}
