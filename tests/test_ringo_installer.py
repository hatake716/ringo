"""Unit and Nix evaluation tests for the Ringo terminal installer and host parameterization."""

import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
INSTALLER_CRATE = REPO_ROOT / "apps" / "ringo-installer-rs"


def expected_kernel_mod_dir_version() -> str:
    data = json.loads((REPO_ROOT / "pkgs" / "linux-ringo" / "source.json").read_text(encoding="utf-8"))
    return f"{data['version']}{data['localVersion']}"


class RingoInstallerTests(unittest.TestCase):
    def test_cargo_unit_tests_pass(self) -> None:
        proc = subprocess.run(
            ["cargo", "test", "--offline"],
            cwd=INSTALLER_CRATE,
            capture_output=True,
            text=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + "\n" + proc.stderr)

    def test_install_config_nix_defaults_and_overrides(self) -> None:
        # 1. Missing ringo-install.json defaults to ringo / Asia/Tokyo / jp106 / UEFI,
        #    while explicit defaultUserName = "takeshi" preserves private dev host default.
        expr_default = f"""
        let
          nixpkgs = builtins.getFlake "{REPO_ROOT}";
          lib = nixpkgs.inputs.nixpkgs.lib;
        in {{
          publicDefault = import {REPO_ROOT}/lib/install-config.nix {{ inherit lib; configPath = null; }};
          devDefault = import {REPO_ROOT}/lib/install-config.nix {{ inherit lib; configPath = null; defaultUserName = "takeshi"; }};
        }}
        """
        proc = subprocess.run(
            ["nix", "eval", "--impure", "--json", "--expr", expr_default],
            capture_output=True,
            text=True,
            check=True,
        )
        both = json.loads(proc.stdout)
        cfg = both["publicDefault"]
        self.assertFalse(cfg["isInstalledHost"])
        self.assertEqual(cfg["userName"], "ringo")
        self.assertTrue(cfg["userIsAdmin"])
        self.assertIsNone(cfg["adminName"])
        self.assertFalse(cfg["separateAdminUser"])
        self.assertEqual(cfg["defaultLocale"], "ja_JP.UTF-8")
        self.assertEqual(cfg["xkbLayout"], "jp")
        self.assertEqual(cfg["consoleKeyMap"], "jp106")
        self.assertEqual(cfg["bootMode"], "uefi")
        self.assertFalse(cfg["dualBoot"])
        self.assertEqual(cfg["efiMountPoint"], "/boot")
        self.assertEqual(both["devDefault"]["userName"], "takeshi")

        # 2. Separate admin + English + US keyboard + BIOS GRUB + Dual-Boot
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "ringo-install.json"
            p.write_text(
                json.dumps(
                    {
                        "schemaVersion": 1,
                        "hostName": "ringo-test",
                        "language": "en",
                        "keyboardLayout": "us",
                        "timeZone": "America/New_York",
                        "region": "US",
                        "regionLocale": "en_US.UTF-8",
                        "userName": "alice",
                        "userIsAdmin": False,
                        "adminName": "sysadmin",
                        "bootMode": "bios",
                        "grubDevice": "/dev/vda",
                        "dualBoot": True,
                    }
                ),
                encoding="utf-8",
            )
            expr_custom = f"""
            let
              nixpkgs = builtins.getFlake "{REPO_ROOT}";
              lib = nixpkgs.inputs.nixpkgs.lib;
            in import {REPO_ROOT}/lib/install-config.nix {{ inherit lib; configPath = {p}; }}
            """
            proc2 = subprocess.run(
                ["nix", "eval", "--impure", "--json", "--expr", expr_custom],
                capture_output=True,
                text=True,
                check=True,
            )
            cfg2 = json.loads(proc2.stdout)
            self.assertTrue(cfg2["isInstalledHost"])
            self.assertEqual(cfg2["userName"], "alice")
            self.assertFalse(cfg2["userIsAdmin"])
            self.assertEqual(cfg2["adminName"], "sysadmin")
            self.assertTrue(cfg2["separateAdminUser"])
            self.assertEqual(cfg2["defaultLocale"], "en_US.UTF-8")
            self.assertEqual(cfg2["xkbLayout"], "us")
            self.assertEqual(cfg2["xkbModel"], "pc105")
            self.assertEqual(cfg2["consoleKeyMap"], "us")
            self.assertEqual(cfg2["supportedLocales"], ["all"])
            self.assertEqual(cfg2["bootMode"], "bios")
            self.assertEqual(cfg2["grubDevice"], "/dev/vda")
            self.assertTrue(cfg2["dualBoot"])
            self.assertEqual(cfg2["efiMountPoint"], "/boot/efi")

        # 3. Verify modules/boot.nix switches cleanly between single-OS systemd-boot and dual-boot GRUB+os-prober
        expr_boot = f"""
        let
          f = builtins.getFlake "{REPO_ROOT}";
          single = f.nixosConfigurations.ringo.config.boot.loader;
          dualUefi = f.inputs.nixpkgs.lib.nixosSystem {{
            specialArgs = {{
              ringoInstall = (import {REPO_ROOT}/lib/install-config.nix {{
                lib = f.inputs.nixpkgs.lib;
                configPath = null;
              }}) // {{
                isInstalledHost = true;
                bootMode = "uefi";
                dualBoot = true;
                efiMountPoint = "/boot/efi";
                grubDevice = null;
              }};
            }};
            modules = [
              {{ nixpkgs.hostPlatform = "x86_64-linux"; nixpkgs.config.allowUnfree = true; nixpkgs.overlays = [ (import {REPO_ROOT}/pkgs/overlay.nix) ]; }}
              {REPO_ROOT}/modules/ringo-profile.nix
              {REPO_ROOT}/modules/boot.nix
            ];
          }};
          db = dualUefi.config.boot.loader;
        in {{
          singleSystemd = single.systemd-boot.enable;
          singleGrub = single.grub.enable;
          singleTimeout = single.timeout;
          dualSystemd = db.systemd-boot.enable;
          dualGrub = db.grub.enable;
          dualEfiSupport = db.grub.efiSupport;
          dualOsProber = db.grub.useOSProber;
          dualEfiMp = db.efi.efiSysMountPoint;
          dualTimeout = db.timeout;
          dualNtfs = dualUefi.config.boot.supportedFilesystems.ntfs or false;
        }}
        """
        proc_boot = subprocess.run(
            ["nix", "eval", "--impure", "--json", "--expr", expr_boot],
            capture_output=True,
            text=True,
            check=True,
        )
        b = json.loads(proc_boot.stdout)
        self.assertTrue(b["singleSystemd"])
        self.assertFalse(b["singleGrub"])
        self.assertEqual(b["singleTimeout"], 1)
        self.assertFalse(b["dualSystemd"])
        self.assertTrue(b["dualGrub"])
        self.assertTrue(b["dualEfiSupport"])
        self.assertTrue(b["dualOsProber"])
        self.assertEqual(b["dualEfiMp"], "/boot/efi")
        self.assertEqual(b["dualTimeout"], 5)
        self.assertTrue(b["dualNtfs"])

    def test_dry_run_generates_valid_nix_compatible_sp_overrides(self) -> None:
        # Build installer binary via Nix and exercise the unified 8-step flow in --dry-run
        build = subprocess.run(
            ["nix", "build", "--no-link", "--no-update-lock-file", "--print-out-paths", f"{REPO_ROOT}#ringo-installer-rs"],
            capture_output=True,
            text=True,
            check=True,
        )
        bin_path = Path(build.stdout.strip()) / "bin" / "ringo-installer"
        self.assertTrue(bin_path.is_file())

        # Empty disk #2 (/dev/sda): single-OS erase install with clean standard sp-mode-overrides.json
        ver_proc = subprocess.run(
            [str(bin_path), "--version"],
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("1.5.10", ver_proc.stdout)

        cpu_proc = subprocess.run(
            [str(bin_path), "--check-cpu"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertIn(cpu_proc.returncode, (0, 1))
        self.assertIn("Status:", cpu_proc.stdout)

        # Steps: 1=Lang(1) 2=KB(1) 3=Net(1) 4=TZ(1) 5=Region(1) 6=User(taro) 7=Admin(1)+PW 8=Disk(2:/dev/sda) 9=Confirm(1)
        stdin_empty = "1\n1\n1\n1\n1\ntaro\n1\npass1234\npass1234\n2\n1\n\n"
        res_empty = subprocess.run(
            [str(bin_path), "--dry-run"],
            input=stdin_empty,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("linux-ringo", res_empty.stdout)
        self.assertIn("7.4 v5", res_empty.stdout)
        self.assertIn("7.4.0-ringo5", res_empty.stdout)
        self.assertIn("BORE 7.0.6", res_empty.stdout)
        self.assertIn("PREEMPT_LAZY", res_empty.stdout)
        self.assertNotIn("v4-gpucc", res_empty.stdout)
        self.assertNotIn("x86-64-v3", res_empty.stdout)
        self.assertNotIn("BORE-RS", res_empty.stdout)
        self.assertNotIn("ThinLTO", res_empty.stdout)
        self.assertIn("ネットワーク導入", res_empty.stdout)
        if Path("/sys/firmware/efi").exists():
            self.assertIn("1022 MiB", res_empty.stdout)
            self.assertIn("1024 MiB", res_empty.stdout)
        sp_file = Path("/tmp/ringo-installer-dry-run/sp-mode-overrides.json")
        data = json.loads(sp_file.read_text(encoding="utf-8"))
        self.assertFalse(data["spModeEnabled"])
        self.assertEqual(data["settings"]["amdDualGpu"]["gpuVendor"], "auto")
        self.assertFalse(data["features"]["heavyFlatpakApps"])
        self.assertNotIn("com.adobe.Reader", data["settings"]["heavyFlatpakApps"]["apps"])
        self.assertNotIn("md.obsidian.Obsidian", data["settings"]["heavyFlatpakApps"]["apps"])
        self.assertNotIn("com.vscodium.codium", data["settings"]["heavyFlatpakApps"]["apps"])
        self.assertFalse(data["features"]["extraStorage"])
        self.assertFalse(data["features"]["wifiDisabledDesktopNet"])
        hi_mem = data["settings"]["highMemoryTuning"]
        self.assertFalse(hi_mem["autoOptimiseStore"])
        self.assertFalse(hi_mem["autoPrebuildEnable"])
        self.assertTrue(hi_mem["nixKeepOutputs"])
        self.assertEqual(hi_mem["nixCores"], 4)
        self.assertEqual(hi_mem["nixMaxJobs"], "4")
        self.assertEqual(hi_mem["swappiness"], 80)
        self.assertEqual(hi_mem["thpMode"], "madvise")
        self.assertFalse(hi_mem["tmpUseZram"])
        self.assertEqual(hi_mem["vfsCachePressure"], 100)
        self.assertEqual(hi_mem["watermarkScaleFactor"], 50)
        inst_file = Path("/tmp/ringo-installer-dry-run/ringo-install.json")
        inst = json.loads(inst_file.read_text(encoding="utf-8"))
        self.assertFalse(inst["dualBoot"])
        self.assertFalse(Path("/tmp/ringo-installer-dry-run/.ringo-upstream.json").exists())
        thin_flake = Path("/tmp/ringo-installer-dry-run/flake.nix").read_text(encoding="utf-8")
        self.assertIn('github:hatake716/ringo/stable', thin_flake)
        self.assertIn('ringo.lib.mkHost', thin_flake)
        local_nix = Path("/tmp/ringo-installer-dry-run/local.nix").read_text(encoding="utf-8")
        self.assertIn("{ config, lib, pkgs, ... }:", local_nix)
        flatpak_json = json.loads(Path("/tmp/ringo-installer-dry-run/flatpak-apps.json").read_text(encoding="utf-8"))
        self.assertEqual(flatpak_json["schemaVersion"], 1)
        self.assertEqual(flatpak_json["userApps"], [])
        self.assertEqual(flatpak_json["systemApps"], [])

        # Test existing-data disk #1 (/dev/nvme0n1):
        # (a) Choose 1 (Free partition / Dual-Boot) -> 1 (Unallocated space) -> 1 (Start)
        stdin_dual_gap = "1\n1\n1\n1\n1\ntaro\n1\npass1234\npass1234\n1\n1\n1\n1\n\n"
        subprocess.run(
            [str(bin_path), "--dry-run"],
            input=stdin_dual_gap,
            capture_output=True,
            text=True,
            check=True,
        )
        inst_dual = json.loads(Path("/tmp/ringo-installer-dry-run/ringo-install.json").read_text(encoding="utf-8"))
        self.assertTrue(inst_dual["dualBoot"])
        if inst_dual["bootMode"] == "uefi":
            self.assertEqual(inst_dual["efiMountPoint"], "/boot/efi")

        # (b) Choose 1 (Free partition / Dual-Boot) -> 2 (Existing unformatted partition p4) -> 1 (Start)
        stdin_dual_part = "1\n1\n1\n1\n1\ntaro\n1\npass1234\npass1234\n1\n1\n2\n1\n\n"
        subprocess.run(
            [str(bin_path), "--dry-run"],
            input=stdin_dual_part,
            capture_output=True,
            text=True,
            check=True,
        )
        inst_part = json.loads(Path("/tmp/ringo-installer-dry-run/ringo-install.json").read_text(encoding="utf-8"))
        self.assertTrue(inst_part["dualBoot"])

        # (c) Choose 2 (Erase entire disk) on existing-data disk #1 -> 1 (Start)
        stdin_erase = "1\n1\n1\n1\n1\ntaro\n1\npass1234\npass1234\n1\n2\n1\n\n"
        subprocess.run(
            [str(bin_path), "--dry-run"],
            input=stdin_erase,
            capture_output=True,
            text=True,
            check=True,
        )
        inst_erase = json.loads(Path("/tmp/ringo-installer-dry-run/ringo-install.json").read_text(encoding="utf-8"))
        self.assertFalse(inst_erase["dualBoot"])

    def test_standard_base_includes_chromium_and_ai_agents(self) -> None:
        expr = f"""
        let
          f = builtins.getFlake "{REPO_ROOT}";
          cfg = f.nixosConfigurations.ringo-8gb.config;
          spCfg = f.nixosConfigurations.ringo-sp.config;
        in {{
          pkgs = map (p: p.pname or p.name or "") cfg.environment.systemPackages;
          hasTourService = cfg.systemd.user.services ? ringo-tour-firstboot;
          flatpakDeclared = builtins.fromJSON cfg.environment.etc."ringo/flatpak-declared.json".text;
          hmExecStartPre = builtins.map (s: s.serviceConfig.ExecStartPre or []) (
            builtins.attrValues (
              f.inputs.nixpkgs.lib.filterAttrs (n: _: f.inputs.nixpkgs.lib.hasPrefix "home-manager-" n) cfg.systemd.services
            )
          );
          ringo8gbFailedAssertions = map (a: a.message) (builtins.filter (a: !a.assertion) cfg.assertions);
          ringoSpFailedAssertions = map (a: a.message) (builtins.filter (a: !a.assertion) spCfg.assertions);
        }}
        """
        proc = subprocess.run(
            ["nix", "eval", "--impure", "--json", "--expr", expr],
            capture_output=True,
            text=True,
            check=True,
        )
        res = json.loads(proc.stdout)
        names = res["pkgs"]
        self.assertEqual(res["ringo8gbFailedAssertions"], [])
        self.assertEqual(res["ringoSpFailedAssertions"], [])
        self.assertTrue(res["hasTourService"], "ringo-tour-firstboot systemd user service missing")
        self.assertTrue(res["hmExecStartPre"], "Expected home-manager-<user> systemd service(s)")
        for pre_list in res["hmExecStartPre"]:
            joined_pre = " ".join(pre_list)
            self.assertIn("mkdir -p", joined_pre)
            self.assertIn(".local/state/nix/profiles", joined_pre)
            self.assertIn(".local/state/home-manager/gcroots", joined_pre)
        for prefix in [
            "chromium-",
            "vscodium-ringo",
            "codex",
            "claude-code",
            "antigravity-cli",
            "chatgpt-",
            "claude-desktop",
            "antigravity-hub-",
            "ringo-tour-rs",
            "nixos-youtube-desktop-rs",
            "nixos-google-photos-rs",
            "nixos-google-maps-rs",
            "nixos-google-calendar-rs",
            "nixos-kindle-rs",
        ]:
            self.assertTrue(
                any(n == prefix or n.startswith(prefix) for n in names),
                f"Expected initial base app matching '{prefix}' in ringo-8gb systemPackages",
            )

        fp = res["flatpakDeclared"]
        expected_base_user_apps = {
            "com.adobe.Reader",
            "com.github.jeromerobert.pdfarranger",
            "com.github.xournalpp.xournalpp",
            "com.google.Chrome",
            "md.obsidian.Obsidian",
            "org.kde.ark",
            "org.libreoffice.LibreOffice",
            "org.videolan.VLC",
        }
        self.assertEqual(set(fp["effectiveUserApps"]), expected_base_user_apps)
        self.assertEqual(fp["effectiveSystemApps"], ["org.adishatz.Screenshot"])

    def test_netinstall_iso_configuration_is_slim_and_cache_ready(self) -> None:
        # Confirm netinstall ISO drops offline preseed, uses rnix(gitMinimal), disables mesa/docs/memtest,
        # enables zramSwap & Ringo binary cache, and removes mkInstalledRef from flake/lib.
        self.assertNotIn("mkInstalledRef", (REPO_ROOT / "lib" / "mk-host.nix").read_text(encoding="utf-8"))
        self.assertNotIn("ringo8gbInstalled", (REPO_ROOT / "flake.nix").read_text(encoding="utf-8"))

        installer_meta = subprocess.run(
            [
                "nix",
                "eval",
                "--json",
                "--no-update-lock-file",
                "--apply",
                """c: {
                  nixPkg = c.nix.package.pname or c.nix.package.name;
                  channelEnable = c.nix.channel.enable;
                  graphicsEnable = c.hardware.graphics.enable;
                  zramEnable = c.zramSwap.enable;
                  storeContentsCount = builtins.length c.isoImage.storeContents;
                  extraSubstituters = c.nix.settings.extra-substituters;
                  extraTrustedKeys = c.nix.settings.extra-trusted-public-keys;
                  httpConnections = c.nix.settings.http-connections;
                  initrdMods = c.boot.initrd.availableKernelModules;
                  kernelModDirVersion = c.boot.kernelPackages.kernel.modDirVersion;
                  registryKeys = builtins.attrNames c.nix.registry;
                  memtestEnable = c.boot.loader.grub.memtest86.enable;
                  gitEnable = c.programs.git.enable;
                  timesyncdEnable = c.services.timesyncd.enable;
                  docEnable = c.documentation.enable;
                  hasFlakeSrcEtc = c.environment.etc ? "ringo-installer/flake-src";
                  hasFlakeInputsEtc = c.environment.etc ? "ringo-installer/flake-inputs.env";
                  installerPkgVersion = c.nix.package.version or "";
                }""",
                f"{REPO_ROOT}#nixosConfigurations.ringo-installer.config",
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        imeta = json.loads(installer_meta.stdout)
        self.assertEqual(imeta["nixPkg"], "rnix")
        self.assertFalse(imeta["channelEnable"])
        self.assertFalse(imeta["graphicsEnable"])
        self.assertTrue(imeta["zramEnable"])
        # Only config.system.build.toplevel should be in isoImage.storeContents (no preseeded offline closures)
        self.assertEqual(imeta["storeContentsCount"], 1)
        self.assertIn(
            "https://github.com/hatake716/ringo/releases/download/nix-cache",
            imeta["extraSubstituters"],
        )
        self.assertIn(
            "ringo-cache-1:TxVMv+0+vwiJc53NRkX8wsuT8vz7XOYOiZPqjZD3FUo=",
            imeta["extraTrustedKeys"],
        )
        self.assertEqual(imeta["httpConnections"], 10)
        self.assertEqual(imeta["kernelModDirVersion"], expected_kernel_mod_dir_version())
        self.assertEqual(imeta["registryKeys"], [])
        self.assertFalse(imeta["memtestEnable"])
        self.assertFalse(imeta["gitEnable"])
        self.assertTrue(imeta["timesyncdEnable"])
        self.assertFalse(imeta["docEnable"])
        self.assertFalse(imeta["hasFlakeSrcEtc"])
        self.assertFalse(imeta["hasFlakeInputsEtc"])

        # Confirm disabled enterprise RAID/SAS modules are excluded while boot essentials remain
        initrd_mods = imeta["initrdMods"]
        self.assertNotIn("hpsa", initrd_mods)
        self.assertNotIn("mptspi", initrd_mods)
        self.assertIn("usb_storage", initrd_mods)
        self.assertIn("virtio_blk", initrd_mods)

        # Confirm installer runtime wrapper uses gitMinimal (no python3 dependency in rnix)
        rnix_build = subprocess.run(
            [
                "nix",
                "build",
                "--no-link",
                "--no-update-lock-file",
                "--print-out-paths",
                f"{REPO_ROOT}#nixosConfigurations.ringo-installer.config.nix.package",
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        rnix_reqs = subprocess.run(
            ["nix-store", "-q", "--requisites", rnix_build.stdout.strip()],
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        self.assertIn("git-minimal", rnix_reqs)
        self.assertNotIn("python3-3.", rnix_reqs)

        # Confirm curated x86-64 PC firmware keeps Wi-Fi / Intel / AMD KMS and drops ARM / DC / NVIDIA blobs
        fw_build = subprocess.run(
            [
                "nix",
                "build",
                "--no-link",
                "--no-update-lock-file",
                "--print-out-paths",
                f"{REPO_ROOT}#nixosConfigurations.ringo-installer.config.hardware.firmware",
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        fw_out = Path(fw_build.stdout.strip())
        pc_fw = fw_out / "lib" / "firmware"
        self.assertTrue(pc_fw.is_dir(), f"lib/firmware missing in {fw_out}")
        fw_reqs = subprocess.run(
            ["nix-store", "-q", "--requisites", str(fw_out)],
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        self.assertIn("ringo-installer-pc-firmware-zstd", fw_reqs)
        self.assertNotIn("linux-firmware-", fw_reqs)
        for expected_rel in ["intel/iwlwifi", "ath11k", "mediatek", "rtw89", "amdgpu", "i915"]:
            self.assertTrue((pc_fw / expected_rel).exists(), f"missing curated firmware: {expected_rel}")
        for dropped_rel in ["qcom", "nvidia", "mellanox", "mrvl"]:
            self.assertFalse((pc_fw / dropped_rel).exists(), f"unexpected bloated firmware: {dropped_rel}")

        # Confirm installer invokes SSD direct netinstall (--store local?root=/mnt) without --flake-src
        # and propagates selected locale (LANG/LC_ALL) for RNIX localized error diagnostics.
        system_rs = (INSTALLER_CRATE / "src" / "system.rs").read_text(encoding="utf-8")
        self.assertIn('"--no-channel-copy"', system_rs)
        self.assertIn('"local?root=/mnt"', system_rs)
        self.assertIn('"--store"', system_rs)
        self.assertIn('install_locale = if ja { "ja_JP.UTF-8" } else { "en_US.UTF-8" }', system_rs)
        self.assertIn('.env("LC_ALL", install_locale)', system_rs)
        self.assertTrue(
            (REPO_ROOT / "apps" / "rnix-rs" / "snix" / "cli" / "rnix" / "src" / "diagnostics.rs").is_file()
        )
        iso_nix = (REPO_ROOT / "installer" / "iso.nix").read_text(encoding="utf-8")
        self.assertNotIn("--flake-src", iso_nix)
        self.assertNotIn("preseededStorePaths", iso_nix)


if __name__ == "__main__":
    unittest.main()
