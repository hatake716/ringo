# desktop/spotlight-mouse.nix — マウス中ボタンのダブルクリックで Nix-Spotlight を開く。
#
# GNOME Wayland にはマウスボタンへ操作を割り当てる標準の仕組みが無いため、
# evdev でポインターデバイスを監視する常駐ウォッチャー (services-rs の nix-spotlight-mouse) を
# ユーザーセッションで動かす。クリックは横取りしないので、アプリ側の中ボタン
# 動作 (貼り付け・新しいタブで開く等) はそのまま効く。
#
# 2026-11-07 まで Open-Voice の NixOS モジュール (services.open-voice.mouseTrigger)
# が udev ルールと open-voice-mouse.service を用意し、起動先だけを Nix-Spotlight
# へ差し替えていた。Open-Voice のアンインストールに合わせて、同じ判定処理と
# udev ルールをここへ移した。グリーターで動かさない条件は ./greeter-units.nix
# が wantedBy から一律に付ける。

{ pkgs, ... }:

let
  runner = pkgs.writeShellScript "nix-spotlight-mouse" ''
    exec ${pkgs.localPackages.services-rs}/bin/nix-spotlight-mouse \
      ${pkgs.systemd}/bin/systemd-run \
      ${pkgs.localPackages.spotlight-rs}/bin/nix-spotlight
  '';
in
{
  # 中ボタンを持つマウスだけを着席ユーザーへ ACL 開放する (キーボードは対象外)。
  # uaccess タグは systemd の 73-seat-late.rules が処理するため、extraRules
  # (99-local.rules) では遅すぎて ACL が付かない。73 より前の 70- で宣言する。
  services.udev.packages = [
    (pkgs.writeTextFile {
      name = "nix-spotlight-mouse-udev-rules";
      destination = "/etc/udev/rules.d/70-nix-spotlight-mouse.rules";
      text = ''
        ENV{ID_INPUT_MOUSE}=="1", SUBSYSTEM=="input", KERNEL=="event*", TAG+="uaccess"
      '';
    })
  ];

  systemd.user.services.nix-spotlight-mouse = {
    description = "Ringo Spotlightの中ボタンダブルクリック起動";
    partOf = [ "graphical-session.target" ];
    after = [ "graphical-session.target" ];
    wantedBy = [ "graphical-session.target" ];
    serviceConfig = {
      Type = "simple";
      ExecStart = "${runner}";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
