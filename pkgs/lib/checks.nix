{ pkgs, mkHost ? null }:
let
  # アプリ本体や大きなサポートファイルをテスト用ソースへコピーしない。
  source = pkgs.lib.fileset.toSource {
    root = ../..;
    fileset = pkgs.lib.fileset.unions [
      ../../tests/test_package_update.py
      ../sources.json
      ../update-config.json
      (pkgs.lib.fileset.fileFilter (file: file.hasExt "nix") ../.)
    ];
  };

  lib = pkgs.lib;
  ringoDir = ../../desktop/ringo;
  targetDirs = lib.concatMap (sub:
    let
      base = ringoDir + "/${sub}";
    in
    lib.concatMap (name:
      let
        t = base + "/${name}/target";
      in
      lib.optional (builtins.pathExists t) t)
      (builtins.attrNames (builtins.readDir base)))
    [ "apps" "shell" "extensions" ];

  excludedDirs =
    targetDirs
    ++ lib.optional (builtins.pathExists (ringoDir + "/apps/target")) (ringoDir + "/apps/target")
    ++ lib.optional (builtins.pathExists (ringoDir + "/apps/ringo-tour/screenshots")) (ringoDir + "/apps/ringo-tour/screenshots")
    ++ lib.optional (builtins.pathExists (ringoDir + "/wallpapers")) (ringoDir + "/wallpapers");

  contractsSource = lib.fileset.toSource {
    root = ../..;
    fileset =
      if excludedDirs == [ ] then
        ringoDir
      else
        lib.fileset.difference ringoDir (lib.fileset.unions excludedDirs);
  };
  ringoKernelV5Source = pkgs.lib.fileset.toSource {
    root = ../..;
    fileset = pkgs.lib.fileset.unions [
      ../linux-ringo/source.json
      ../linux-ringo/patches/0001-linux7.4-bore-7.0.6.patch
      ../linux-ringo/patches/0002-ringo-btrtl-fallback-fix.patch
      ../linux-ringo/build-gpucc.py
      ../linux-ringo/update-kernel.py
      ../../tests/test_kernel_auto_update.py
    ];
  };
in
rec {
  ringo-bore-rs = pkgs.runCommand "ringo-kernel-v5-check" {
    nativeBuildInputs = [ pkgs.python3 pkgs.git ];
  } ''
    cp -r ${ringoKernelV5Source} work
    chmod -R u+w work
    cd work
    python3 - <<'PY'
    import json
    from pathlib import Path
    meta = json.loads(Path("pkgs/linux-ringo/source.json").read_text(encoding="utf-8"))
    assert meta["localVersion"] == "-ringo5", meta
    assert not Path("pkgs/linux-ringo/c").exists(), "legacy c/ directory still present"
    assert Path("pkgs/linux-ringo/patches/0001-linux7.4-bore-7.0.6.patch").is_file()
    assert Path("pkgs/linux-ringo/patches/0002-ringo-btrtl-fallback-fix.patch").is_file()
    PY
    python3 -m py_compile pkgs/linux-ringo/build-gpucc.py pkgs/linux-ringo/update-kernel.py
    python3 -m unittest discover -s tests -p 'test_kernel_auto_update.py' -v
    touch "$out"
  '';
  ringo-core-c = ringo-bore-rs;

  steam-lossless-dll = pkgs.runCommand "steam-lossless-dll-check" {
    nativeBuildInputs = [ pkgs.python3 ];
    STEAM_DUAL_GPU_BIN = "${pkgs.localPackages.steam-dual-gpu}/bin/steam-dual-gpu";
  } ''
    mkdir -p work/tests
    cp ${../../tests/test_steam_lossless_dll.py} work/tests/test_steam_lossless_dll.py
    cd work
    export PYTHONDONTWRITEBYTECODE=1
    python3 -m unittest discover -s tests -p 'test_steam_lossless_dll.py' -v
    touch "$out"
  '';

  package-maintenance = pkgs.runCommand "custom-package-maintenance-check" {
    nativeBuildInputs = [ pkgs.python3 ];
    PACKAGE_UPDATE_BIN = "${pkgs.localPackages.package-update-rs}/bin/package-update";
    exportedPackageNames = builtins.toJSON (builtins.attrNames pkgs.localPackages);
  } ''
    cp -r ${source}/. work
    chmod -R u+w work
    cd work
    export PYTHONDONTWRITEBYTECODE=1
    python3 -m unittest discover -s tests -p 'test_package_update.py' -v
    "$PACKAGE_UPDATE_BIN" --root . validate
    "$PACKAGE_UPDATE_BIN" --root . list --json > packages.json
    python3 - <<'PY'
    import json
    import os
    from pathlib import Path
    listed = sorted(item["name"] for item in json.loads(Path("packages.json").read_text()))
    exported = json.loads(os.environ["exportedPackageNames"])
    assert listed == exported, f"Package inventory differs from Nix exports: {listed} != {exported}"
    PY
    bash -n ${../../update.sh}
    touch "$out"
  '';

  ringo-contracts = pkgs.runCommand "ringo-contracts-check" {
    nativeBuildInputs = [ pkgs.python3 ];
    RINGO_BUILD_TOOL = "${pkgs.localPackages.ringo-tools-rs}/bin/ringo-build-tool";
  } ''
    cp -r ${contractsSource}/. work
    chmod -R u+w work
    cd work

    # 1. Zero Python files under desktop/ringo/.
    py_files="$(find desktop/ringo -name '*.py')"
    if [ -n "$py_files" ]; then
      echo "Unexpected Python files under desktop/ringo/:" >&2
      echo "$py_files" >&2
      exit 1
    fi

    # 2. Zero stale macos-appearance-apply or org.gnome.shell.extensions.* outside docs/ and target/.
    #    Exclude the intentional legacy compatibility/validation reference:
    #      - desktop/ringo/shell/ringo-tools-rs/src/dconf_check.rs (legacy user-theme ban)
    stale_refs="$(grep -rn --exclude-dir=docs --exclude-dir=target -E 'macos-appearance-apply|org\.gnome\.shell\.extensions\.' desktop/ringo \
      | grep -vE '^desktop/ringo/shell/ringo-tools-rs/src/dconf_check\.rs:' || true)"
    if [ -n "$stale_refs" ]; then
      echo "Stale legacy identifier found under desktop/ringo/" >&2
      echo "$stale_refs" >&2
      exit 1
    fi

    # 3. tokens.json matches palette.js & frozen-assets.json has 3 frozen entries.
    python3 - <<'PY'
    import json
    import re
    from pathlib import Path

    tokens = json.loads(Path("desktop/ringo/ui/tokens.json").read_text())
    palette = Path("desktop/ringo/extensions/ringo-desktop/lib/glass/palette.js").read_text()

    def parse_arr(name):
        m = re.search(rf"export const {name}\s*=\s*\[([^\]]+)\]", palette)
        assert m, f"missing {name} in palette.js"
        return [int(x.strip()) for x in m.group(1).split(",")]

    def parse_border(variant):
        m = re.search(rf"{variant}:\s*Object\.freeze\(\[([^\]]+)\]\)", palette)
        assert m, f"missing WINDOW_BORDER.{variant} in palette.js"
        return [float(x.strip()) for x in m.group(1).split(",")]

    assert parse_arr("GLASS_RGB") == tokens["colors"]["dark"]["glassRgb"]
    assert parse_arr("BAR_RGB") == tokens["colors"]["dark"]["barRgb"]
    assert parse_arr("GLASS_RGB_LIGHT") == tokens["colors"]["light"]["glassRgb"]
    assert parse_arr("BAR_RGB_LIGHT") == tokens["colors"]["light"]["barRgb"]
    assert parse_border("dark") == tokens["colors"]["dark"]["windowBorder"]
    assert parse_border("light") == tokens["colors"]["light"]["windowBorder"]

    def rgb_hex(rgb):
        return "#{:02x}{:02x}{:02x}".format(*rgb)

    assert rgb_hex(tokens["colors"]["dark"]["glassRgb"]) == tokens["colors"]["dark"]["glassHex"]
    assert rgb_hex(tokens["colors"]["light"]["glassRgb"]) == tokens["colors"]["light"]["glassHex"]

    frozen = json.loads(Path("desktop/ringo/ui/frozen-assets.json").read_text())
    assert sorted(frozen.keys()) == ["gtk", "icons", "sound"], list(frozen.keys())
    for k, v in frozen.items():
        assert v.get("policy") == "frozen", f"{k} policy != frozen"
        assert v.get("owner") and v.get("repo") and v.get("rev") and v.get("hash"), f"{k} incomplete"
    print("tokens.json & frozen-assets.json OK")
    PY

    # 4. ringo-build-tool audit-core succeeds on repo snapshot.
    "$RINGO_BUILD_TOOL" audit-core .

    touch "$out"
  '';

  ringo-schemas = pkgs.localPackages.ringo-schemas;
  ringo-tools-rs = pkgs.localPackages.ringo-tools-rs;
} // lib.optionalAttrs (mkHost != null) {
  host-schema-compat =
    let
      kernelSource = builtins.fromJSON (builtins.readFile ../linux-ringo/source.json);
      expectedKernelModDirVersion = "${kernelSource.version}${kernelSource.localVersion}";
      hostV10 = (mkHost { hostDir = ../../tests/fixtures/hosts/v1_0_minimal; }).nixosConfigurations.ringo.config;
      hostDualUefi = (mkHost { hostDir = ../../tests/fixtures/hosts/v1_3_dualboot_uefi; }).nixosConfigurations.ringo.config;
      hostBiosAdmin = (mkHost { hostDir = ../../tests/fixtures/hosts/v1_3_bios_separate_admin; }).nixosConfigurations.ringo.config;
      hostSpWs = (mkHost { hostDir = ../../tests/fixtures/hosts/v1_3_sp_workstation; }).nixosConfigurations.ringo-sp.config;

      summarize = name: cfg: {
        inherit name;
        toplevelDrv = builtins.unsafeDiscardStringContext cfg.system.build.toplevel.drvPath;
        failedAssertions = map (a: a.message) (builtins.filter (a: !a.assertion) cfg.assertions);
        kernelModDirVersion = cfg.boot.kernelPackages.kernel.modDirVersion;
        kernelUseGpucc = cfg.boot.kernelPackages.kernel.passthru.useGpucc or false;
        nixPackageName = cfg.nix.package.pname or cfg.nix.package.name;
        systemdBoot = cfg.boot.loader.systemd-boot.enable;
        grubEnable = cfg.boot.loader.grub.enable;
        efiSupport = cfg.boot.loader.grub.efiSupport;
        grubDevice = cfg.boot.loader.grub.device;
        osProber = cfg.boot.loader.grub.useOSProber;
        efiSysMountPoint = cfg.boot.loader.efi.efiSysMountPoint or null;
        defaultLocale = cfg.i18n.defaultLocale;
        spModeEnabled = cfg.ringo.spMode.enable;
        normalUsers = builtins.attrNames (lib.filterAttrs (_: u: u.isNormalUser) cfg.users.users);
        hasHello = builtins.any (p: (p.pname or p.name or "") == "hello") cfg.environment.systemPackages;
        allowedTCPPorts = cfg.networking.firewall.allowedTCPPorts;
        hasMountData = cfg.fileSystems ? "/mnt/data";
      };

      summaryJson = builtins.toJSON {
        v1_0_minimal = summarize "v1_0_minimal" hostV10;
        v1_3_dualboot_uefi = summarize "v1_3_dualboot_uefi" hostDualUefi;
        v1_3_bios_separate_admin = summarize "v1_3_bios_separate_admin" hostBiosAdmin;
        v1_3_sp_workstation = summarize "v1_3_sp_workstation" hostSpWs;
      };
    in
    pkgs.runCommand "ringo-host-schema-compat-check" {
      nativeBuildInputs = [ pkgs.python3 ];
      passAsFile = [ "summaryJson" ];
      inherit summaryJson expectedKernelModDirVersion;
    } ''
      python3 - "$summaryJsonPath" <<'PY'
      import json
      import os
      import sys
      from pathlib import Path

      data = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
      expected_kernel = os.environ["expectedKernelModDirVersion"]
      for name, item in data.items():
          assert item["failedAssertions"] == [], f"{name}: failed assertions: {item['failedAssertions']}"
          assert item["kernelModDirVersion"] == expected_kernel, f"{name}: wrong kernel: {item['kernelModDirVersion']} != {expected_kernel}"
          assert item["kernelUseGpucc"] is False, f"{name}: thin host kernel must not use gpucc by default"
          assert item["nixPackageName"] == "rnix", f"{name}: wrong nix.package: {item['nixPackageName']}"
          assert item["toplevelDrv"].endswith(".drv"), f"{name}: invalid drvPath: {item['toplevelDrv']}"

      v10 = data["v1_0_minimal"]
      assert "legacyuser" in v10["normalUsers"], v10
      assert v10["systemdBoot"] is True, v10
      assert v10["spModeEnabled"] is False, v10

      dual = data["v1_3_dualboot_uefi"]
      assert "taro" in dual["normalUsers"], dual
      assert dual["grubEnable"] is True, dual
      assert dual["efiSupport"] is True, dual
      assert dual["osProber"] is True, dual
      assert dual["efiSysMountPoint"] == "/boot/efi", dual
      assert dual["hasHello"] is True, dual

      bios = data["v1_3_bios_separate_admin"]
      assert "alice" in bios["normalUsers"] and "sysadmin" in bios["normalUsers"], bios
      assert bios["grubEnable"] is True, bios
      assert bios["grubDevice"] == "/dev/vda", bios
      assert bios["defaultLocale"] == "en_US.UTF-8", bios

      sp = data["v1_3_sp_workstation"]
      assert "builder" in sp["normalUsers"], sp
      assert sp["spModeEnabled"] is True, sp
      assert 8080 in sp["allowedTCPPorts"], sp
      assert sp["hasMountData"] is True, sp
      print("host-schema-compat: all 4 host fixtures verified.")
      PY
      touch "$out"
    '';
}
