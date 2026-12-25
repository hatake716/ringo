#!/usr/bin/env bash
# システムをまとめて更新する。
#
#   1. nixpkgs と home-manager を最新へ (flake.lock の更新)
#   2. user / system の Flatpak アプリを各配置先で最新へ (一覧は modules/flatpak.nix)
#   3. ビルドが通るか確認
#
# 反映 (switch) は行わない。ビルドの成否と変更内容を見てから、自分で
#   sudo nixos-rebuild switch --flake /etc/nixos#nixos
# を実行すること。
# Flatpak は step2 で即時反映されるが、NixOS と Home Manager の設定は
# switch 後に反映される。
#
# 独自パッケージは ./update.sh packages <list|check|update|build|validate>。
# 日常の更新手順と追加方法は pkgs/README.md を参照。
set -euo pipefail

cd "$(dirname "$0")"

run_package_update() {
  local bin="${PACKAGE_UPDATE_BIN:-}"
  if [[ -z "$bin" ]]; then
    # Use this checkout's engine even when a different system generation is active.
    local out
    out=$(nix build --no-link --print-out-paths --no-update-lock-file .#package-update-rs)
    bin="$out/bin/package-update"
  fi
  "$bin" --root "$(pwd)" "$@"
}

# 個別操作では OS/Flatpak の更新やシステム全体のビルドへ進まない。
case "${1:-system}" in
  packages)
    shift
    run_package_update "$@"
    exit $?
    ;;
  publish-cache)
    shift
    if [[ ! -f public-sync/publish-nix-cache.py ]]; then
      echo "publish-cache は開発元リポジトリ専用です。" >&2
      exit 1
    fi
    exec python3 public-sync/publish-nix-cache.py "$@"
    ;;
  update-kernel)
    shift
    if [[ $# -ne 0 ]]; then
      echo "update-kernel は引数を取りません。" >&2
      exit 2
    fi
    echo "== カーネル専用 nixpkgs-kernel 入力を更新 =="
    nix flake update nixpkgs-kernel
    echo "== linux-ringo & v4l2loopback-ringo ビルド確認 =="
    nix build --no-link --no-update-lock-file \
      .#packages.x86_64-linux.linux-ringo^* \
      .#packages.x86_64-linux.v4l2loopback-ringo
    exit 0
    ;;
  -h|--help|help)
    cat <<'EOF'
使い方:
  ./update.sh                           Ringo 独自パッケージ同期・OS/HM・Flatpak 更新と全体ビルド
  ./update.sh system                    同上 (switch は別途実行)
  ./update.sh update-kernel             カーネル用 nixpkgs-kernel を更新し linux-ringo をビルド確認
  ./update.sh packages sync-ringo       GitHub (hatake716/ringo) から Ringo 独自パッケージ群を同期
  ./update.sh packages list             独自パッケージと更新方法の一覧
  ./update.sh packages check            自動更新対象の候補を並列確認
  ./update.sh packages update NAME...   指定した配布物の版とハッシュを更新
  ./update.sh packages build NAME...    指定したパッケージだけをビルド
  ./update.sh packages validate         台帳・ロック情報の整合性を確認
  ./update.sh publish-cache             (開発元専用) 独自パッケージの Nix キャッシュを署名して GitHub Releases へ公開
詳細: pkgs/README.md
EOF
    exit 0
    ;;
  system)
    if [[ $# -gt 0 ]]; then shift; fi
    if [[ $# -ne 0 ]]; then
      echo "system は引数を取りません。./update.sh --help を参照してください。" >&2
      exit 2
    fi
    ;;
  *)
    echo "不明な操作: $1。./update.sh --help を参照してください。" >&2
    exit 2
    ;;
esac

# Ringo デスクトップ基盤 (desktop/ringo/core/) は nixpkgs から切り離して固定している。

is_thin_client=0
if [[ ! -f public-sync/sync.py ]] && grep -q 'ringo\.lib\.mkHost' flake.nix 2>/dev/null; then
  is_thin_client=1
fi

# flake.lock のバックアップを作成
backup_lock=$(mktemp /tmp/flake.lock.backup.XXXXXX)
cp flake.lock "$backup_lock"
echo "  バックアップ作成: $backup_lock"

# 失敗時にバックアップを保持し、復元手順を表示する EXIT ハンドラ
cleanup_backup() {
  local exit_code=$?
  if [[ $exit_code -ne 0 ]]; then
    echo "エラーが発生しました (exit code: $exit_code)。" >&2
    echo "バックアップは保持されています: $backup_lock" >&2
    echo "復元するには: cp '$backup_lock' flake.lock" >&2
  else
    # 成功時はバックアップを削除
    rm -f "$backup_lock"
  fi
  exit $exit_code
}
trap cleanup_backup EXIT

if [[ "$is_thin_client" -eq 1 ]]; then
  echo "== 1/4  上流 Ringo (inputs.ringo) を更新 =="
  if ! nix flake update ringo; then
    echo "エラー: nix flake update ringo が失敗しました。" >&2
    exit 1
  fi
  echo
  echo "== 2/4  nixpkgs と home-manager を更新 =="
  echo "  薄いホスト構成 (inputs.ringo) のため、検証済み Ringo ロックに追従してスキップします。"
else
  echo "== 1/4  GitHub (hatake716/ringo) から Ringo 独自パッケージを同期 =="
  run_package_update sync-ringo

  echo
  echo "== 2/4  nixpkgs と home-manager を更新 =="

  # nixpkgs と home-manager を更新 (Ringo クライアント機ではバイナリキャッシュ維持のため既定でスキップ)
  if [[ ! -f public-sync/sync.py && "${UPDATE_NIXPKGS_LATEST:-0}" != "1" ]]; then
    echo "  上流 Ringo (hatake716/ringo) の flake.lock に追従済みのため、バイナリキャッシュ活用のため nix flake update をスキップします。"
    echo "  最新の nixpkgs / home-manager を直接更新したい場合は UPDATE_NIXPKGS_LATEST=1 ./update.sh を実行してください。"
  elif ! nix flake update nixpkgs home-manager; then
    echo "エラー: nix flake update が失敗しました。" >&2
    echo "バックアップを復元するには: cp '$backup_lock' flake.lock" >&2
    exit 1
  fi
fi

echo
echo "== 3/4  Flatpak アプリを更新 =="
# Home Manager と NixOS の管理サービスをそれぞれ実行する。毎日の
# タイマーと同じ実体が、配備済みの宣言に沿って各 scope を同期する。
# list-unit-files は対象が無くても成功しうるため、LoadState を確認する。
update_flatpak_scope() {
  local scope=$1 load_state installed_apps
  local -a manager_args=()
  if [[ "$scope" == user ]]; then manager_args=(--user); fi

  load_state=$(systemctl "${manager_args[@]}" show \
    --property=LoadState --value flatpak-managed-install-timer.service 2>/dev/null || true)
  if [[ "$load_state" == loaded ]]; then
    echo "  $scope: 宣言管理サービスを実行"
    # system scope の権限確認は systemctl / polkit に任せる。
    systemctl "${manager_args[@]}" start flatpak-managed-install-timer.service
    echo "  $scope: 完了 (journalctl ${manager_args[*]} -u flatpak-managed-install-timer)"
  else
    # switch 前などで管理サービスが未配備なら、既存アプリだけを更新する。
    # scope 間の移動や、新しい宣言のインストール・削除は行わない。
    installed_apps=$(flatpak list "--$scope" --app --columns=application)
    if [[ -n "$installed_apps" ]]; then
      echo "  $scope: 管理サービスが未配備のため、既存アプリを更新"
      flatpak update "--$scope" --noninteractive
    else
      echo "  $scope: 管理サービス・インストール済みアプリなし"
    fi
  fi
}

update_flatpak_scope user
update_flatpak_scope system

resolve_flake_target() {
  if nix eval --no-update-lock-file --raw .#nixosConfigurations.nixos.config.system.stateVersion >/dev/null 2>&1; then
    printf '%s\n' "nixos"
    return 0
  fi
  local cfg=""
  if [[ -f sp-mode-overrides.json ]]; then
    cfg="sp-mode-overrides.json"
  elif [[ -f /etc/ringo/sp-mode-active.json ]]; then
    cfg="/etc/ringo/sp-mode-active.json"
  fi
  if [[ -n "$cfg" ]] && grep -Eq '"spModeEnabled"[[:space:]]*:[[:space:]]*true' "$cfg"; then
    printf '%s\n' "ringo-sp"
  else
    printf '%s\n' "ringo"
  fi
}

flake_target=$(resolve_flake_target)

echo
echo "== 4/4  ビルド確認 (#$flake_target) =="
# --no-link: result シンボリックリンクを作らない (git の作業ツリーを汚さない)
if nix build --no-link --no-update-lock-file ".#nixosConfigurations.${flake_target}.config.system.build.toplevel"; then
  echo "  ビルド成功"
else
  echo "ビルドに失敗した。flake.lock を元に戻すには:" >&2
  echo "  cp '$backup_lock' flake.lock" >&2
  exit 1
fi

if [[ "${AUTO_PUBLISH_CACHE:-0}" == "1" && -f public-sync/publish-nix-cache.py ]]; then
  echo
  echo "== AUTO_PUBLISH_CACHE=1: Ringo バイナリキャッシュを自動公開 =="
  python3 public-sync/publish-nix-cache.py
fi

echo
echo "== 変更内容 =="
if cmp -s "$backup_lock" flake.lock; then
  echo "  flake.lock に変更なし (既に最新)"
elif [[ "$is_thin_client" -eq 1 ]]; then
  echo "  flake.lock (inputs.ringo / nixpkgs) が更新されました。"
else
  run_package_update flake-diff "$backup_lock" flake.lock
fi

echo
echo "Ringo デスクトップ基盤は desktop/ringo/core/ に固定されているため、nixpkgs の GNOME 更新の影響は受けません。"

echo "問題なければ次を実行して反映する:"
echo "  sudo nixos-rebuild switch --flake /etc/nixos#${flake_target}"
echo
echo "反映後、変更をコミットしておくこと:"
echo "  git -C $(pwd) add flake.lock && git -C $(pwd) commit -m 'nixpkgs, home-manager と Flatpak を更新'"
