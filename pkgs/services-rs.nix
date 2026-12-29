# 常駐システム・ユーザーサービスおよび Windows 11 VM 制御群の Rust 実装。
# 6 つのドメイングループ (`passthru.groups.<name>`) を共有 cargoArtifacts 上で独立ビルドし、
# 1 領域の修正による全サービス再コンパイルを遮断しつつ互換の統合出力を提供する。
{
  pkgs,
  lib,
  fastCrane,
  libvirt,
  ...
}:

let
  srcDir = ../apps/services-rs;
  cargoLock = ../apps/services-rs/Cargo.lock;
  depsSrc = lib.cleanSourceWith {
    src = srcDir;
    name = "source";
    filter = path: type:
      builtins.baseNameOf path != "target" && lib.cleanSourceFilter path type;
  };
  fullSrc = lib.fileset.toSource {
    root = srcDir;
    fileset = lib.fileset.difference srcDir (lib.fileset.maybeMissing (srcDir + "/target"));
  };

  servicesDummySrc =
    if fastCrane.hasCrane then
      fastCrane.craneLib.mkDummySrc {
        src = depsSrc;
        inherit cargoLock;
      }
    else
      null;

  servicesArtifacts =
    if fastCrane.hasCrane then
      fastCrane.craneLib.buildDepsOnly {
        pname = "services-rs-deps";
        version = "0.1.0";
        dummySrc = servicesDummySrc;
        cargoTomlContents = ''
          [package]
          name = "services-rs-deps"
          version = "0.1.0"
        '';
        inherit cargoLock;
        cargoVendorDir = fastCrane.craneLib.vendorCargoDeps {
          inherit cargoLock;
        };
        cargoExtraArgs = "--locked --workspace";
        buildInputs = [ libvirt ];
        doCheck = false;
        installCargoArtifactsMode = "use-symlink";
        env = fastCrane.defaultFastRustEnv;
      }
    else
      null;

  noUiLddCheck = bins: ''
    for bin in ${lib.concatStringsSep " " bins}; do
      test -x "$out/bin/$bin"
      if ${pkgs.glibc.bin}/bin/ldd "$out/bin/$bin" | grep -qiE 'libQt6|libgtk-4|libpython'; then
        echo "$bin must not link Qt6, GTK4, or libpython" >&2
        exit 1
      fi
    done
  '';

  fullFallback =
    if !fastCrane.hasCrane then
      fastCrane.mkFastPackage {
        pname = "services-rs";
        version = "0.1.0";
        inherit depsSrc cargoLock;
        src = fullSrc;
        cargoExtraArgs = "--locked --workspace";
        cargoTestExtraArgs = "--locked --workspace";
        buildInputs = [ libvirt ];
        doInstallCheck = true;
        installCheckPhase = ''
          runHook preInstallCheck
          for bin in \
            nix-spotlight-mouse sunshine-tray tailscale-tray \
            win11-usb-tray win11-usb-switch win11-reboot-watch \
            win11-gpu win11-vfio win11-qemu-hook win11-gpu-hook-upgrade \
            win11-looking-glass win11-release-idle-sd win11-install-sd-handoff win11-prepare \
            fan-studio-daemon network-access-monitor outbound-monitor \
            steam-dual-gpu-defaults clipboard-tray bluetooth-agent-tray \
            global-menu blendfarm-server kdeconnectd-bin kdeconnect-cli-bin; do
            test -x "$out/bin/$bin"
          done
          ${noUiLddCheck [
            "blendfarm-server" "kdeconnectd-bin" "kdeconnect-cli-bin"
            "win11-gpu" "win11-vfio" "win11-qemu-hook" "win11-gpu-hook-upgrade"
            "win11-looking-glass" "win11-release-idle-sd" "win11-install-sd-handoff" "win11-prepare"
          ]}
          "$out/bin/win11-prepare" --help >/dev/null
          "$out/bin/win11-gpu-hook-upgrade" --check /a /a
          "$out/bin/blendfarm-server" --self-check
          export HOME="$TMPDIR/kc-home"
          mkdir -p "$HOME"
          "$out/bin/kdeconnectd-bin" --self-check
          runHook postInstallCheck
        '';
      }
    else
      null;

  mkGroup =
    {
      name,
      crateDirs,
      packages,
      bins,
      buildInputs ? [ ],
      extraInstallCheck ? "",
    }:
    let
      pkgFlags = lib.concatMapStringsSep " " (p: "-p ${p}") packages;
    in
    if fastCrane.hasCrane then
      fastCrane.mkFastPackage {
        pname = "services-rs-${name}";
        version = "0.1.0";
        src = fastCrane.mkMemberSrc {
          dummySrc = servicesDummySrc;
          realSrc = lib.fileset.toSource {
            root = srcDir;
            fileset = lib.fileset.difference
              (lib.fileset.unions (
                [ ../apps/services-rs/Cargo.toml ]
                ++ map (d: ../apps/services-rs/crates + "/${d}") crateDirs
              ))
              (lib.fileset.maybeMissing (srcDir + "/target"));
          };
          overlaySubdirs = [ "Cargo.toml" ] ++ map (d: "crates/${d}") crateDirs;
        };
        cargoArtifacts = servicesArtifacts;
        inherit cargoLock buildInputs;
        cargoExtraArgs = "--locked ${pkgFlags}";
        cargoTestExtraArgs = "--locked ${pkgFlags}";
        doInstallCheck = true;
        installCheckPhase = ''
          runHook preInstallCheck
          for bin in ${lib.concatStringsSep " " bins}; do
            test -x "$out/bin/$bin"
          done
          ${extraInstallCheck}
          runHook postInstallCheck
        '';
      }
    else
      fullFallback;

  groups = {
    kdeconnect = mkGroup {
      name = "kdeconnect";
      crateDirs = [ "kdeconnect-daemon" ];
      packages = [ "kdeconnect-daemon" ];
      bins = [ "kdeconnectd-bin" "kdeconnect-cli-bin" ];
      extraInstallCheck = ''
        ${noUiLddCheck [ "kdeconnectd-bin" "kdeconnect-cli-bin" ]}
        export HOME="$TMPDIR/kc-home"
        mkdir -p "$HOME"
        "$out/bin/kdeconnectd-bin" --self-check
      '';
    };
    steam = mkGroup {
      name = "steam";
      crateDirs = [ "steam-dual-gpu-defaults" ];
      packages = [ "steam-dual-gpu-defaults" ];
      bins = [ "steam-dual-gpu-defaults" ];
    };
    fan-studio = mkGroup {
      name = "fan-studio";
      crateDirs = [ "fan-studio-daemon" ];
      packages = [ "fan-studio-daemon" ];
      bins = [ "fan-studio-daemon" ];
    };
    win11 = mkGroup {
      name = "win11";
      crateDirs = [
        "win11-libvirt"
        "win11-vm"
        "win11-usb-tray"
        "win11-usb-switch"
        "win11-reboot-watch"
      ];
      packages = [
        "win11-libvirt"
        "win11-vm"
        "win11-usb-tray"
        "win11-usb-switch"
        "win11-reboot-watch"
      ];
      bins = [
        "win11-usb-tray"
        "win11-usb-switch"
        "win11-reboot-watch"
        "win11-gpu"
        "win11-vfio"
        "win11-qemu-hook"
        "win11-gpu-hook-upgrade"
        "win11-looking-glass"
        "win11-release-idle-sd"
        "win11-install-sd-handoff"
        "win11-prepare"
      ];
      buildInputs = [ libvirt ];
      extraInstallCheck = ''
        ${noUiLddCheck [
          "win11-gpu" "win11-vfio" "win11-qemu-hook" "win11-gpu-hook-upgrade"
          "win11-looking-glass" "win11-release-idle-sd" "win11-install-sd-handoff" "win11-prepare"
        ]}
        "$out/bin/win11-prepare" --help >/dev/null
        "$out/bin/win11-gpu-hook-upgrade" --check /a /a
      '';
    };
    desktop-trays = mkGroup {
      name = "desktop-trays";
      crateDirs = [
        "spotlight-mouse"
        "sunshine-tray"
        "tailscale-tray"
        "clipboard-tray"
        "bluetooth-agent-tray"
        "global-menu-daemon"
      ];
      packages = [
        "nix-spotlight-mouse"
        "sunshine-tray"
        "tailscale-tray"
        "clipboard-tray"
        "bluetooth-agent-tray"
        "global-menu-daemon"
      ];
      bins = [
        "nix-spotlight-mouse"
        "sunshine-tray"
        "tailscale-tray"
        "clipboard-tray"
        "bluetooth-agent-tray"
        "global-menu"
      ];
    };
    monitors = mkGroup {
      name = "monitors";
      crateDirs = [
        "network-access-monitor"
        "outbound-monitor"
        "blendfarm-server"
      ];
      packages = [
        "network-access-monitor"
        "outbound-monitor"
        "blendfarm-server"
      ];
      bins = [
        "network-access-monitor"
        "outbound-monitor"
        "blendfarm-server"
      ];
      extraInstallCheck = ''
        ${noUiLddCheck [ "blendfarm-server" ]}
        "$out/bin/blendfarm-server" --self-check
      '';
    };
  };

  allUnitTestDrv =
    if fastCrane.hasCrane then
      pkgs.runCommand "services-rs-unit-all" { } ''
        ${lib.concatMapStringsSep "\n" (drv: ''test -e "${drv.tests.unit}"'') (builtins.attrValues groups)}
        touch "$out"
      ''
    else
      fullFallback.tests.unit;
in
if fastCrane.hasCrane then
  pkgs.symlinkJoin {
    name = "services-rs-0.1.0";
    paths = builtins.attrValues groups;
    passthru = {
      inherit groups;
      cargoDepsArtifacts = servicesArtifacts;
      tests = {
        unit = allUnitTestDrv;
      } // lib.mapAttrs' (name: drv: lib.nameValuePair "unit-${name}" drv.tests.unit) groups;
    };
    meta = {
      description = "Rust implementations of custom NixOS system and desktop tray services";
      license = lib.licenses.mit;
      platforms = lib.platforms.linux;
    };
  }
else
  fullFallback // {
    passthru = (fullFallback.passthru or { }) // {
      inherit groups;
    };
  }
