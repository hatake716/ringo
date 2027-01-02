{ crane ? null, kernelPkgs ? null, useGpuccKernel ? false, gpucc ? null }:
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
    inherit crane kernelPkgs useGpuccKernel gpucc;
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

  opencode-desktop =
    if prev ? opencode-desktop && prev.stdenv.hostPlatform.isLinux then
      prev.opencode-desktop.overrideAttrs (old: {
        postPatch = (old.postPatch or "") + ''
          if [ -d "crates/opencode-i18n/locales" ]; then
            ${prev.buildPackages.python3}/bin/python3 \
              ${../patches/opencode-desktop-apply-ja.py} \
              ${../patches/opencode-desktop-ja-fill.json}
          fi
          if [ -f "apps/desktop/src/shell/appearance/custom_themes.rs" ]; then
            ${prev.buildPackages.python3}/bin/python3 \
              ${../patches/opencode-desktop-ringo-theme.py}
          fi
        '';
        postInstall = (old.postInstall or "") + ''
          # Cargo 1.100+ では OUT_DIR が .../build/opencode-i18n/<hash>/out となるため、
          # opencode-i18n/build.rs の ancestors().nth(3)/i18n は release/build/i18n に出力される。
          if [ -d "crates/opencode-i18n/locales" ] && [ ! -d "$out/share/opencode-desktop/i18n" ]; then
            i18n_dir=""
            for candidate in \
              "target/${prev.stdenv.hostPlatform.rust.rustcTargetSpec}/release/i18n" \
              "target/${prev.stdenv.hostPlatform.rust.rustcTargetSpec}/release/build/i18n" \
              "target/${prev.stdenv.hostPlatform.rust.rustcTargetSpec}/release-tmp/i18n" \
              "target/${prev.stdenv.hostPlatform.rust.rustcTargetSpec}/release-tmp/build/i18n" \
              "target/release/i18n" \
              "target/release/build/i18n"
            do
              if [ -f "$candidate/ja.txt" ] && [ -f "$candidate/ja.spans" ]; then
                i18n_dir="$candidate"
                break
              fi
            done
            if [ -z "$i18n_dir" ]; then
              ja_txt="$(find target -type f -path '*/i18n/ja.txt' | head -n 1 || true)"
              if [ -n "$ja_txt" ] && [ -f "$(dirname "$ja_txt")/ja.spans" ]; then
                i18n_dir="$(dirname "$ja_txt")"
              fi
            fi
            if [ -z "$i18n_dir" ]; then
              echo "opencode-desktop postInstall: externalized i18n directory (ja.txt / ja.spans) not found" >&2
              find target -maxdepth 4 2>/dev/null >&2 || true
              exit 1
            fi
            mkdir -p "$out/share/opencode-desktop/i18n"
            for f in "$i18n_dir"/*.txt "$i18n_dir"/*.spans; do
              [ -f "$f" ] || continue
              base="$(basename "$f")"
              case "$base" in
                en.txt|en.spans) continue ;;
              esac
              cp "$f" "$out/share/opencode-desktop/i18n/$base"
            done
            chmod 0644 "$out/share/opencode-desktop/i18n/"*
            test -f "$out/share/opencode-desktop/i18n/ja.txt"
            test -f "$out/share/opencode-desktop/i18n/ja.spans"
          fi
          if [ -e "$out/bin/.opencode-desktop-wrapped" ] && [ ! -e "$out/share/.opencode-desktop-wrapped" ]; then
            ln -s opencode-desktop "$out/share/.opencode-desktop-wrapped"
          fi
        '';
      })
    else
      prev.opencode-desktop;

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
