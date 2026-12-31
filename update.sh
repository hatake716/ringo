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
    local cache_dir="${XDG_CACHE_HOME:-$HOME/.cache}/ringo"
    local cache_file="$cache_dir/package-update-bin.cache"
    local src_hash=""
    if command -v sha256sum >/dev/null 2>&1; then
      src_hash=$({
        for f in \
          pkgs/package-update-rs.nix \
          pkgs/rnix.nix \
          flake.lock \
          pkgs/lib/crane-helpers.nix \
          pkgs/lib/gtk-workspaces.nix \
          apps/Cargo.lock \
          apps/Cargo.toml
        do
          if [[ -f "$f" ]]; then
            sha256sum "$f"
          fi
        done
        if [[ -d apps/package-update-rs ]]; then
          find apps/package-update-rs -path '*/target' -prune -o -type f -print0 \
            | LC_ALL=C sort -z | xargs -0 -r sha256sum
        fi
      } | sha256sum | awk '{print $1}')
    fi
    if [[ -n "$src_hash" && -r "$cache_file" ]]; then
      local cached_hash="" cached_bin=""
      IFS=$'\t' read -r cached_hash cached_bin < "$cache_file" || true
      if [[ "$cached_hash" == "$src_hash" && -n "$cached_bin" && -x "$cached_bin" ]]; then
        bin="$cached_bin"
      fi
    fi
    if [[ -z "$bin" ]]; then
      # Use this checkout's engine even when a different system generation is active.
      local out
      out=$(nix build --no-link --print-out-paths --no-update-lock-file .#package-update-rs)
      bin="$out/bin/package-update"
      if [[ -n "$src_hash" ]]; then
        mkdir -p "$cache_dir"
        printf '%s\t%s\n' "$src_hash" "$bin" > "$cache_file.tmp.$$" && mv -f "$cache_file.tmp.$$" "$cache_file"
      fi
    fi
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
  ai)
    shift
    if [[ "${1:-}" == "--check" ]]; then
      shift
      if [[ $# -ne 0 ]]; then
        echo "ai --check は追加引数を取りません。" >&2
        exit 2
      fi
      run_package_update check
    elif [[ $# -eq 0 ]]; then
      run_package_update update --all --build
    else
      echo "使い方: ./update.sh ai [--check]" >&2
      exit 2
    fi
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
    kernel_check_only=0
    kernel_version=""
    kernel_track=""
    kernel_update_nixpkgs=0
    kernel_publish=0
    kernel_cpu=0
    while [[ $# -gt 0 ]]; do
      case "$1" in
        --check)
          kernel_check_only=1
          shift
          ;;
        --version)
          if [[ $# -lt 2 ]]; then
            echo "update-kernel: --version にはバージョン引数が必要です。" >&2
            exit 2
          fi
          kernel_version="$2"
          shift 2
          ;;
        --track)
          if [[ $# -lt 2 ]]; then
            echo "update-kernel: --track には latest または branch が必要です。" >&2
            exit 2
          fi
          kernel_track="$2"
          shift 2
          ;;
        --update-nixpkgs-kernel)
          kernel_update_nixpkgs=1
          shift
          ;;
        --publish)
          kernel_publish=1
          shift
          ;;
        --cpu)
          kernel_cpu=1
          shift
          ;;
        -h|--help)
          cat <<'EOF'
使い方: ./update.sh update-kernel [オプション]
  --check                  kernel.org の最新安定版とキャッシュ状況を確認（変更なし）
  --version X.Y[.Z]        指定バージョンを pkgs/linux-ringo/source.json へ適用してビルド
  --track latest|branch    追従トラック指定（既定: source.json の設定）
  --update-nixpkgs-kernel  nixpkgs-kernel 入力も更新
  --cpu                    ホスト規定の gpucc ではなく標準 CPU (GCC) カーネルを明示ビルド
  --publish                (開発元専用) ビルド検証後に nix-cache 署名公開・コミット＆push
EOF
          exit 0
          ;;
        *)
          echo "update-kernel: 不明なオプション: $1" >&2
          exit 2
          ;;
      esac
    done

    kernel_tool="pkgs/linux-ringo/update-kernel.py"
    if [[ "$kernel_check_only" -eq 1 ]]; then
      check_args=(check --root "$(pwd)" --resolve-hash)
      if [[ -n "$kernel_track" ]]; then check_args+=(--track "$kernel_track"); fi
      if [[ -n "$kernel_version" ]]; then check_args+=(--version "$kernel_version"); fi
      python3 "$kernel_tool" "${check_args[@]}"
      python3 "$kernel_tool" check-cache --root "$(pwd)" || true
      exit 0
    fi

    if [[ "$kernel_update_nixpkgs" -eq 1 ]]; then
      echo "== カーネル専用 nixpkgs-kernel 入力を更新 =="
      nix flake update nixpkgs-kernel
    fi

    if [[ -n "$kernel_version" ]]; then
      apply_args=(apply --root "$(pwd)" --version "$kernel_version")
      if [[ -n "$kernel_track" ]]; then apply_args+=(--track "$kernel_track"); fi
      python3 "$kernel_tool" "${apply_args[@]}"
    elif [[ "$kernel_update_nixpkgs" -eq 0 ]]; then
      cand_json=$(python3 "$kernel_tool" check --root "$(pwd)" --json ${kernel_track:+--track "$kernel_track"})
      has_update=$(printf '%s' "$cand_json" | python3 -c 'import json,sys; print("1" if json.load(sys.stdin)["updateAvailable"] else "0")')
      if [[ "$has_update" == "1" ]]; then
        cand_ver=$(printf '%s' "$cand_json" | python3 -c 'import json,sys; print(json.load(sys.stdin)["candidate"]["version"])')
        cand_url=$(printf '%s' "$cand_json" | python3 -c 'import json,sys; print(json.load(sys.stdin)["candidate"]["url"])')
        cand_moniker=$(printf '%s' "$cand_json" | python3 -c 'import json,sys; print(json.load(sys.stdin)["candidate"]["moniker"])')
        cand_released=$(printf '%s' "$cand_json" | python3 -c 'import json,sys; print(json.load(sys.stdin)["candidate"].get("released",""))')
        apply_args=(apply --root "$(pwd)" --version "$cand_ver" --url "$cand_url" --moniker "$cand_moniker" --released "$cand_released")
        if [[ -n "$kernel_track" ]]; then apply_args+=(--track "$kernel_track"); fi
        python3 "$kernel_tool" "${apply_args[@]}"
      else
        echo "== カーネルソースは既に最新です =="
      fi
    fi

    echo "== linux-ringo & v4l2loopback-ringo ビルド確認 =="
    build_args=(build --root "$(pwd)")
    if [[ "$kernel_cpu" -eq 1 ]]; then
      build_args+=(--cpu)
    fi
    if [[ "$kernel_publish" -eq 1 ]]; then
      build_args+=(--run-checks)
    fi
    python3 "$kernel_tool" "${build_args[@]}"

    if [[ "$kernel_publish" -eq 1 ]]; then
      if [[ ! -f public-sync/publish-nix-cache.py ]]; then
        echo "--publish は開発元リポジトリ専用です。" >&2
        exit 1
      fi
      echo "== linux-ringo & v4l2loopback-ringo を nix-cache へ署名公開 =="
      python3 public-sync/publish-nix-cache.py --packages "linux-ringo,v4l2loopback-ringo" --partial --no-auto-prune
      kernel_label=$(python3 -c 'import json; d=json.load(open("pkgs/linux-ringo/source.json")); print(d["version"]+d["localVersion"])')
      git add pkgs/linux-ringo/source.json
      if [[ "$kernel_update_nixpkgs" -eq 1 ]]; then git add flake.lock; fi
      if ! git diff --cached --quiet; then
        git commit -m "chore(kernel): bump linux-ringo to ${kernel_label}"
        git push origin master
      fi
    fi
    exit 0
    ;;
  build-kernel-gpucc)
    shift
    exec python3 "$(pwd)/pkgs/linux-ringo/build-gpucc.py" "$@"
    ;;
  -h|--help|help)
    cat <<'EOF'
使い方:
  ./update.sh                           Ringo 独自パッケージ/カーネル同期・OS/HM・Flatpak 更新と全体ビルド
  ./update.sh system                    同上 (switch は別途実行)
  ./update.sh update-kernel [opts]      linux-ringo 最新版確認/適用/ビルド確認 (--check/--version/--track/--update-nixpkgs-kernel/--publish)
  ./update.sh build-kernel-gpucc [opts] Ringo 7.4v4-gpucc カーネルを gpucc で一括ビルド＆QEMU 検証 (--phase all|--clean|--only-failed)
  ./update.sh ai [--check]              AI アプリ 6 本の最新版確認 / 一括更新＆ビルド確認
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

  if [[ -f public-sync/sync.py && -f pkgs/linux-ringo/update-kernel.py && "${SKIP_KERNEL_SYNC:-0}" != "1" ]]; then
    echo
    echo "== Ringo v4 カーネル更新を同期 (キャッシュ済みのみ) =="
    python3 pkgs/linux-ringo/update-kernel.py sync-local --root "$(pwd)" \
      || echo "  ⚠ カーネル同期に失敗したため現行カーネル構成で続行します。" >&2
  fi

  echo
  echo "== 2/4  nixpkgs と home-manager を更新 =="

  # nixpkgs と home-manager を更新 (Ringo クライアント機ではバイナリキャッシュ維持のため既定でスキップ)
  if [[ ! -f public-sync/sync.py && "${UPDATE_NIXPKGS_LATEST:-0}" != "1" ]]; then
    echo "  上流 Ringo (hatake716/ringo) の flake.lock に追従済みのため、バイナリキャッシュ活用のため nix flake update をスキップします。"
    echo "  最新の nixpkgs / home-manager を直接更新したい場合は UPDATE_NIXPKGS_LATEST=1 ./update.sh を実行してください。"
  else
    used_prebuild=0
    if [[ -f public-sync/sync.py && "${UPDATE_NIXPKGS_LATEST:-0}" != "1" && "${USE_PREBUILD:-1}" != "0" ]]; then
      prebuild_dir="${XDG_STATE_HOME:-$HOME/.local/state}/ringo/prebuild/latest"
      if [[ -f "$prebuild_dir/flake.lock" ]] && command -v python3 >/dev/null 2>&1; then
        if python3 - "$prebuild_dir" "flake.lock" "${RINGO_PREBUILD_MAX_AGE_SECS:-259200}" <<'PY'
import json
import os
import sys
import time
from pathlib import Path

pre_dir = Path(sys.argv[1])
cur_lock_path = Path(sys.argv[2])
max_age = int(sys.argv[3])
pre_lock_path = pre_dir / "flake.lock"

epoch_file = pre_dir / "timestamp_epoch"
if epoch_file.is_file():
    ts = int(epoch_file.read_text(encoding="utf-8").strip())
else:
    ts = int(pre_lock_path.stat().st_mtime)

if (time.time() - ts) > max_age:
    raise SystemExit(1)

toplevel_file = pre_dir / "toplevel"
if toplevel_file.is_file():
    tl = toplevel_file.read_text(encoding="utf-8").strip()
    if tl and not os.path.exists(tl):
        raise SystemExit(1)

cur = json.loads(cur_lock_path.read_text(encoding="utf-8"))
pre = json.loads(pre_lock_path.read_text(encoding="utf-8"))
cur_nodes = cur.get("nodes", {})
pre_nodes = pre.get("nodes", {})
if "nixpkgs" not in pre_nodes or "home-manager" not in pre_nodes:
    raise SystemExit(1)

# No downgrade on any existing input (protects post-Sunday update-kernel etc.)
for name, cnode in cur_nodes.items():
    if not isinstance(cnode, dict) or "locked" not in cnode:
        continue
    if name not in pre_nodes or "locked" not in pre_nodes[name]:
        raise SystemExit(1)
    c_lm = int(cnode["locked"].get("lastModified") or 0)
    p_lm = int(pre_nodes[name]["locked"].get("lastModified") or 0)
    if p_lm < c_lm:
        raise SystemExit(1)

tmp_lock = cur_lock_path.with_name(f".flake.lock.prebuild.{os.getpid()}")
tmp_lock.write_text(pre_lock_path.read_text(encoding="utf-8"), encoding="utf-8")
os.replace(tmp_lock, cur_lock_path)
PY
        then
          used_prebuild=1
          echo "  週次先行ビルド (ringo-weekly-prebuild) の検証済み flake.lock を適用しました（/nix/store 事前ビルドを再利用）。"
          echo "  今すぐ最新を取得する場合は UPDATE_NIXPKGS_LATEST=1 ./update.sh を実行してください。"
          if [[ -f "$prebuild_dir/sources.json" ]]; then
            sources_backup=$(mktemp /tmp/sources.json.backup.XXXXXX)
            cp -f pkgs/sources.json "$sources_backup"
            if python3 - "$prebuild_dir/sources.json" "pkgs/sources.json" <<'PY'
import json, os, re, sys
from pathlib import Path
pre_src = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
cur_src = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
if set(pre_src.keys()) != set(cur_src.keys()):
    raise SystemExit(1)
def vkey(v):
    return tuple(int(p) for p in re.findall(r"\d+", v))
for k, cv in cur_src.items():
    if vkey(pre_src[k]["version"]) < vkey(cv["version"]):
        raise SystemExit(1)
tmp = Path(sys.argv[2]).with_name(f".sources.json.prebuild.{os.getpid()}")
tmp.write_text(Path(sys.argv[1]).read_text(encoding="utf-8"), encoding="utf-8")
os.replace(tmp, Path(sys.argv[2]))
PY
            then
              if run_package_update validate >/dev/null 2>&1; then
                echo "  週次先行ビルドの pkgs/sources.json も同期しました。"
              else
                cp -f "$sources_backup" pkgs/sources.json
              fi
            fi
            rm -f "$sources_backup"
          fi
        fi
      fi
    fi
    if [[ "$used_prebuild" -eq 0 ]] && ! nix flake update nixpkgs home-manager; then
      echo "エラー: nix flake update が失敗しました。" >&2
      echo "バックアップを復元するには: cp '$backup_lock' flake.lock" >&2
      exit 1
    fi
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
