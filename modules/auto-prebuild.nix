# modules/auto-prebuild.nix — 週次の非破壊先行アップデート＆バイナリキャッシュ事前構築タイマー。
#
# SP モードの highMemoryTuning.autoPrebuildEnable が有効な開発機・ワークステーションでのみ稼働し、
# 本体 (/etc/nixos) の作業ツリーを一切変更せずに一時ツリーで nixpkgs/home-manager と独自パッケージ
# ロックを更新・ビルドして、/nix/store とキャッシュを事前に温めておく。
{ config, lib, pkgs, ringoInstall, ... }:

let
  sp = config.ringo.spMode;
  hiMem = sp.features.highMemoryTuning;
  hiCfg = sp.settings.highMemoryTuning;
  enabled = hiMem && hiCfg.autoPrebuildEnable;
  userName = ringoInstall.userName;

  prebuildScript = pkgs.writeShellApplication {
    name = "ringo-weekly-prebuild";
    runtimeInputs = [
      pkgs.coreutils
      pkgs.git
      pkgs.gnutar
      pkgs.gzip
      pkgs.jq
      config.nix.package
      pkgs.python3
      pkgs.gh
      pkgs.openssh
      pkgs.localPackages.package-update-rs
    ];
    text = ''
      set -euo pipefail

      repo_root="/etc/nixos"
      if [ ! -d "$repo_root/.git" ]; then
        echo "ringo-weekly-prebuild: $repo_root is not a git repository; skipping."
        exit 0
      fi

      state_dir="''${XDG_STATE_HOME:-$HOME/.local/state}/ringo/prebuild/latest"
      mkdir -p "$state_dir"

      workdir="$(mktemp -d /tmp/ringo-prebuild.XXXXXX)"
      cleanup() {
        rm -rf "$workdir"
      }
      trap cleanup EXIT

      git -C "$repo_root" archive HEAD | tar -x -C "$workdir"
      for f in sp-mode-overrides.json flatpak-apps.json ringo-install.json; do
        if [ -f "$repo_root/$f" ]; then
          cp -f "$repo_root/$f" "$workdir/$f"
        fi
      done
      git -C "$workdir" init -q
      git -C "$workdir" add -A

      # 0. 公開済みの最新キャッシュ済み Ringo カーネル定義があれば一時ツリーへ先行同期
      if [ -f "$workdir/pkgs/linux-ringo/update-kernel.py" ]; then
        python3 "$workdir/pkgs/linux-ringo/update-kernel.py" sync-local --root "$workdir" --no-git-ff \
          || echo "ringo-weekly-prebuild: kernel sync skipped (non-fatal)" >&2
        git -C "$workdir" add -A
      fi

      # 1. nixpkgs / home-manager のみ更新 (nixpkgs-kernel / crane は独立維持)
      nix flake update --flake "$workdir" nixpkgs home-manager

      # 2. 独自配布物の自動更新候補を更新
      package-update --root "$workdir" update --all || true
      package-update --root "$workdir" validate

      # 3. ビルドターゲット解決
      target="ringo"
      if nix eval --no-update-lock-file --raw "$workdir#nixosConfigurations.nixos.config.system.stateVersion" >/dev/null 2>&1; then
        target="nixos"
      elif [ -f "$workdir/sp-mode-overrides.json" ] && jq -e '.spModeEnabled == true' "$workdir/sp-mode-overrides.json" >/dev/null 2>&1; then
        target="ringo-sp"
      fi

      # 4. システム toplevel + 主要 checks の先行ビルド (/nix/store を温める)
      toplevel="$(nix build --no-link --print-out-paths --no-update-lock-file \
        "$workdir#nixosConfigurations.''${target}.config.system.build.toplevel")"

      nix build --no-link --no-update-lock-file \
        "$workdir#checks.x86_64-linux.ringo-bore-rs" \
        "$workdir#checks.x86_64-linux.ringo-contracts" \
        "$workdir#checks.x86_64-linux.package-maintenance"

      # 5. 開発機で公開スクリプト・署名鍵がある場合はキャッシュを先行公開
      key_file="''${RINGO_NIX_CACHE_KEY_FILE:-$HOME/.config/ringo/nix-cache-secret.key}"
      if [ -f "$repo_root/public-sync/publish-nix-cache.py" ] && [ -f "$key_file" ]; then
        python3 "$repo_root/public-sync/publish-nix-cache.py" \
          --src "$workdir" \
          --key-file "$key_file" \
          --max-jobs 4 \
          --cores 4 || echo "ringo-weekly-prebuild: cache publish failed (non-fatal)" >&2
      fi

      cp -f "$workdir/flake.lock" "$state_dir/flake.lock"
      cp -f "$workdir/pkgs/sources.json" "$state_dir/sources.json"
      printf '%s\n' "$toplevel" > "$state_dir/toplevel"
      git -C "$repo_root" rev-parse HEAD > "$state_dir/head_rev" 2>/dev/null || true
      date -Iseconds > "$state_dir/timestamp"
      date +%s > "$state_dir/timestamp_epoch"
      echo "ringo-weekly-prebuild complete: $toplevel"
    '';
  };
in
lib.mkIf enabled {
  systemd.services.ringo-weekly-prebuild = {
    description = "Ringo weekly non-destructive pre-update and binary cache warmup";
    wants = [ "network-online.target" ];
    after = [ "network-online.target" ];
    serviceConfig = {
      Type = "oneshot";
      User = userName;
      Nice = 15;
      IOSchedulingClass = "idle";
      ExecStart = lib.getExe prebuildScript;
    };
  };

  systemd.timers.ringo-weekly-prebuild = {
    description = "Run Ringo weekly pre-update and cache build every Sunday night";
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnCalendar = "Sun *-*-* 03:00:00";
      RandomizedDelaySec = "15m";
      Persistent = false;
    };
  };
}
