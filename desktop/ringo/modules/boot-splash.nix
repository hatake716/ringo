# desktop/ringo/modules/boot-splash.nix — macOS 風の起動画面 (Plymouth) と静音ブート。
#
# ブートローダーやカーネルの選択は ../../../modules/boot.nix が持つ。ここは
# 「電源投入からログイン画面までの見た目」だけを所有する。

{ config, lib, pkgs, ... }:

let
  themeName = "ringo";

  ringoPlymouthTheme = pkgs.stdenvNoCC.mkDerivation {
    pname = "ringo-plymouth-theme";
    version = "1.0";
    src = ../themes/plymouth-ringo;

    nativeBuildInputs = [ pkgs.librsvg ];

    installPhase = ''
      runHook preInstall

      themeDir="$out/share/plymouth/themes/${themeName}"
      mkdir -p "$themeDir"

      cp ringo.script "$themeDir/"
      ${pkgs.localPackages.ringo-tools-rs}/bin/ringo-tuigreet-theme-sync \
        --render-default-plymouth-logo "$themeDir/ringo-logo.png"
      rsvg-convert --width 320 --height 12 progress-track.svg \
        > "$themeDir/progress-track.png"
      rsvg-convert --width 320 --height 12 progress-fill.svg \
        > "$themeDir/progress-fill.png"

      substitute ringo.plymouth "$themeDir/${themeName}.plymouth" \
        --replace-fail '@THEME_DIR@' "$themeDir"

      runHook postInstall
    '';
  };

  defaultLogoPng = "${ringoPlymouthTheme}/share/plymouth/themes/${themeName}/ringo-logo.png";
  emblemHash = builtins.hashFile "sha256" ../shell/ringo-common/assets/ringo-emblem-grid.txt;
  runtimeThemeDir = "/run/plymouth/ringo-theme";
  plymouthBin = lib.getExe' config.boot.plymouth.package "plymouth";

  prepareStage2Theme = ''
    mkdir -p ${runtimeThemeDir}
    rm -f ${runtimeThemeDir}/ringo-logo-live.png
    cp -f ${ringoPlymouthTheme}/share/plymouth/themes/${themeName}/progress-track.png ${runtimeThemeDir}/progress-track.png
    cp -f ${ringoPlymouthTheme}/share/plymouth/themes/${themeName}/progress-fill.png ${runtimeThemeDir}/progress-fill.png
    stamp_file="/var/lib/ringo-tuigreet/emblem.sha256"
    stamp=""
    if [ -f "$stamp_file" ] && [ ! -L "$stamp_file" ]; then
      IFS= read -r stamp < "$stamp_file" || true
    fi
    if [ "$stamp" = ${lib.escapeShellArg emblemHash} ] && [ -f /var/lib/ringo-tuigreet/plymouth-logo.png ] && [ ! -L /var/lib/ringo-tuigreet/plymouth-logo.png ] && [ -s /var/lib/ringo-tuigreet/plymouth-logo.png ]; then
      cp -f /var/lib/ringo-tuigreet/plymouth-logo.png ${runtimeThemeDir}/ringo-logo.png
    else
      cp -f ${defaultLogoPng} ${runtimeThemeDir}/ringo-logo.png
    fi
  '';
in
{
  # Keep the screen visually equivalent to macOS during early boot: black,
  # centered Ringo emblem (synced with greetd), and one understated progress bar.
  # Critical failures remain available through Plymouth's detail view.
  boot.plymouth = {
    enable = true;
    theme = themeName;
    themePackages = [ ringoPlymouthTheme ];
    logo = defaultLogoPng;
  };

  systemd.tmpfiles.rules = [
    "d ${runtimeThemeDir} 0755 root root -"
    "C /var/lib/ringo-tuigreet/plymouth-logo.png 0644 root root - ${defaultLogoPng}"
  ];

  # Populate runtime ImageDir in initrd before plymouthd starts (never add
  # After=sysroot.mount to plymouth-start.service so encrypted root prompts cannot deadlock).
  boot.initrd.systemd.services.plymouth-start.preStart = lib.mkAfter ''
    mkdir -p ${runtimeThemeDir}
    cp -f /etc/plymouth/themes/${themeName}/progress-track.png ${runtimeThemeDir}/progress-track.png
    cp -f /etc/plymouth/themes/${themeName}/progress-fill.png ${runtimeThemeDir}/progress-fill.png
    cp -f /etc/plymouth/themes/${themeName}/ringo-logo.png ${runtimeThemeDir}/ringo-logo.png
  '';

  boot.initrd.systemd.services.ringo-plymouth-logo-sync = {
    description = "Sync active Ringo logo from sysroot into Plymouth runtime theme";
    unitConfig.DefaultDependencies = false;
    after = [ "sysroot.mount" "plymouth-start.service" ];
    before = [ "initrd-switch-root.target" ];
    wantedBy = [ "initrd-switch-root.target" ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      src="/sysroot/var/lib/ringo-tuigreet/plymouth-logo.png"
      stamp_file="/sysroot/var/lib/ringo-tuigreet/emblem.sha256"
      stamp=""
      if [ -f "$stamp_file" ] && [ ! -L "$stamp_file" ]; then
        IFS= read -r stamp < "$stamp_file" || true
      fi
      if [ "$stamp" = ${lib.escapeShellArg emblemHash} ] && [ -f "$src" ] && [ ! -L "$src" ] && [ -s "$src" ] && [ -d ${runtimeThemeDir} ] && [ ! -L ${runtimeThemeDir} ]; then
        cp -f "$src" ${runtimeThemeDir}/.ringo-logo-live.png.tmp
        mv -f ${runtimeThemeDir}/.ringo-logo-live.png.tmp ${runtimeThemeDir}/ringo-logo-live.png
        cp -f "$src" ${runtimeThemeDir}/.ringo-logo.png.tmp
        mv -f ${runtimeThemeDir}/.ringo-logo.png.tmp ${runtimeThemeDir}/ringo-logo.png
        ${plymouthBin} update --status=ringo-logo-sync || true
      fi
    '';
  };

  systemd.services.plymouth-start.preStart = lib.mkAfter prepareStage2Theme;
  systemd.services.plymouth-reboot.preStart = lib.mkAfter prepareStage2Theme;
  systemd.services.plymouth-poweroff.preStart = lib.mkAfter prepareStage2Theme;
  systemd.services.plymouth-halt.preStart = lib.mkAfter prepareStage2Theme;
  systemd.services.plymouth-kexec.preStart = lib.mkAfter prepareStage2Theme;

  systemd.services.plymouth-read-write.postStart = lib.mkAfter ''
    if ${plymouthBin} --ping 2>/dev/null; then
      src="/var/lib/ringo-tuigreet/plymouth-logo.png"
      stamp_file="/var/lib/ringo-tuigreet/emblem.sha256"
      stamp=""
      if [ -f "$stamp_file" ] && [ ! -L "$stamp_file" ]; then
        IFS= read -r stamp < "$stamp_file" || true
      fi
      if [ "$stamp" = ${lib.escapeShellArg emblemHash} ] && [ -f "$src" ] && [ ! -L "$src" ] && [ -s "$src" ] && [ -d ${runtimeThemeDir} ] && [ ! -L ${runtimeThemeDir} ]; then
        cp -f "$src" ${runtimeThemeDir}/.ringo-logo-live.png.tmp
        mv -f ${runtimeThemeDir}/.ringo-logo-live.png.tmp ${runtimeThemeDir}/ringo-logo-live.png
        cp -f "$src" ${runtimeThemeDir}/.ringo-logo.png.tmp
        mv -f ${runtimeThemeDir}/.ringo-logo.png.tmp ${runtimeThemeDir}/ringo-logo.png
        ${plymouthBin} update --status=ringo-logo-sync || true
      fi
    fi
  '';

  # Suppress kernel printk output (including KERN_CRIT such as amdgpu Overdrive
  # notices that can fire before plymouth-start and break fbcon deferred takeover).
  # Kernel panics still print via console_verbose()/drm_panic, and all messages
  # remain in dmesg / journalctl.
  boot.consoleLogLevel = 0;
  boot.kernelParams = [
    "quiet"
    "rd.udev.log_level=3"
    "udev.log_level=3"
    "rd.systemd.show_status=false"
    "systemd.show_status=false"
    "plymouth.ignore-serial-consoles"
    "vt.global_cursor_default=0"
  ];

  # Prevent libvirt-guests from writing to /dev/console over Plymouth or tuigreet.
  systemd.services.libvirt-guests = lib.mkIf config.virtualisation.libvirtd.enable {
    serviceConfig = {
      StandardOutput = lib.mkForce "journal";
      StandardError = lib.mkForce "journal";
    };
  };
}
