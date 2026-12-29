{
  pkgs,
  lib,
  fastCrane,
  rustPlatform,
}:

let
  desktopGtkLock = ../../desktop/ringo/apps/Cargo.lock;
  appsGtkLock = ../../apps/Cargo.lock;

  desktopGtkBuildInputs = with pkgs; [
    adwaita-icon-theme
    hicolor-icon-theme
    glib
    gtk4
    libadwaita
    gdk-pixbuf
    pango
    librsvg
    cairo
    graphene
    poppler
    sqlite
    gnome-online-accounts
  ];

  appsGtkBuildInputs = with pkgs; [
    webkitgtk_6_0
    libsoup_3
    gtk4
    libadwaita
    glib
    gdk-pixbuf
    pango
    librsvg
    adwaita-icon-theme
    hicolor-icon-theme
    sqlite
  ];

  # ---- 1. desktop/ringo/apps 統合 GTK4 ワークスペース ----------------------
  desktopGtkDepsSrc = lib.cleanSourceWith {
    src = ../../desktop/ringo;
    name = "source";
    filter = path: type:
      let
        base = builtins.baseNameOf path;
        rel = lib.removePrefix (toString ../../desktop/ringo + "/") (toString path);
      in
      base != "target"
      && lib.cleanSourceFilter path type
      && (
        rel == "apps"
        || rel == "shell"
        || rel == "shell/ringo-common"
        || lib.hasPrefix "shell/ringo-common/" rel
        || (
          lib.hasPrefix "apps/" rel
          && !(lib.hasPrefix "apps/airdrop-rs/crates/nautilus-airdrop" rel)
        )
      );
  };

  desktopGtkDummySrc =
    if fastCrane.hasCrane then
      fastCrane.craneLib.mkDummySrc {
        src = desktopGtkDepsSrc;
        cargoLock = desktopGtkLock;
      }
    else
      null;

  desktopGtkArtifacts =
    if fastCrane.hasCrane then
      fastCrane.craneLib.buildDepsOnly {
        pname = "ringo-desktop-gtk-deps";
        version = "0.1.0";
        dummySrc = desktopGtkDummySrc;
        cargoTomlContents = ''
          [package]
          name = "ringo-desktop-gtk-deps"
          version = "0.1.0"
        '';
        sourceRoot = "source/apps";
        cargoLock = desktopGtkLock;
        cargoVendorDir = fastCrane.craneLib.vendorCargoDeps {
          cargoLock = desktopGtkLock;
        };
        cargoExtraArgs = "--locked --workspace";
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = desktopGtkBuildInputs;
        doCheck = false;
        installCargoArtifactsMode = "use-symlink";
        env = fastCrane.defaultFastRustEnv;
      }
    else
      null;

  mkDesktopGtkPackage =
    {
      pname,
      version ? "0.1.0",
      overlaySubdirs,
      fileset,
      cargoExtraArgs,
      cargoTestExtraArgs ? cargoExtraArgs,
      postPatch ? "",
      env ? { },
      nativeCheckInputs ? [ ],
      doCheckOverride ? false,
      doInstallCheck ? false,
      nativeInstallCheckInputs ? [ ],
      installCheckPhase ? "",
      passthru ? { },
      meta ? { },
    }:
    let
      excludedTargets = lib.fileset.unions [
        (lib.fileset.maybeMissing ../../desktop/ringo/apps/target)
        (lib.fileset.maybeMissing ../../desktop/ringo/shell/ringo-common/target)
      ];
      realSrc = lib.fileset.toSource {
        root = ../../desktop/ringo;
        fileset = lib.fileset.difference
          (lib.fileset.unions ([ ../../desktop/ringo/apps/Cargo.toml ] ++ fileset))
          excludedTargets;
      };
      src =
        if fastCrane.hasCrane then
          fastCrane.mkMemberSrc {
            dummySrc = desktopGtkDummySrc;
            inherit realSrc;
            overlaySubdirs = [ "apps/Cargo.toml" ] ++ overlaySubdirs;
          }
        else
          desktopGtkDepsSrc;
    in
    fastCrane.mkFastPackage {
      inherit
        pname
        version
        src
        postPatch
        env
        nativeCheckInputs
        doCheckOverride
        doInstallCheck
        nativeInstallCheckInputs
        installCheckPhase
        passthru
        meta
        ;
      cargoLock = desktopGtkLock;
      cargoArtifacts = desktopGtkArtifacts;
      sourceRoot = "source/apps";
      nativeBuildInputs = [ pkgs.pkg-config ];
      buildInputs = desktopGtkBuildInputs;
      cargoExtraArgs = "--locked ${cargoExtraArgs}";
      cargoTestExtraArgs = "--locked ${cargoTestExtraArgs}";
    };

  # ---- 2. apps/ 統合 GTK4 ワークスペース -----------------------------------
  appsGtkDepsSrc = lib.cleanSourceWith {
    src = ../../apps;
    name = "source";
    filter = path: type:
      let
        base = builtins.baseNameOf path;
        rel = lib.removePrefix (toString ../../apps + "/") (toString path);
      in
      base != "target"
      && lib.cleanSourceFilter path type
      && (
        rel == "Cargo.toml"
        || rel == "Cargo.lock"
        || rel == "cleanup-temp-rs"
        || lib.hasPrefix "cleanup-temp-rs/" rel
        || rel == "elecom-mouse"
        || lib.hasPrefix "elecom-mouse/" rel
        || rel == "package-update-rs"
        || lib.hasPrefix "package-update-rs/" rel
        || rel == "steel-legend-rgb"
        || lib.hasPrefix "steel-legend-rgb/" rel
        || rel == "x-viewer-rs"
        || lib.hasPrefix "x-viewer-rs/" rel
      );
  };

  appsGtkDummySrc =
    if fastCrane.hasCrane then
      fastCrane.craneLib.mkDummySrc {
        src = appsGtkDepsSrc;
        cargoLock = appsGtkLock;
      }
    else
      null;

  appsGtkArtifacts =
    if fastCrane.hasCrane then
      fastCrane.craneLib.buildDepsOnly {
        pname = "ringo-apps-gtk-deps";
        version = "0.1.0";
        dummySrc = appsGtkDummySrc;
        cargoTomlContents = ''
          [package]
          name = "ringo-apps-gtk-deps"
          version = "0.1.0"
        '';
        sourceRoot = "source";
        cargoLock = appsGtkLock;
        cargoVendorDir = fastCrane.craneLib.vendorCargoDeps {
          cargoLock = appsGtkLock;
        };
        cargoExtraArgs = "--locked --workspace";
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = appsGtkBuildInputs;
        doCheck = false;
        installCargoArtifactsMode = "use-symlink";
        env = fastCrane.defaultFastRustEnv;
      }
    else
      null;

  mkAppsGtkPackage =
    {
      pname,
      version ? "0.1.0",
      memberDir,
      memberPackage,
      fileset,
      env ? { },
      nativeCheckInputs ? [ ],
      doCheckOverride ? false,
      doInstallCheck ? false,
      nativeInstallCheckInputs ? [ ],
      installCheckPhase ? "",
      passthru ? { },
      meta ? { },
    }:
    let
      excludedTarget = lib.fileset.maybeMissing (../../apps + "/${memberDir}/target");
      realSrc = lib.fileset.toSource {
        root = ../../apps;
        fileset = lib.fileset.difference
          (lib.fileset.unions ([ ../../apps/Cargo.toml ] ++ fileset))
          excludedTarget;
      };
      src =
        if fastCrane.hasCrane then
          fastCrane.mkMemberSrc {
            dummySrc = appsGtkDummySrc;
            inherit realSrc;
            overlaySubdirs = [ "Cargo.toml" memberDir ];
          }
        else
          appsGtkDepsSrc;
    in
    fastCrane.mkFastPackage {
      inherit
        pname
        version
        src
        env
        nativeCheckInputs
        doCheckOverride
        doInstallCheck
        nativeInstallCheckInputs
        installCheckPhase
        passthru
        meta
        ;
      cargoLock = appsGtkLock;
      cargoArtifacts = appsGtkArtifacts;
      sourceRoot = "source";
      nativeBuildInputs = [ pkgs.pkg-config ];
      buildInputs = appsGtkBuildInputs;
      cargoExtraArgs = "--locked -p ${memberPackage}";
      cargoTestExtraArgs = "--locked -p ${memberPackage}";
    };
in
{
  inherit
    desktopGtkBuildInputs
    desktopGtkDummySrc
    desktopGtkArtifacts
    mkDesktopGtkPackage
    appsGtkBuildInputs
    appsGtkDummySrc
    appsGtkArtifacts
    mkAppsGtkPackage
    ;
}
