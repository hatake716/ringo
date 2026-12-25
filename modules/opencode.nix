# opencode（CLI/TUI・デスクトップアプリ）の導入。
# 適用手順は docs/opencode-migration/P4-nix.md。
#
# 設定ファイル（~/.config/opencode/opencode.jsonc）とプラグインは Nix では管理しない。
# `opencode-render-config`（`pkgs/strata-rs.nix`）と `docs/opencode-migration/files/tools/install-plugins.sh` が配置する。
# opencode が自身で設定を書き換えること、MCP の環境変数（秘密）を Nix ストアに入れられないことが理由。
{ config, pkgs, lib, ... }:

let
  sp = config.ringo.spMode;
  displayGpuPci = sp.settings.amdDualGpu.displayGpuPci;
  pinDisplayGpu = sp.features.amdDualGpu && sp.settings.amdDualGpu.dualGpuEnable && displayGpuPci != "";
  displayNode = "/dev/dri/by-path/pci-${displayGpuPci}-render";
  displayDriPrime = "pci-${builtins.replaceStrings [ ":" "." ] [ "_" "_" ] displayGpuPci}";
  # sudo 実行時にパスワードと承認を求める GUI ポップアップ（zenity --password）。
  # OpenCode のラッパー由来で混入する LD_LIBRARY_PATH や GTK 変数を外してから起動する。
  opencodeAskpass = pkgs.runCommand "opencode-askpass" {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    meta.mainProgram = "opencode-askpass";
  } ''
    mkdir -p "$out/bin"
    makeWrapper ${pkgs.localPackages.strata-rs}/bin/opencode-askpass "$out/bin/opencode-askpass" \
      --set-default OPENCODE_ZENITY_BIN "${pkgs.zenity}/bin/zenity"
  '';
  strataCheck = pkgs.runCommand "strata-check" {
    nativeBuildInputs = [ pkgs.makeWrapper ];
    meta.mainProgram = "strata-check";
  } ''
    mkdir -p "$out/bin"
    makeWrapper ${pkgs.localPackages.strata-rs}/bin/strata-check "$out/bin/strata-check"
  '';

  # Strata の MCP 設定には command = "node" がある。Strata 本体は起動時に
  # Node.js を PATH に追加するため、OpenCode にも同じ実行環境を用意する。
  # あわせて SUDO_ASKPASS の既定値を opencode-askpass に向ける。
  # MCP の認証情報やユーザー設定は、このラッパーや Nix ストアへ取り込まない。
  opencode = pkgs.symlinkJoin {
    name = "opencode-strata-${pkgs.opencode.version}";
    paths = [ pkgs.opencode ];
    nativeBuildInputs = [ pkgs.makeWrapper ];
    postBuild = ''
      rm "$out/bin/opencode"
      makeWrapper ${pkgs.opencode}/bin/opencode "$out/bin/opencode" \
        --prefix PATH : ${lib.makeBinPath [ pkgs.nodejs pkgs.zenity opencodeAskpass ]} \
        --set-default SUDO_ASKPASS "${opencodeAskpass}/bin/opencode-askpass"
    '';
    meta = pkgs.opencode.meta;
  };
  # デュアル GPU 環境で Windows へ渡す ASRock 側の render node に FD が残らないよう、
  # 起動時に表示用 GPU (displayGpuPci) へ固定する。
  # - ネイティブ Rust/Rune 版 (2.6.7+, share/opencode/opencode-cli): Mesa Vulkan/EGL 向けに
  #   DRI_PRIME と MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE=1 を設定する。
  # - 旧 Electron 版 (opt/opencode-desktop/resources/opencode-cli): --render-node-override を付与する。
  # また旧世代のステージング済み opencode-cli が GC 後に壊れたストア参照を残さないよう、
  # 現行の同梱 CLI と一致しないバイナリを起動前に掃除する。
  opencodeDesktop = pkgs.symlinkJoin {
    name = "opencode-desktop-strata-${pkgs.opencode-desktop.version}";
    paths = [ pkgs.opencode-desktop ];
    nativeBuildInputs = [ pkgs.makeWrapper ];
    postBuild = ''
      rm "$out/bin/opencode-desktop"
      if [ -x "${pkgs.opencode-desktop}/share/opencode/opencode-cli" ]; then
        makeWrapper ${pkgs.opencode-desktop}/bin/opencode-desktop "$out/bin/opencode-desktop" \
          --run '
            bundled_cli="${pkgs.opencode-desktop}/share/opencode/opencode-cli"
            for cli_root in "''${XDG_CONFIG_HOME:-$HOME/.config}/ai.opencode.desktop/cli" "''${XDG_DATA_HOME:-$HOME/.local/share}/ai.opencode.desktop/cli"; do
              if [ -d "$cli_root" ]; then
                for staged in "$cli_root"/*/opencode-cli; do
                  if [ -e "$staged" ] || [ -L "$staged" ]; then
                    if ! ${pkgs.diffutils}/bin/cmp -s "$staged" "$bundled_cli"; then
                      ${pkgs.coreutils}/bin/rm -f "$staged"
                    fi
                  fi
                done
              fi
            done
          '${lib.optionalString pinDisplayGpu '' \
          --run '
            if [ -c "${displayNode}" ]; then
              export DRI_PRIME="${displayDriPrime}"
              export MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE=1
            fi
          ' ''}
      elif [ -x "${pkgs.opencode-desktop}/opt/opencode-desktop/resources/opencode-cli" ]; then
        makeWrapper ${pkgs.opencode-desktop}/bin/opencode-desktop "$out/bin/opencode-desktop" \
          --run '
            bundled_cli="${pkgs.opencode-desktop}/opt/opencode-desktop/resources/opencode-cli"
            cli_root="''${XDG_CONFIG_HOME:-$HOME/.config}/ai.opencode.desktop/cli"
            if [ -d "$cli_root" ]; then
              for staged in "$cli_root"/*/opencode-cli; do
                if [ -e "$staged" ] || [ -L "$staged" ]; then
                  if ! ${pkgs.diffutils}/bin/cmp -s "$staged" "$bundled_cli"; then
                    ${pkgs.coreutils}/bin/rm -f "$staged"
                  fi
                fi
              done
            fi
          '${lib.optionalString pinDisplayGpu '' \
          --run '
            if [ -c "${displayNode}" ]; then
              set -- "--render-node-override=${displayNode}" "$@"
            fi
          ' ''}
      else
        echo "opencode-desktop bundled CLI not found in ${pkgs.opencode-desktop}" >&2
        exit 1
      fi
    '';
    meta = pkgs.opencode-desktop.meta;
  };
in
lib.mkIf (sp.features.strataAi && sp.settings.strataAi.opencodeEnable) {
  # opencode 2.2.5 の node_modules は宣言された outputHash と実体のハッシュが合わず、
  # そのままではビルドが失敗する。版・アーキテクチャ・旧ハッシュがすべて一致するときだけ
  # 正しいハッシュへ差し替えるので、upstream が修正すれば条件が外れて自動的に無効化する。
  # opencode-desktop は opencode を callPackage で受け取り node_modules を継承するため、
  # この 1 箇所の補正で CLI とデスクトップ版の両方が直る。
  nixpkgs.overlays = [
    (
      _final: prev: {
        opencode =
          if
            prev.stdenv.hostPlatform.system == "x86_64-linux"
            && prev.opencode.version == "2.2.5"
            && prev.opencode.node_modules.outputHash == "sha256-xfOVcw1+waLVNhFDwzOtzxrUSQEogvn88YomydOlhwc="
          then
            prev.opencode.overrideAttrs (
              old: {
                node_modules = old.node_modules.overrideAttrs (_: {
                  outputHash = "sha256-prx9dX7kUvs/E3zopkaPk5LXh3xJAy5sZeum/W8L7cA=";
                });
              }
            )
          else
            prev.opencode;
      }
    )
  ];

  # nixpkgs の版は flake.lock の nixpkgs で決まる（移行の検証は 2.2.1）。
  # 版を上げるときは、先に docs/opencode-migration/files/tools/acceptance-mock.sh を新しい版で通す。
  # デスクトップ版は同梱CLIを起動し、その前にログインシェルからPATHを
  # 読み直す。MCPのnodeやsudo認証ポップアップ用のzenityはシステムPATHにも用意する。
  environment.systemPackages = [
    opencode
    opencodeAskpass
    pkgs.localPackages.strata.opencodeRenderConfig
    strataCheck
    pkgs.localPackages.mcp-nixos-rs
    opencodeDesktop
    pkgs.nodejs
    pkgs.zenity
  ];
}
