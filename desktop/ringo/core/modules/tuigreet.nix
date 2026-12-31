# desktop/ringo/core/modules/tuigreet.nix — greetd + tuigreet (macOS 風ログイン画面)。
#
# GDM に代わり、Linux VT (/dev/tty1) 上でテキスト描画の可能な範囲で
# macOS のログイン画面を模したミニマルなダークログイン画面を提供する。
#   - 上部中央: macOS ロック/ログイン画面風の曜日・日付・24 時間時計
#   - 中央: macOS 風ウィンドウバー・5 色スウォッチ・20×20 デュアルカラー半ブロック Ringo エンブレム・反射・5 色区切り
#   - パスワード入力: • (U+2022) による伏字表示
#   - 下部: セッション選択 (F3)・電源操作 (F12)・Caps Lock 表示のみの控えめなバー
#   - コンソール: terminus ter-u24n / jp106 キーマップ / Ringo 5 色アクセントカラー自動同期 16 色パレット
#   - 同期: ringo-tuigreet-theme-sync が固定 9 色 / Matugen / 手動パレットから 5 色＋ハイライト 5 色を /var/lib/ringo-tuigreet/palette.txt へ出力

{ config, lib, pkgs, ringoInstall ? { userName = "ringo"; consoleKeyMap = "jp106"; }, ... }:

let
  tomlFormat = pkgs.formats.toml { };

  # Ringo セッションを直接起動する最小 Wayland ラッパー。
  # NixOS 標準の xsession-wrapper は xrdb を実行し、Ringo を systemd 対応 DE と
  # 判定できず nixos-fake-graphical-session.target を起動するため使わない。
  ringoSessionWrapper = pkgs.writeShellScriptBin "ringo-session-wrapper" ''
    if [ -r /etc/profile ]; then
      . /etc/profile
    fi
    if [ -r "$HOME/.profile" ]; then
      . "$HOME/.profile"
    fi
    _ringo_locale_env="''${XDG_CONFIG_HOME:-$HOME/.config}/environment.d/90-ringo-locale.conf"
    if [ -r "$_ringo_locale_env" ]; then
      set -a
      . "$_ringo_locale_env"
      set +a
    fi
    unset _ringo_locale_env
    if [ -z "''${DBUS_SESSION_BUS_ADDRESS:-}" ] && [ -S "''${XDG_RUNTIME_DIR:-}/bus" ]; then
      export DBUS_SESSION_BUS_ADDRESS="unix:path=''${XDG_RUNTIME_DIR}/bus"
    fi
    export XDG_SESSION_TYPE="wayland"
    export XDG_CURRENT_DESKTOP="Ringo"
    export XDG_SESSION_DESKTOP="ringo"
    /run/current-system/systemd/bin/systemctl --user import-environment \
      XDG_SESSION_TYPE XDG_CURRENT_DESKTOP XDG_SESSION_DESKTOP \
      XDG_DATA_DIRS XDG_CONFIG_DIRS NIX_GSETTINGS_OVERRIDES_DIR \
      LANG LANGUAGE LC_ADDRESS LC_IDENTIFICATION LC_MEASUREMENT LC_MONETARY \
      LC_NAME LC_NUMERIC LC_PAPER LC_TELEPHONE LC_TIME 2>/dev/null || true
    cd "$HOME" || true
    exec "$@"
  '';

  # Pure-Nix ANSI escape helpers (pkgs.formats.toml serializes ESC cleanly as \u001B).
  esc = builtins.fromJSON ''"\u001b"'';
  rst = "${esc}[0m";
  sgr = codes: text: "${esc}[${codes}m${text}${rst}";

  # Normal ANSI slots 1..5 are Linux VT safe as BOTH foreground (31..35) and background (41..45).
  fg0 = "32"; # Accent 1 (slot 2)
  fg1 = "33"; # Accent 2 (slot 3)
  fg2 = "34"; # Accent 3 (slot 4)
  fg3 = "31"; # Accent 4 (slot 1)
  fg4 = "35"; # Accent 5 (slot 5)

  fgWhite = "97";  # slot 15
  fgGray = "37";   # slot 7
  fgBorder = "90"; # slot 8
  fgSoft = "36";   # slot 6
  bgBlack = "40";  # slot 0

  isSpec = ch: builtins.elem ch [ "A" "B" "C" "D" "E" ];
  normalOf = ch:
    if ch == "A" then "0"
    else if ch == "B" then "1"
    else if ch == "C" then "2"
    else if ch == "D" then "3"
    else if ch == "E" then "4"
    else ch;
  fgOf = ch:
    if ch == "0" then "32"
    else if ch == "1" then "33"
    else if ch == "2" then "34"
    else if ch == "3" then "31"
    else if ch == "4" then "35"
    else if ch == "A" then "92" # Specular 1 (slot 10)
    else if ch == "B" then "93" # Specular 2 (slot 11)
    else if ch == "C" then "96" # Specular 3 (slot 14)
    else if ch == "D" then "91" # Specular 4 (slot 9)
    else if ch == "E" then "95" # Specular 5 (slot 13)
    else "37";
  bgOf = ch:
    let n = normalOf ch; in
    if n == "0" then "42"
    else if n == "1" then "43"
    else if n == "2" then "44"
    else if n == "3" then "41"
    else if n == "4" then "45"
    else "40";

  # 20×20 unbitten Ringo emblem bitmap (SSOT shared with menu bar, fastfetch, Plymouth, and About This Computer).
  emblemGrid = lib.filter (s: s != "") (
    lib.splitString "\n" (builtins.readFile ../../shell/ringo-common/assets/ringo-emblem-grid.txt)
  );

  renderEmblemCell = t: b:
    if t == "." && b == "." then
      "${esc}[${bgBlack}m "
    else if b == "." then
      "${esc}[${fgOf t};${bgBlack}m▀"
    else if t == "." then
      "${esc}[${fgOf b};${bgBlack}m▄"
    else if t == b then
      "${esc}[${fgOf t};${bgBlack}m█"
    else if isSpec t && !(isSpec b) then
      "${esc}[${fgOf t};${bgOf b}m▀"
    else if isSpec b && !(isSpec t) then
      "${esc}[${fgOf b};${bgOf t}m▄"
    else
      "${esc}[${fgOf t};${bgOf b}m▀";

  renderEmblemRow = top: bot:
    let
      ts = lib.stringToCharacters top;
      bs = lib.stringToCharacters bot;
      cols = lib.genList (i: renderEmblemCell (builtins.elemAt ts i) (builtins.elemAt bs i)) (builtins.length ts);
    in
    "${lib.concatStrings cols}${rst}";

  emblemLines = lib.genList (i:
    renderEmblemRow (builtins.elemAt emblemGrid (2 * i)) (builtins.elemAt emblemGrid (2 * i + 1))
  ) ((builtins.length emblemGrid) / 2);

  # ter-u24n.psf.gz 収録グリフ (• ─ ░ ▒ ▓ ▀ ▄ █ ▬ と ASCII) のみで構成した
  # 5 色 macOS Liquid Glass ログイン画面（内側表示幅 56 桁）。
  macosTitlebar = lib.concatStrings [
    (sgr fg3 "•") " " (sgr fg1 "•") " " (sgr fg0 "•")
    "               "
    (sgr fgWhite "Ringo") "  " (sgr fgSoft "•") "  " (sgr fgGray config.system.nixos.release)
    "            "
    (sgr fg0 "•") " " (sgr fg1 "•") " " (sgr fg2 "•") " " (sgr fg3 "•") " " (sgr fg4 "•")
  ];

  macosTopHairline = lib.concatStrings [
    (sgr fg0 "░──────────")
    (sgr fg1 "───────────")
    (sgr fg2 "────────────")
    (sgr fg3 "───────────")
    (sgr fg4 "──────────░")
  ];

  macosReflection = lib.concatStrings [
    (sgr fg0 "░░▒")
    (sgr fg1 "▒▓▓")
    (sgr fg2 "▓▓▓▓")
    (sgr fg3 "▓▓▒")
    (sgr fg4 "▒░░")
  ];

  macosSubtitle = lib.concatStrings [
    (sgr fgWhite "Ringo Desktop") "  " (sgr fgSoft "•") "  " (sgr fgGray "Wayland Session")
  ];

  macosBottomDivider = lib.concatStrings [
    (sgr fgBorder "───────────────────────")
    (sgr fg0 "▬▬")
    (sgr fg1 "▬▬")
    (sgr fg2 "▬▬")
    (sgr fg3 "▬▬")
    (sgr fg4 "▬▬")
    (sgr fgBorder "───────────────────────")
  ];

  macosGreeting = lib.concatStringsSep "\n" (
    [
      macosTitlebar
      macosTopHairline
      ""
    ]
    ++ emblemLines
    ++ [
      macosReflection
      macosSubtitle
      macosBottomDivider
    ]
  );

  tuigreetConfig = tomlFormat.generate "tuigreet.toml" {
    session = {
      command = "${pkgs.localPackages.ringo-shell-rs}/bin/ringo-session";
      sessions_dirs = [ "${config.services.displayManager.sessionData.desktops}/share/wayland-sessions" ];
      session_wrapper = "${ringoSessionWrapper}/bin/ringo-session-wrapper";
    };

    display = {
      show_time = true;
      time_format = "%A, %B %-d   %H:%M";
      show_title = false;
      issue = false;
      battery = false;
      greeting = macosGreeting;
      align_greeting = "center";
    };

    remember = {
      username = true;
      user_session = true;
    };

    user_menu = {
      enabled = true;
      min_uid = 1000;
      max_uid = 60000;
    };

    secret = {
      mode = "characters";
      characters = "•";
    };

    layout = {
      width = 64;
      window_padding = 1;
      container_padding = 1;
      prompt_padding = 1;
      widgets = {
        time_position = "top";
        status_position = "bottom";
        status_bar = {
          show_reset = false;
          show_session = true;
          show_power = true;
          show_background = false;
          show_session_status = false;
          show_caps_lock = true;
        };
      };
    };

    power = {
      shutdown = "${pkgs.systemd}/bin/systemctl poweroff";
      reboot = "${pkgs.systemd}/bin/systemctl reboot";
      use_setsid = true;
    };

    theme = {
      container = "black";
      border = "darkgray";
      title = "lightblue";
      greet = "cyan";
      time = "white";
      text = "white";
      prompt = "gray";
      input = "white";
      action = "gray";
      button = "lightblue";
    };
  };

  # Linux VT 上での豆腐表示を避けるため greeter 側のみ C.UTF-8 で起動する。
  # 起動直前に /var/lib/ringo-tuigreet/palette.txt を ESC ] P で VT パレットへ反映する。
  # ログイン後のユーザーセッションは ringo-session-wrapper が /etc/profile と
  # 90-ringo-locale.conf を読み込んで ja_JP.UTF-8 を引き継ぐ。
  tuigreetLauncher = pkgs.writeShellScriptBin "ringo-tuigreet" ''
    _palette="/var/lib/ringo-tuigreet/palette.txt"
    case "''${TERM:-linux}" in
      linux*)
        if [ -t 1 ] && [ -r "$_palette" ]; then
          _idx=0
          _seq=""
          while IFS= read -r _hex && [ "$_idx" -lt 16 ]; do
            if [[ "$_hex" =~ ^[0-9a-fA-F]{6}$ ]]; then
              printf -v _part '\033]P%x%s' "$_idx" "$_hex"
              _seq+="$_part"
            fi
            _idx=$((_idx + 1))
          done < "$_palette"
          if [ "$_idx" -eq 16 ]; then
            printf '%s\033[2J\033[H' "$_seq"
          fi
        fi
        ;;
    esac
    unset _palette _idx _seq _hex _part
    exec env LANG=C.UTF-8 LC_ALL=C.UTF-8 ${lib.getExe pkgs.tuigreet} --config ${tuigreetConfig}
  '';

  defaultFastfetchLogo = pkgs.runCommand "ringo-default-fastfetch-logo.txt" { } ''
    ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-tuigreet-theme-sync \
      --state-dir "/home/${ringoInstall.userName}/.local/state/ringo-appearance-apply" \
      --render-default-fastfetch-logo "$out"
  '';

  emblemHash = builtins.hashFile "sha256" ../../shell/ringo-common/assets/ringo-emblem-grid.txt;
  syncRunner = pkgs.writeShellScript "ringo-tuigreet-theme-sync-run" ''
    set -euo pipefail
    ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-tuigreet-theme-sync \
      --state-dir "/home/${ringoInstall.userName}/.local/state/ringo-appearance-apply"
    if [ -d /var/lib/ringo-tuigreet ] && [ ! -L /var/lib/ringo-tuigreet ] && [ ! -L /var/lib/ringo-tuigreet/emblem.sha256 ]; then
      tmp="/var/lib/ringo-tuigreet/.emblem.sha256.tmp"
      rm -f "$tmp"
      printf '%s\n' ${lib.escapeShellArg emblemHash} > "$tmp"
      chmod 0644 "$tmp"
      mv -f "$tmp" /var/lib/ringo-tuigreet/emblem.sha256
    fi
  '';
in
{
  # fastfetch 2.72+ は config.jsonc に modules を省略するとモジュールを一切出力しない
  # （ロゴのみ出力される）ため、fastfetch --print-structure 準拠の標準モジュール一覧を明示する。
  environment.etc."xdg/fastfetch/config.jsonc".text = builtins.toJSON {
    "$schema" = "https://github.com/fastfetch-cli/fastfetch/raw/dev/doc/json_schema.json";
    logo = {
      type = "file-raw";
      source = "/var/lib/ringo-tuigreet/fastfetch-logo.txt";
      padding = {
        top = 2;
        left = 2;
        right = 3;
      };
    };
    display.color = {
      keys = "blue";
      title = "cyan";
    };
    modules = [
      "title"
      "separator"
      "os"
      "host"
      "kernel"
      "uptime"
      "packages"
      "shell"
      "display"
      "de"
      "wm"
      "wmtheme"
      "theme"
      "icons"
      "font"
      "cursor"
      "terminal"
      "terminalfont"
      "cpu"
      "gpu"
      "memory"
      "swap"
      "disk"
      "localip"
      "battery"
      "poweradapter"
      "locale"
      "break"
      "colors"
    ];
  };

  services.greetd = {
    enable = true;
    useTextGreeter = true;
    settings.default_session = {
      user = "greeter";
      command = "${tuigreetLauncher}/bin/ringo-tuigreet";
    };
  };

  # Upstream greetd.nix sets Type=idle, which delays tuigreet up to 5s after
  # plymouth-quit-wait while deferred background jobs finish, leaving bare tty1
  # exposed between the boot animation and login screen. With silent boot
  # (consoleLogLevel=0, systemd.show_status=false) and TTYReset/TTYVHangup on
  # tty1, launch greetd immediately after Plymouth exits.
  systemd.services.greetd.serviceConfig.Type = lib.mkForce "simple";

  systemd.tmpfiles.rules = [
    "d /var/lib/ringo-tuigreet 0755 root root -"
    "C /var/lib/ringo-tuigreet/fastfetch-logo.txt 0644 root root - ${defaultFastfetchLogo}"
  ];

  # ringo-tuigreet-theme-sync.service は systemd.paths から再発火させるため
  # Type=oneshot (RemainAfterExit なし) を維持し、nixos-rebuild switch 時は
  # activationScript で即座に /var/lib/ringo-tuigreet/ と /run/plymouth/ を同期する。
  system.activationScripts.ringo-tuigreet-theme-sync = {
    deps = [ "users" ];
    text = ''
      if [ -d /var/lib ]; then
        ${syncRunner} || true
      fi
    '';
  };

  # greetd が systemd-user-sessions 経由で NetworkManager (network.target) の完了を
  # 待たないようにし、ログイン画面の表示を早める。
  systemd.services.systemd-user-sessions.unitConfig.After = [
    ""
    "remote-fs.target"
    "nss-user-lookup.target"
    "home.mount"
  ];

  systemd.services.ringo-tuigreet-theme-sync = {
    description = "Sync active Ringo accent color to greetd VT palette, fastfetch logo, and Plymouth logo";
    after = [ "local-fs.target" ];
    before = [ "greetd.service" ];
    wantedBy = [ "graphical.target" ];
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "${syncRunner}";
    };
  };

  systemd.paths.ringo-tuigreet-theme-sync = {
    description = "Watch Ringo accent state files and re-sync greetd palette, fastfetch logo, and Plymouth logo";
    wantedBy = [ "multi-user.target" ];
    pathConfig.PathChanged = [
      "/home/${ringoInstall.userName}/.local/state/ringo-appearance-apply/accent.json"
      "/home/${ringoInstall.userName}/.local/state/ringo-appearance-apply/matugen-palette.json"
    ];
  };

  # 物理キーボード配列と macOS ダーク配色の VT 設定。
  console = {
    keyMap = lib.mkDefault ringoInstall.consoleKeyMap;
    packages = [ pkgs.terminus_font ];
    font = "${pkgs.terminus_font}/share/consolefonts/ter-u24n.psf.gz";
    earlySetup = true;
    colors = [
      "0d1a2a" # 0: black (deep obsidian blue backdrop)
      "5b76ff" # 1: red (Accent 4: Indigo)
      "29ffe3" # 2: green (Accent 1: Aqua Teal)
      "19d1ff" # 3: yellow (Accent 2: Sky Cyan)
      "0a84ff" # 4: blue (Accent 3: macOS System Blue)
      "8966ff" # 5: magenta (Accent 5: Violet)
      "60afff" # 6: cyan (soft accent highlight)
      "999ea9" # 7: gray (secondary label)
      "4b63ab" # 8: darkgray (accent-tinted border)
      "8fa2ff" # 9: lightred (Specular 4)
      "6dffec" # 10: lightgreen (Specular 1)
      "63e0ff" # 11: lightyellow (Specular 2)
      "168aff" # 12: lightblue (button / title accent)
      "af97ff" # 13: lightmagenta (Specular 5)
      "58abff" # 14: lightcyan (Specular 3)
      "f3f4f8" # 15: white (primary text)
    ];
  };
}
