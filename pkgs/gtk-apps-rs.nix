# Category 1 GTK4 / libadwaita デスクトップアプリ群の共通 Rust ワークスペース (desktop/ringo/apps/gtk-apps-rs)。
#
# 各アプリを共有 desktopGtkArtifacts 上の個別 derivation (`passthru.apps.<crate>`) として
# ビルドし、1 アプリ変更時の巻き込み再ビルドを遮断する。互換用の統合出力も提供する。
{
  lib,
  pkgs,
  gtkWorkspaces,
  ...
}:

let
  commonSubdirs = [
    "apps/gtk-apps-rs/crates/app-common"
    "apps/gtk-apps-rs/crates/common-glass"
  ];
  commonFileset = [
    ../desktop/ringo/apps/gtk-apps-rs/crates/app-common
    ../desktop/ringo/apps/gtk-apps-rs/crates/common-glass
  ];
  ringoCommonSubdir = "shell/ringo-common";
  ringoCommonFileset = ../desktop/ringo/shell/ringo-common;
  agentMemCoreSubdir = "apps/gtk-apps-rs/crates/agent-memory-core";
  agentMemCoreFileset = ../desktop/ringo/apps/gtk-apps-rs/crates/agent-memory-core;

  mkApp =
    {
      crate,
      bins,
      extraSubdirs ? commonSubdirs,
      extraFileset ? commonFileset,
      cargoTestExtraArgs ? "-p ${crate}",
      nativeCheckInputs ? [ ],
    }:
    gtkWorkspaces.mkDesktopGtkPackage {
      pname = "gtk-apps-rs-${crate}";
      version = "0.1.0";

      overlaySubdirs = extraSubdirs ++ [ "apps/gtk-apps-rs/crates/${crate}" ];
      fileset = extraFileset ++ [ (../desktop/ringo/apps/gtk-apps-rs/crates + "/${crate}") ];

      cargoExtraArgs = "-p ${crate}";
      inherit cargoTestExtraArgs nativeCheckInputs;

      doInstallCheck = true;
      installCheckPhase = ''
        runHook preInstallCheck
        ${lib.concatMapStringsSep "\n" (bin: ''test -x "$out/bin/${bin}"'') bins}
        runHook postInstallCheck
      '';

      meta = {
        description = "Rust implementation of ${crate} from Ringo desktop GTK4 apps";
        license = lib.licenses.mit;
        platforms = lib.platforms.linux;
      };
    };

  appSpecs = {
    about-this-computer = {
      bins = [ "nixos-about-bin" ];
    };
    agent-memory-cli = {
      bins = [ "agent-memory-bin" ];
      extraSubdirs = [ agentMemCoreSubdir ];
      extraFileset = [ agentMemCoreFileset ];
      cargoTestExtraArgs = "-p agent-memory-core -p agent-memory-cli";
      nativeCheckInputs = [ pkgs.git ];
    };
    agent-memory-manager = {
      bins = [ "agent-memory-manager-bin" ];
      extraSubdirs = commonSubdirs ++ [ agentMemCoreSubdir ];
      extraFileset = commonFileset ++ [ agentMemCoreFileset ];
      nativeCheckInputs = [ pkgs.git ];
    };
    android-mirroring = {
      bins = [ "android-mirroring-bin" ];
    };
    system-manager = {
      bins = [
        "system-manager-bin"
        "fan-studio-setup-bin"
      ];
    };
    system-settings = {
      bins = [ "system-settings-bin" ];
      extraSubdirs = commonSubdirs ++ [ ringoCommonSubdir ];
      extraFileset = commonFileset ++ [ ringoCommonFileset ];
    };
    ringo-calculator = {
      bins = [ "ringo-calculator-bin" ];
    };
    ringo-text-editor = {
      bins = [ "ringo-text-editor-bin" ];
    };
    ringo-image-viewer = {
      bins = [ "ringo-image-viewer-bin" ];
    };
    ringo-pdf-viewer = {
      bins = [ "ringo-pdf-viewer-bin" ];
    };
    ringo-software = {
      bins = [ "ringo-software-bin" ];
    };
    ringo-tour = {
      bins = [ "ringo-tour-bin" ];
      extraSubdirs = commonSubdirs ++ [ ringoCommonSubdir ];
      extraFileset = commonFileset ++ [ ringoCommonFileset ];
    };
  };

  apps = lib.mapAttrs (crate: spec: mkApp (spec // { inherit crate; })) appSpecs;
  allBins = lib.concatMap (spec: spec.bins) (builtins.attrValues appSpecs);
  unitTests = lib.mapAttrs' (crate: drv: lib.nameValuePair "unit-${crate}" drv.tests.unit) apps;
  allUnitTestDrv = pkgs.runCommand "gtk-apps-rs-unit-all" { } ''
    ${lib.concatMapStringsSep "\n" (drv: ''test -e "${drv}"'') (builtins.attrValues unitTests)}
    touch "$out"
  '';
in
pkgs.symlinkJoin {
  name = "gtk-apps-rs-0.1.0";
  paths = builtins.attrValues apps;

  postBuild = ''
    for bin in ${lib.concatStringsSep " " allBins}; do
      test -x "$out/bin/$bin"
    done
  '';

  passthru = {
    inherit apps;
    cargoDepsArtifacts = gtkWorkspaces.desktopGtkArtifacts;
    tests = {
      unit = allUnitTestDrv;
    } // unitTests;
  };

  meta = {
    description = "Rust implementations of GTK4/libadwaita NixOS desktop apps";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
  };
}
