# desktop/android-continuity.nix — macOS 27 の iPhone 連係を Android 端末で置き換える層。
#
# macOS の連係機能と、ここでの置き換え:
#
#   iPhone ミラーリング            Android ミラーリング (apps/android-mirroring、scrcpy)
#   連係カメラ                     端末のカメラを v4l2loopback の仮想カメラへ流す
#   AirDrop                        AirDrop (apps/airdrop、KDE Connect の共有)
#   ユニバーサルクリップボード     KDE Connect のクリップボード同期 (設定不要)
#   iPhone の通知 / 着信           KDE Connect の通知 + Shell 拡張の表示
#   iPhone を探す                  KDE Connect の findmyphone
#
# Shell 側の表示 (コントロールセンターの区画、メニューバーのライブアクティビティ、
# ミラーリングの窓の操作帯) は GNOME Shell 拡張 android-continuity が持つ。拡張の
# 一覧は desktop/macos/extensions.nix の表が唯一の持ち主なので、そちらにある。
#
# 端末との通信路は 2 つ:
#   KDE Connect (Wi-Fi)      状態・通知・ファイル・クリップボード。
#                            programs.kdeconnect は modules/packages.nix が有効にする。
#   adb (USB / 無線デバッグ) 画面とカメラ。android-tools は modules/packages.nix。
#
# この import を外すと、アプリと仮想カメラが消える。Shell 拡張は相手が居ないと
# 分かれば何も出さないので、デスクトップは壊れない。

{ config, lib, pkgs, ... }:

let
  sp = config.ringo.spMode;
  acCfg = sp.settings.androidContinuity;
  airdrop = pkgs.localPackages.airdrop-rs;
  androidMirroring = pkgs.localPackages.android-mirroring-rs;
  cameraLabel = acCfg.virtualCameraLabel;

  # KDE Connect の実装 (modules/packages.nix が設定する kdeconnect-rs) には
  # Nautilus 拡張や kdeconnect-app は含まれないため、右クリックの「AirDrop で送信…」
  # と項目が重複しない。

  # v4l2loopback のパッケージには、カーネルツリーの modules.* インデックスファイルと
  # 衝突する同名のメタデータが含まれる。NixOS の aggregate は後で depmod を再実行して
  # 正しいインデックスを生成するため、ビルド環境のマージ段階でこれらのファイルを
  # 除去する必要がある。
  v4l2loopbackFixed = pkgs.symlinkJoin {
    name = "v4l2loopback-fixed-${config.boot.kernelPackages.v4l2loopback.version}";
    paths = [ config.boot.kernelPackages.v4l2loopback ];
    postBuild = ''
      module_dir="$out/lib/modules/${config.boot.kernelPackages.kernel.modDirVersion}"
      test -d "$module_dir"
      rm -f "$module_dir"/modules.*
      test -f "$module_dir/updates/v4l2loopback.ko.xz"
      test -f "$module_dir/updates/v4l2loopback.ko.cer"
    '';
  };
in
lib.mkIf sp.features.androidContinuity {
  # 連係カメラ: 端末のカメラ映像を scrcpy が流し込む仮想カメラ。
  boot.extraModulePackages = lib.optionals acCfg.virtualCameraEnable [ v4l2loopbackFixed ];
  boot.kernelModules = lib.optionals acCfg.virtualCameraEnable [ "v4l2loopback" ];
  boot.extraModprobeConfig = lib.mkIf acCfg.virtualCameraEnable ''
    options v4l2loopback devices=1 video_nr=${toString acCfg.virtualCameraNr} card_label="${cameraLabel}" exclusive_caps=1
  '';

  # アプリは D-Bus から起動される (DBusActivatable)。Shell 拡張の
  # コントロールセンターや通知から呼ぶと、動いていなくても立ち上がる。
  services.dbus.packages = [ androidMirroring ];

  # AirDrop をログイン中のグラフィカルセッションで常駐させ、ウィンドウを
  # 開かなくても LocalSend の受信を待ち受ける (--background)。受信要求が
  # 来ると確認画面のために窓を開く (黙って保存はしない)。
  #
  #   - ユーザーサービスなのでログインした人専用。システムデーモンにはしない。
  #   - airdrop は GApplication のシングルトン。サービスが動いている間に
  #     airdrop を起動すると、窓は既存のインスタンスに開く。
  #   - Type=simple: bin/airdrop 自身がハングアップせず主プロセスのまま
  #     待ち受ける (フォークしない)。
  #   - 終了は SIGTERM。アプリ側で通常の quit 経路 (LocalSend 停止・
  #     途中ファイル破棄) を通す。Restart は落ちたときだけ、短時間に
  #     ゆっくり再試行する (ポート競合で暴走しないため)。
  #   - graphical-session.target の後に起動する。pre.target の段階では
  #     WAYLAND_DISPLAY / DISPLAY がまだなく、待ち受けだけ動いて確認画面を
  #     開けないことがある。起動済みのプロセスには、その後ユーザーマネージャー
  #     に取り込まれた画面環境は届かないため、セッションの準備完了を待つ。
  #   - graphical-session.target および ringo-desktop-settings.service の後に起動し、
  #     画面環境と GTK CSS / アクセントカラー設定が整ってから立ち上げる。
  systemd.user.services.airdrop = lib.mkIf acCfg.airdropBackground {
    description = "AirDrop LocalSend 受信のバックグラウンド待受け";
    documentation = [ "man:systemd.service(5)" ];
    partOf = [ "graphical-session.target" ];
    wantedBy = [ "graphical-session.target" ];
    after = [ "graphical-session.target" "ringo-desktop-settings.service" ];
    serviceConfig = {
      Type = "simple";
      ExecStart = "${lib.getExe airdrop} --background";
      Restart = "on-failure";
      RestartSec = "5s";
    };
  };

  environment.systemPackages = [
    androidMirroring
    airdrop
  ];
}
