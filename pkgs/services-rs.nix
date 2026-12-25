# 常駐システム・ユーザーサービスおよび Windows 11 VM 制御群の Rust 実装。
#
# 対象バイナリ:
#   - nix-spotlight-mouse     : マウス中ボタンダブルクリックで Nix-Spotlight 起動
#   - sunshine-tray           : Sunshine 配信トレイ (StatusNotifierItem / ksni)
#   - tailscale-tray          : Tailscale 接続トレイ (StatusNotifierItem / ksni)
#   - win11-usb-tray          : Windows 11 USB パススルートレイ (ksni + libvirt)
#   - win11-usb-switch        : win11-usb-tray 用 sudoers 特権ヘルパー
#   - win11-reboot-watch      : Windows 11 VM の QEMU SHUTDOWN/guest-reset 監視
#   - win11-gpu               : Windows 11 起動時/停止時の ASRock GPU ライフサイクル制御
#   - win11-vfio              : ASRock GPU/音声・IOMMU・VFIO 検査および予約ガード
#   - win11-qemu-hook         : libvirt の起動・解放イベントと GPU 返却サービスの連携
#   - win11-gpu-hook-upgrade  : 既知の旧 libvirt フック・udev 規則のみを限定更新
#   - win11-looking-glass     : ローカル SPICE / IVSHMEM 検査と Looking Glass 起動制御
#   - win11-release-idle-sd   : 待機中 Stable Diffusion コンテナの安全停止と GPU 解放
#   - win11-install-sd-handoff: SD コンテナ向け win11-handoff 拡張の原子配置
#   - win11-prepare           : win11 用オフライン候補生成・virtio 移行ガード CLI
#   - fan-studio-daemon       : CPU・ケースファンの回転数制御デーモン (hwmon)
#   - network-access-monitor  : 拒否された着信の記録と通知 (毎分タイマー)
#   - outbound-monitor        : アウトバウンド TCP 接続の記録と検知 (2分タイマー)
#   - steam-dual-gpu-defaults : Steam ゲームの LaunchOptions 自動設定 (VDF)
{
  pkgs,
  lib,
  fastCrane,
  libvirt,
  ...
}:

let
  srcDir = ../apps/services-rs;
in
fastCrane.mkFastPackage {
  pname = "services-rs";
  version = "0.1.0";

  depsSrc = lib.cleanSourceWith {
    src = srcDir;
    name = "source";
    filter = path: type:
      builtins.baseNameOf path != "target" && lib.cleanSourceFilter path type;
  };
  src = lib.fileset.toSource {
    root = srcDir;
    fileset = lib.fileset.difference srcDir (lib.fileset.maybeMissing (srcDir + "/target"));
  };

  cargoLock = ../apps/services-rs/Cargo.lock;
  cargoExtraArgs = "--locked --workspace";
  cargoTestExtraArgs = "--locked --workspace";

  buildInputs = [
    libvirt
  ];

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    for bin in \
      nix-spotlight-mouse \
      sunshine-tray \
      tailscale-tray \
      win11-usb-tray \
      win11-usb-switch \
      win11-reboot-watch \
      win11-gpu \
      win11-vfio \
      win11-qemu-hook \
      win11-gpu-hook-upgrade \
      win11-looking-glass \
      win11-release-idle-sd \
      win11-install-sd-handoff \
      win11-prepare \
      fan-studio-daemon \
      network-access-monitor \
      outbound-monitor \
      steam-dual-gpu-defaults \
      clipboard-tray \
      bluetooth-agent-tray \
      global-menu \
      blendfarm-server \
      kdeconnectd-bin \
      kdeconnect-cli-bin; do
      test -x "$out/bin/$bin"
    done
    for bin in \
      blendfarm-server \
      kdeconnectd-bin \
      kdeconnect-cli-bin \
      win11-gpu \
      win11-vfio \
      win11-qemu-hook \
      win11-gpu-hook-upgrade \
      win11-looking-glass \
      win11-release-idle-sd \
      win11-install-sd-handoff \
      win11-prepare; do
      if ${pkgs.glibc.bin}/bin/ldd "$out/bin/$bin" | grep -qiE 'libQt6|libgtk-4|libpython'; then
        echo "$bin must not link Qt6, GTK4, or libpython" >&2
        exit 1
      fi
    done
    "$out/bin/win11-prepare" --help >/dev/null
    "$out/bin/win11-gpu-hook-upgrade" --check /a /a
    "$out/bin/blendfarm-server" --self-check
    export HOME="$TMPDIR/kc-home"
    mkdir -p "$HOME"
    "$out/bin/kdeconnectd-bin" --self-check
    runHook postInstallCheck
  '';

  meta = {
    description = "Rust implementations of custom NixOS system and desktop tray services";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
  };
}
