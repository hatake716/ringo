{
  config,
  lib,
  pkgs,
  ringoInstall ? { userName = "ringo"; separateAdminUser = false; adminName = null; },
  ...
}:

let
  inherit (lib)
    mkOption
    types
    mkDefault
    mkEnableOption
    literalExpression
    ;

  cfg = config.services.desktopManager.ringo;

  defaultMimeApps = {
    "inode/directory" = "org.ringo.FilesRs.desktop";
    "x-scheme-handler/trash" = "org.ringo.FilesRs.desktop";
    "application/pdf" = "org.ringo.PdfViewer.desktop";
    "image/png" = "org.ringo.ImageViewer.desktop";
    "image/jpeg" = "org.ringo.ImageViewer.desktop";
    "image/webp" = "org.ringo.ImageViewer.desktop";
    "image/gif" = "org.ringo.ImageViewer.desktop";
    "image/svg+xml" = "org.ringo.ImageViewer.desktop";
    "image/bmp" = "org.ringo.ImageViewer.desktop";
    "image/tiff" = "org.ringo.ImageViewer.desktop";
    "image/jxl" = "org.ringo.ImageViewer.desktop";
    "text/plain" = "org.ringo.TextEditor.desktop";
    "x-scheme-handler/appstream" = "org.ringo.Software.desktop";
    "x-scheme-handler/flatpak+https" = "org.ringo.Software.desktop";
    "application/vnd.flatpak.ref" = "org.ringo.Software.desktop";
    "application/vnd.flatpak" = "org.ringo.Software.desktop";
    "application/vnd.flatpak.repo" = "org.ringo.Software.desktop";
  };

  mimeAppsIni = ''
    [Default Applications]
    ${lib.concatStringsSep "\n" (lib.mapAttrsToList (k: v: "${k}=${v}") defaultMimeApps)}
  '';

  mimeAppsList = pkgs.writeTextFile {
    name = "ringo-mimeapps";
    destination = "/share/applications/mimeapps.list";
    text = mimeAppsIni;
  };

  defaultFavoriteAppsOverride = ''
    [org.gnome.shell]
    favorite-apps=[ 'org.nixos.GoogleCalendar.desktop', 'org.ringo.TextEditor.desktop', 'org.ringo.FilesRs.desktop' ]
  '';

  nixos-background-light = pkgs.nixos-artwork.wallpapers.simple-blue;
  nixos-background-dark = pkgs.nixos-artwork.wallpapers.simple-dark-gray;

  gsettingsOverridePackages = [
    pkgs.gsettings-desktop-schemas
    pkgs.localPackages.ringo-schemas
  ]
  ++ cfg.extraGSettingsOverridePackages;

  gsettingsOverridesText = ''
    [org.gnome.desktop.background]
    picture-uri='file://${nixos-background-light.gnomeFilePath}'
    picture-uri-dark='file://${nixos-background-dark.gnomeFilePath}'

    [org.gnome.desktop.screensaver]
    picture-uri='file://${nixos-background-dark.gnomeFilePath}'

    ${cfg.favoriteAppsOverride}

    ${cfg.extraGSettingsOverrides}
  '';

  ringoGSettingsOverrides = pkgs.runCommand "ringo-gsettings-overrides" { preferLocalBuild = true; } ''
    shopt -s nullglob
    data_dir="$out/share/gsettings-schemas/ringo-gsettings-overrides"
    schema_dir="$data_dir/glib-2.0/schemas"
    mkdir -p "$schema_dir"

    ${lib.concatMapStringsSep "\n" (pkg: ''
      src_dir="${pkgs.glib.getSchemaPath pkg}"
      for f in "$src_dir"/*.xml "$src_dir"/*.gschema.override; do
        cp -f "$f" "$schema_dir/"
      done
    '') gsettingsOverridePackages}

    chmod -R u+w "$data_dir"
    cat > "$schema_dir/zz-nixos-defaults.gschema.override" <<'EOF'
    ${gsettingsOverridesText}
    EOF

    ${pkgs.glib.dev}/bin/glib-compile-schemas --strict "$schema_dir"
  '';
in
{
  # Keep upstream GNOME manual anchors so nixos-manual-html redirects validate
  # while services/desktop-managers/gnome.nix is disabled.
  meta.doc = pkgs.path + "/nixos/modules/services/desktop-managers/gnome.md";

  options = {
    # Compatibility stubs for upstream nixpkgs modules that reference these
    # options while services/desktop-managers/gnome.nix is disabled.
    services.gnome = {
      core-os-services.enable = mkEnableOption "essential services compatibility stub";
      core-shell.enable = mkEnableOption "shell services compatibility stub";
    };

    services.desktopManager.gnome = {
      enable = mkOption {
        type = types.bool;
        default = false;
        description = "Legacy alias kept for NixOS module compatibility.";
      };
      sessionPath = mkOption {
        default = [ ];
        type = types.listOf types.package;
        description = "Legacy alias kept for NixOS module compatibility.";
      };
    };

    services.desktopManager.ringo = {
      enable = mkOption {
        type = types.bool;
        default = false;
        description = "Enable Ringo desktop environment.";
      };

      sessionPath = mkOption {
        default = [ ];
        type = types.listOf types.package;
        example = literalExpression "[ pkgs.gpaste ]";
        description = "Additional packages added to the Ringo session search path.";
      };

      favoriteAppsOverride = mkOption {
        internal = true;
        default = defaultFavoriteAppsOverride;
        type = types.lines;
        description = "Default favorite-apps override written to zz-nixos-defaults.gschema.override.";
      };

      extraGSettingsOverrides = mkOption {
        default = "";
        type = types.lines;
        description = "Additional gsettings overrides.";
      };

      extraGSettingsOverridePackages = mkOption {
        default = [ ];
        type = types.listOf types.path;
        description = "List of packages for which gsettings are overridden.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    system.nixos-generate-config.desktopConfiguration = [
      ''
        # Enable the Ringo Desktop Environment.
        services.greetd.enable = true;
        services.desktopManager.ringo.enable = true;
      ''
    ];

    services.displayManager = {
      defaultSession = "ringo";
      sessionPackages = [ pkgs.localPackages.ringo-shell-rs ];
    };
    systemd.services = {
      "home-manager-${ringoInstall.userName}".before = lib.mkForce [ ];
    } // lib.optionalAttrs (ringoInstall.separateAdminUser or false) {
      "home-manager-${ringoInstall.adminName}".before = lib.mkForce [ ];
    };

    # Core desktop/OS services kept for Ringo.
    hardware.bluetooth.enable = mkDefault true;
    i18n.inputMethod.enable = mkDefault true;
    i18n.inputMethod.type = mkDefault "ibus";
    programs.dconf.enable = true;
    security.polkit = {
      enable = true;
      enablePkexecWrapper = mkDefault true;
    };
    security.rtkit.enable = mkDefault true;
    services.accounts-daemon.enable = true;
    services.avahi.enable = mkDefault true;
    services.gvfs.enable = true;
    services.libinput.enable = mkDefault true;
    services.power-profiles-daemon.enable = mkDefault true;
    services.udisks2.enable = true;
    services.upower.enable = config.powerManagement.enable;
    networking.networkmanager.enable = mkDefault true;

    # Explicitly enabled GNOME backend/app services still used by Ringo.
    services.gnome.at-spi2-core.enable = true;
    services.gnome.glib-networking.enable = true;
    services.gnome.gnome-keyring.enable = mkDefault true;
    services.gnome.gnome-online-accounts.enable = mkDefault
      (config.ringo.spMode.features.onlineAccounts && config.ringo.spMode.settings.onlineAccounts.goaEnable);
    services.gnome.gnome-software.enable = false;

    # Explicitly disabled GNOME / unused services.
    services.gnome.gnome-settings-daemon.enable = false;
    services.colord.enable = false; # overrides cupsd.nix's mkDefault true
    services.gnome.evolution-data-server.enable = mkDefault false;
    services.gnome.gcr-ssh-agent.enable = mkDefault false;
    services.gnome.localsearch.enable = mkDefault false;
    services.gnome.tinysparql.enable = mkDefault false;
    services.gnome.gnome-browser-connector.enable = mkDefault false;
    services.gnome.gnome-initial-setup.enable = mkDefault false;
    services.gnome.gnome-remote-desktop.enable = mkDefault false;
    services.gnome.gnome-user-share.enable = mkDefault false;
    services.gnome.rygel.enable = mkDefault false;
    services.gnome.sushi.enable = mkDefault false;
    programs.gnome-disks.enable = mkDefault false;
    programs.seahorse.enable = mkDefault false;
    services.dleyna.enable = mkDefault false;
    services.hardware.bolt.enable = mkDefault false;
    services.geoclue2.enable = mkDefault false;
    services.orca.enable = mkDefault false;
    services.system-config-printer.enable = mkDefault false;

    systemd.packages = [
      pkgs.localPackages.ringo-shell-rs
      pkgs.xdg-user-dirs
    ];

    systemd.user.services = {
      "gvfs-afc-volume-monitor".enable = false;
      "gvfs-gphoto2-volume-monitor".enable = false;
      "gvfs-goa-volume-monitor".enable = false;
    };

    xdg.mime = {
      enable = true;
      defaultApplications = lib.mapAttrs (
        k: v: if k == "inode/directory" then lib.mkForce v else v
      ) defaultMimeApps;
    };
    xdg.icons.enable = true;
    environment.etc."xdg/gnome-mimeapps.list".text = mimeAppsIni;
    environment.etc."xdg/ringo-mimeapps.list".text = mimeAppsIni;

    xdg.portal = {
      enable = true;
      extraPortals = [
        pkgs.xdg-desktop-portal-gtk
        pkgs.xdg-desktop-portal-wlr
        pkgs.localPackages.ringo-files-rs
        pkgs.localPackages.ringo-shell-rs
      ];
      config = {
        ringo = {
          default = [ "gtk" ];
          "org.freedesktop.impl.portal.Background" = [ "ringo" ];
          "org.freedesktop.impl.portal.Settings" = [ "gtk" ];
          "org.freedesktop.impl.portal.ScreenCast" = [ "wlr" ];
          "org.freedesktop.impl.portal.Screenshot" = [ "wlr" ];
          "org.freedesktop.impl.portal.Secret" = [ "oo7-portal" "gnome-keyring" ];
          "org.freedesktop.impl.portal.FileChooser" = [ "files-rs" "gtk" ];
        };
        gnome = {
          default = [ "gtk" ];
          "org.freedesktop.impl.portal.Background" = [ "ringo" ];
          "org.freedesktop.impl.portal.Settings" = [ "gtk" ];
          "org.freedesktop.impl.portal.Secret" = [ "oo7-portal" "gnome-keyring" ];
          "org.freedesktop.impl.portal.FileChooser" = [ "files-rs" "gtk" ];
        };
      };
    };

    services.xserver = {
      enable = true;
      desktopManager.xterm.enable = false;
      excludePackages = [ pkgs.xterm ];
      updateDbusEnvironment = true;
    };

    environment.pathsToLink = [ "/share" ];

    environment.extraInit = ''
      ${lib.concatMapStrings (p: ''
        if [ -d "${p}/share/gsettings-schemas/${p.name}" ]; then
          export XDG_DATA_DIRS=$XDG_DATA_DIRS''${XDG_DATA_DIRS:+:}${p}/share/gsettings-schemas/${p.name}
        fi

        if [ -d "${p}/lib/girepository-1.0" ]; then
          export GI_TYPELIB_PATH=$GI_TYPELIB_PATH''${GI_TYPELIB_PATH:+:}${p}/lib/girepository-1.0
          export LD_LIBRARY_PATH=$LD_LIBRARY_PATH''${LD_LIBRARY_PATH:+:}${p}/lib
        fi
      '') cfg.sessionPath}
    '';

    environment.systemPackages = [
      pkgs.localPackages.ringo-shell-rs
      pkgs.adwaita-icon-theme
      pkgs.glib
      pkgs.gtk3.out
      pkgs.xdg-user-dirs
      pkgs.sound-theme-freedesktop
    ]
    ++ cfg.sessionPath;

    environment.sessionVariables = {
      XDG_DATA_DIRS = [
        "${mimeAppsList}/share"
        "${pkgs.gsettings-desktop-schemas}/share/gsettings-schemas/${pkgs.gsettings-desktop-schemas.name}"
        "${pkgs.localPackages.ringo-schemas}/share/gsettings-schemas/${pkgs.localPackages.ringo-schemas.name}"
      ];
      NIX_GSETTINGS_OVERRIDES_DIR = "${ringoGSettingsOverrides}/share/gsettings-schemas/ringo-gsettings-overrides/glib-2.0/schemas";
    };
  };
}
