# desktop/music.nix — ミュージック (cliamp を macOS 27 の「ミュージック」風に
# 操作する GTK のアプリ、org.nixos.Music)。
#
# 本体はリポジトリ内の Rust 実装 apps/music-rs (pkgs/cliamp-music-rs.nix)。
# アプリは IPC (~/.config/cliamp/cliamp.sock) で cliamp を操作するだけで、
# cliamp.service がキューと再生を管理し、Spotify の曲は公式 Soloist に渡す。
# アプリを閉じても音楽は止まらない。
#
# cliamp の常駐は 2026-11-07 まで desktop/open-voice.nix が持っていた
# (声からの音楽操作用)。Open-Voice のアンインストールで唯一の利用者が
# このアプリになったため、ここへ移した。プレイヤー側の設定 (音源・速度・
# 音量・Cookie) は ~/.config/cliamp/config.toml にそのまま残り、利用者が
# 管理する (以前は Open-Voice が起動時に書き出していたが、もう上書きされない)。
#
{
  lib,
  pkgs,
  ...
}:

let
  soloistTools = pkgs.localPackages.cliamp-daemon-rs;
  listenerConditions = {
    ConditionUser = "!@system";
  };
in
{
  nixpkgs.overlays = [
    (final: _prev: {
      cliamp-music = final.localPackages.cliamp-music-rs;
    })
  ];

  assertions = [
    {
      assertion = (soloistTools.guiIpcApi or 0) == 1;
      message = "desktop/ringo/modules/music.nix: 最終的な cliamp-daemon-rs は GUI IPC API 1 を持つ必要があります。";
    }
  ];

  ## ---- 再生するプレイヤー (cliamp) -----------------------------------------

  # 初回のプロバイダー設定 (cliamp setup) と、曲を目で選ぶ操作
  # (tmux attach -t cliamp) は利用者が端末から行うため、PATH へ出しておく。
  environment.systemPackages = [ pkgs.cliamp pkgs.cliamp-music soloistTools ];

  # GUI・Spotlight・端末 CLI は同じソケットを使用する。初回接続を systemd が
  # 保持するので、デーモンの起動を待つためのポーリングは不要。
  networking.firewall.allowedTCPPorts = [ 57621 ];

  services.avahi.publish.enable = lib.mkForce null;
  services.avahi.publish.userServices = lib.mkForce null;
  services.avahi.settings.publish = {
    disable-publishing = false;
    disable-user-service-publishing = false;
    publish-addresses = true;
  };

  systemd.user.sockets.cliamp = {
    description = "cliamp music player IPC";
    wantedBy = [ "graphical-session.target" ];
    partOf = [ "graphical-session.target" ];
    unitConfig = listenerConditions;
    socketConfig = {
      ListenStream = "%h/.config/cliamp/cliamp.sock";
      DirectoryMode = "0700";
      SocketMode = "0600";
      RemoveOnStop = true;
    };
  };

  services.dbus.packages = [
    (pkgs.writeTextDir "share/dbus-1/services/org.mpris.MediaPlayer2.cliamp.service" ''
      [D-BUS Service]
      Name=org.mpris.MediaPlayer2.cliamp
      Exec=${pkgs.systemd}/bin/systemctl --user start cliamp.service
      SystemdService=cliamp.service
    '')
  ];

  systemd.user.services.cliamp = {
    description = "cliamp (ミュージックが操作する音楽プレイヤー)";
    requires = [ "cliamp.socket" ];
    after = [ "cliamp.socket" ];
    partOf = [ "graphical-session.target" ];
    unitConfig = listenerConditions;
    # yt-dlp は YouTube Music の音声取得に必須。ffmpeg と pw-cat (pipewire) は再生に使う。
    # pulseaudio (pactl) と pipewire (pw-dump) は出力先一覧・切替に使う。
    # ブラウザーを使うプロバイダーの認証には xdg-utils / flatpak-xdg-utils を使う。
    path = [ pkgs.localPackages.cliamp-daemon-rs pkgs.pulseaudio pkgs.pipewire pkgs.yt-dlp pkgs.ffmpeg pkgs.flatpak-xdg-utils pkgs.xdg-utils ];
    serviceConfig = {
      # The IPC server can still serve clients if a separate MPRIS player
      # already owns the name. D-Bus queues direct calls until name acquisition.
      Type = "exec";
      Environment = [ "CLIAMP_SPOTIFY_SOLOIST=1" ];
      ExecStart = "${pkgs.localPackages.cliamp-daemon-rs}/bin/cliamp-daemon --socket-activation --provider spotify";
      Restart = "on-failure";
      RestartSec = "5s";
    };
  };
}
