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
        # Build installer binary via Nix and exercise the unified 7-step flow in --dry-run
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
        self.assertIn("1.4.5", ver_proc.stdout)

        cpu_proc = subprocess.run(
            [str(bin_path), "--check-cpu"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertIn(cpu_proc.returncode, (0, 1))
        self.assertIn("Status:", cpu_proc.stdout)

        stdin_empty = "1\n1\n1\n1\ntaro\n1\npass1234\npass1234\n2\n1\n\n"
        res_empty = subprocess.run(
            [str(bin_path), "--dry-run"],
            input=stdin_empty,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("linux-ringo", res_empty.stdout)
        self.assertIn("BORE-RS", res_empty.stdout)
        self.assertIn("ThinLTO", res_empty.stdout)
        self.assertIn("7.4 v3", res_empty.stdout)
        if Path("/sys/firmware/efi").exists():
            self.assertIn("1022 MiB", res_empty.stdout)
            self.assertIn("1024 MiB", res_empty.stdout)
        sp_file = Path("/tmp/ringo-installer-dry-run/sp-mode-overrides.json")
        data = json.loads(sp_file.read_text(encoding="utf-8"))
        self.assertFalse(data["spModeEnabled"])
        self.assertEqual(data["settings"]["amdDualGpu"]["gpuVendor"], "auto")
        self.assertFalse(data["features"]["heavyFlatpakApps"])
        self.assertFalse(data["features"]["extraStorage"])
        self.assertFalse(data["features"]["wifiDisabledDesktopNet"])
        hi_mem = data["settings"]["highMemoryTuning"]
        self.assertFalse(hi_mem["autoOptimiseStore"])
        self.assertFalse(hi_mem["autoPrebuildEnable"])
        self.assertTrue(hi_mem["nixKeepOutputs"])
        self.assertEqual(hi_mem["nixCores"], 4)
        self.assertEqual(hi_mem["nixMaxJobs"], "4")
        self.assertEqual(hi_mem["swappiness"], 150)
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
        stdin_dual_gap = "1\n1\n1\n1\ntaro\n1\npass1234\npass1234\n1\n1\n1\n1\n\n"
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
        stdin_dual_part = "1\n1\n1\n1\ntaro\n1\npass1234\npass1234\n1\n1\n2\n1\n\n"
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
        stdin_erase = "1\n1\n1\n1\ntaro\n1\npass1234\npass1234\n1\n2\n1\n\n"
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
        in {{
          pkgs = map (p: p.pname or p.name or "") cfg.environment.systemPackages;
          hasTourService = cfg.systemd.user.services ? ringo-tour-firstboot;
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
        self.assertTrue(res["hasTourService"], "ringo-tour-firstboot systemd user service missing")
        for prefix in [
            "chromium-",
            "codex",
            "claude-code",
            "antigravity-cli",
            "chatgpt-",
            "claude-desktop",
            "antigravity-hub-",
            "ringo-tour-rs",
        ]:
            self.assertTrue(
                any(n == prefix or n.startswith(prefix) for n in names),
                f"Expected initial base app matching '{prefix}' in ringo-8gb systemPackages",
            )

    def test_iso_sanitized_flake_src_is_clean_and_self_contained(self) -> None:
        build = subprocess.run(
            [
                "nix",
                "build",
                "--no-link",
                "--no-update-lock-file",
                "--print-out-paths",
                f"{REPO_ROOT}#nixosConfigurations.ringo-installer.config.environment.etc.\"ringo-installer/flake-src\".source",
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        src_dir = Path(build.stdout.strip())
        self.assertTrue((src_dir / "flake.nix").is_file())
        self.assertTrue((src_dir / "flake.lock").is_file())
        self.assertTrue((src_dir / "configuration.nix").is_file())
        self.assertTrue((src_dir / "lib" / "mk-host.nix").is_file())
        self.assertTrue((src_dir / "home" / "ringo-user.nix").is_file())
        self.assertTrue((src_dir / "restore" / "fan-studio" / "profiles.json").is_file())
        # Only generic ringo-user.nix should be present under home/
        home_entries = sorted(p.name for p in (src_dir / "home").iterdir())
        self.assertEqual(home_entries, ["ringo-user.nix"])
        # Private/dev-machine files must never leak into the ISO flake-src
        for forbidden in [
            ".github",
            "local-dev.nix",
            "sp-mode-overrides.json",
            "flatpak-apps.json",
            "AGENTS.md",
            "CLAUDE.md",
            "nixos-restore.sh",
            "desktop-backup",
            "public-sync",
            "docs/SYSTEM_PROFILE.txt",
            "docs/OPERATIONS.md",
            "docs/BOOT-PERFORMANCE.md",
        ]:
            self.assertFalse((src_dir / forbidden).exists(), f"unexpected path in ISO flake-src: {forbidden}")
        # Confirm latest binary cache and declarative Flatpak wiring are included
        self.assertIn(
            "https://github.com/hatake716/ringo/releases/download/nix-cache",
            (src_dir / "modules" / "maintenance.nix").read_text(encoding="utf-8"),
        )
        self.assertIn(
            "ringo-flatpak-apply",
            (src_dir / "modules" / "flatpak.nix").read_text(encoding="utf-8"),
        )
        # Confirm personal MAC/UUID/username defaults are sanitized in ISO flake-src
        profile_txt = (src_dir / "modules" / "ringo-profile.nix").read_text(encoding="utf-8")
        for needle in [
            'blockedMac = strOpt ""',
            'steamUuid = strOpt ""',
            'backupUuid = strOpt ""',
            'raidUuid = strOpt ""',
            'arrayName = "ringo:backup"',
        ]:
            self.assertIn(needle, profile_txt)
        install_cfg_txt = (src_dir / "lib" / "install-config.nix").read_text(encoding="utf-8")
        self.assertIn('defaultUserName ? "ringo"', install_cfg_txt)
        self.assertIn('userName = getStr "userName" defaultUserName;', install_cfg_txt)
        # Confirm latest ringo-terminal features and linux-ringo kernel are baked into ISO flake-src
        term_nix = (src_dir / "pkgs" / "ringo-terminal-rs.nix").read_text(encoding="utf-8")
        self.assertIn("ringo-terminal.fish", term_nix)
        self.assertIn("toggle_sidebar", term_nix)

        self.assertTrue((src_dir / "pkgs" / "linux-ringo.nix").is_file())
        self.assertTrue((src_dir / "pkgs" / "linux-ringo" / "src" / "bore_rs.rs").is_file())
        self.assertTrue((src_dir / "pkgs" / "linux-ringo" / "src" / "core.rs").is_file())
        self.assertTrue((src_dir / "pkgs" / "linux-ringo" / "src" / "gpu_core.rs").is_file())
        self.assertTrue((src_dir / "pkgs" / "linux-ringo" / "src" / "gpu_rs.rs").is_file())
        self.assertTrue((src_dir / "pkgs" / "linux-ringo" / "patches" / "0001-ringo-win11-x86-64-v3-cpu.patch").is_file())
        self.assertTrue((src_dir / "pkgs" / "linux-ringo" / "patches" / "0003-ringo-gpu-rs-drivers.patch").is_file())
        boot_nix = (src_dir / "modules" / "boot.nix").read_text(encoding="utf-8")
        self.assertIn("linux-ringo", boot_nix)
        self.assertIn("ntsync", boot_nix)

        # Confirm AirDrop UI rename to 「ファイル共有」 is baked into ISO flake-src
        airdrop_desktop = (
            src_dir / "desktop" / "ringo" / "apps" / "airdrop" / "org.nixos.AirDrop.desktop"
        ).read_text(encoding="utf-8")
        self.assertIn("Name=ファイル共有", airdrop_desktop)
        overlays_rs = (
            src_dir / "desktop" / "ringo" / "shell" / "ringo-shell-rs" / "crates" / "ringo-ui" / "src" / "overlays.rs"
        ).read_text(encoding="utf-8")
        self.assertIn('"ファイル共有"', overlays_rs)

        # Confirm niri-inspired 2D virtual desktops & All-Workspaces overview are baked into ISO flake-src
        shell_crates = src_dir / "desktop" / "ringo" / "shell" / "ringo-shell-rs" / "crates"
        ipc_proto = (shell_crates / "ringo-ipc" / "src" / "protocol.rs").read_text(encoding="utf-8")
        self.assertIn("AllWorkspaces", ipc_proto)
        self.assertIn("CreateWorkspaceRow", ipc_proto)
        self.assertIn("RemoveWorkspace", ipc_proto)
        ipc_motion = (shell_crates / "ringo-ipc" / "src" / "motion.rs").read_text(encoding="utf-8")
        self.assertIn("ALL_WORKSPACES_OPEN_MS", ipc_motion)
        comp_overlay = (shell_crates / "ringo-comp" / "src" / "render" / "overlay.rs").read_text(encoding="utf-8")
        self.assertIn("compute_all_workspaces_grid", comp_overlay)
        self.assertIn("draw_all_workspaces_overview", comp_overlay)
        self.assertIn("CloseOverview", comp_overlay)
        self.assertIn("CloseWorkspace", comp_overlay)
        comp_input = (shell_crates / "ringo-comp" / "src" / "input.rs").read_text(encoding="utf-8")
        self.assertIn("is_pointer_at_left_edge", comp_input)
        self.assertIn("RemoveWorkspace", comp_input)

        # Confirm Notch All-Workspaces overview action, Spotlight Apps button, high-contrast tray popover & graphical Control tab are baked into ISO flake-src
        ui_notch = (shell_crates / "ringo-ui" / "src" / "notch.rs").read_text(encoding="utf-8")
        self.assertIn("overview_action_meta", ui_notch)
        self.assertIn("apps_action_meta", ui_notch)
        self.assertIn("build_metric_gauge_tile", ui_notch)
        self.assertIn("build_notch_control_tile", ui_notch)
        ui_tray = (shell_crates / "ringo-ui" / "src" / "tray.rs").read_text(encoding="utf-8")
        self.assertIn("ringo-notch-popover", ui_tray)
        ui_style = (shell_crates / "ringo-ui" / "src" / "style.rs").read_text(encoding="utf-8")
        self.assertIn(".ringo-notch-overview-btn", ui_style)
        self.assertIn(".ringo-notch-apps-btn", ui_style)
        self.assertIn("popover.ringo-notch-popover > contents", ui_style)

        # Confirm widgets D&D/auto-align, pixel-art defaults, 4-monitor DisplayConfig, graph view, software UI, terminal tabbar/state, youtube-theme, and x-viewer Liquid Glass are baked into ISO flake-src
        dconf_defaults_txt = (
            src_dir / "desktop" / "ringo" / "ui" / "dconf-defaults.nix"
        ).read_text(encoding="utf-8")
        for expected_default in [
            'color-scheme = "prefer-dark";',
            'gtk-theme = "Ringo-Dark";',
            'icon-theme = "Ringo-Icons-Dark";',
            "glass-tint = 0.61;",
            'widget-style = "pixel-art";',
            'app-icon-style = "pixel-art";',
            "auto-align = true;",
            "app-launcher-default",
            '"width":756.0,"height":368.0',
            '"org.nixos.Spotlight.desktop"',
            '"org.ringo.Terminal.desktop"',
            '"org.nixos.SystemSettings.desktop"',
            '"io.github.hatake716.SystemManager.desktop"',
            '"org.ringo.FilesRs.desktop"',
        ]:
            self.assertIn(expected_default, dconf_defaults_txt)
        self.assertTrue(
            (src_dir / "desktop" / "ringo" / "wallpapers" / "wp6260480-earthbound-minimalist-art-wallpapers.png").is_file()
        )
        widgets_schema = (
            src_dir / "desktop" / "ringo" / "extensions" / "ringo-desktop" / "schemas"
            / "org.ringo.shell.extensions.desktop.widgets.gschema.xml"
        ).read_text(encoding="utf-8")
        self.assertIn("auto-align", widgets_schema)
        self.assertIn("app-launcher-default", widgets_schema)
        self.assertIn("<default>true</default>", widgets_schema)
        ui_widgets = (shell_crates / "ringo-ui" / "src" / "widgets.rs").read_text(encoding="utf-8")
        self.assertIn("auto_arrange_monitor_widgets", ui_widgets)
        self.assertIn("compute_display_widget_rects", ui_widgets)
        self.assertTrue((shell_crates / "ringo-ui" / "src" / "pixel_widgets.rs").is_file())
        self.assertTrue((shell_crates / "ringo-ui" / "src" / "app_launcher_widget.rs").is_file())
        displays_rs = (
            src_dir / "desktop" / "ringo" / "apps" / "gtk-apps-rs" / "crates"
            / "system-settings" / "src" / "displays.rs"
        ).read_text(encoding="utf-8")
        self.assertIn("MAX_SUPPORTED_MONITORS", displays_rs)
        comp_dbus = (shell_crates / "ringo-comp" / "src" / "dbus" / "mod.rs").read_text(encoding="utf-8")
        self.assertIn("apply_monitors_config", comp_dbus)
        gtk_crates = src_dir / "desktop" / "ringo" / "apps" / "gtk-apps-rs" / "crates"
        self.assertTrue((gtk_crates / "agent-memory-core" / "src" / "graph.rs").is_file())
        self.assertTrue((gtk_crates / "agent-memory-manager" / "src" / "graph_view.rs").is_file())
        software_css = (gtk_crates / "ringo-software" / "src" / "style.css").read_text(encoding="utf-8")
        self.assertIn("app-store-sidebar-shell", software_css)
        term_crates = src_dir / "desktop" / "ringo" / "apps" / "ringo-terminal-rs" / "crates"
        self.assertTrue((term_crates / "ringo-terminal-app" / "src" / "tabbar.rs").is_file())
        self.assertTrue((term_crates / "ringo-term-config" / "src" / "state.rs").is_file())
        self.assertTrue((src_dir / "desktop" / "ringo" / "apps" / "youtube-desktop" / "extension" / "ringo-theme.js").is_file())
        self.assertTrue((src_dir / "desktop" / "ringo" / "apps" / "web-launchers-rs" / "src" / "bin" / "youtube_theme_host.rs").is_file())
        xviewer_nix = (src_dir / "pkgs" / "x-viewer-rs.nix").read_text(encoding="utf-8")
        self.assertIn("RINGO_DESKTOP_SCHEMA_DIR", xviewer_nix)

        # Confirm ringo-8gb uses dedicated 7.4.0-ringo3 kernel
        mod_dir_proc = subprocess.run(
            [
                "nix",
                "eval",
                "--raw",
                f"{REPO_ROOT}#nixosConfigurations.ringo-8gb.config.boot.kernelPackages.kernel.modDirVersion",
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertEqual(mod_dir_proc.stdout.strip(), "7.4.0-ringo3")

        # Confirm sanitized hardware-configuration.nix is generic and contains no dev-machine UUIDs
        hw_cfg_txt = (src_dir / "hardware-configuration.nix").read_text(encoding="utf-8")
        self.assertIn("RINGO_ROOT", hw_cfg_txt)
        self.assertNotIn("/dev/disk/by-uuid/", hw_cfg_txt)
        dev_hw = REPO_ROOT / "hardware-configuration.nix"
        if (REPO_ROOT / "local-dev.nix").is_file() and dev_hw.is_file():
            for dev_uuid in re.findall(r"by-uuid/([0-9A-Fa-f-]+)", dev_hw.read_text(encoding="utf-8")):
                self.assertNotIn(dev_uuid.lower(), hw_cfg_txt.lower())

        # Confirm installer v1.4.5 (1024 MiB ESP / 1022 MiB usable /boot), ThinLTO + 8 Rust kernel optimizations, RNIX diff tests & unified Software Update UI are baked into ISO flake-src
        installer_nix = (src_dir / "pkgs" / "ringo-installer-rs.nix").read_text(encoding="utf-8")
        self.assertIn('version = "1.4.5"', installer_nix)
        installer_model_rs = (
            src_dir / "apps" / "ringo-installer-rs" / "src" / "model.rs"
        ).read_text(encoding="utf-8")
        self.assertIn("pub const NEW_ESP_MIB: u64 = 1024;", installer_model_rs)
        installer_system_rs = (
            src_dir / "apps" / "ringo-installer-rs" / "src" / "system.rs"
        ).read_text(encoding="utf-8")
        self.assertIn("erase_disk_uefi_esp_bounds", installer_system_rs)
        for k_patch in [
            "0004-ringo-cross-lto-rust.patch",
            "0005-ringo-ntsync-rs.patch",
            "0006-ringo-zram-rs.patch",
            "0007-ringo-power-rs.patch",
            "0008-ringo-bore-io-rs.patch",
            "0009-ringo-net-rs.patch",
        ]:
            self.assertTrue((src_dir / "pkgs" / "linux-ringo" / "patches" / k_patch).is_file())
        for k_rs in ["ntsync_rs.rs", "zram_rs.rs", "power_rs.rs", "io_rs.rs", "net_rs.rs"]:
            self.assertTrue((src_dir / "pkgs" / "linux-ringo" / "src" / k_rs).is_file())
        perf_nix = (src_dir / "modules" / "performance.nix").read_text(encoding="utf-8")
        self.assertIn('ATTR{queue/scheduler}="bore-io"', perf_nix)
        self.assertTrue(
            (src_dir / "apps" / "rnix-rs" / "snix" / "cli" / "rnix" / "tests" / "rnix_cpp_hash_diff.rs").is_file()
        )
        self.assertIn(
            "if !io.path_exists(&full)?",
            (src_dir / "apps" / "rnix-rs" / "snix" / "glue" / "src" / "flakes" / "mod.rs").read_text(encoding="utf-8"),
        )
        self.assertIn(
            "fn format_lockfile_diff(",
            (src_dir / "apps" / "rnix-rs" / "snix" / "cli" / "rnix" / "src" / "nix2.rs").read_text(encoding="utf-8"),
        )
        self.assertIn(
            "pub recreate_lock_file: bool",
            (src_dir / "apps" / "rnix-rs" / "snix" / "cli" / "rnix" / "src" / "runtime.rs").read_text(encoding="utf-8"),
        )
        self.assertIn(
            '"safe.directory=*"',
            (src_dir / "apps" / "rnix-rs" / "snix" / "build-glue" / "src" / "fetchers" / "git.rs").read_text(encoding="utf-8"),
        )
        sw_update_rs = (gtk_crates / "system-settings" / "src" / "software_update.rs").read_text(encoding="utf-8")
        self.assertIn("Provides a unified 3-item UI across all host modes", sw_update_rs)

        # Confirm new build-optimization files are present in sanitized ISO flake-src
        for opt_rel in [
            "pkgs/lib/crane-helpers.nix",
            "pkgs/lib/gtk-workspaces.nix",
            "pkgs/lib/mk-overlay.nix",
            "modules/auto-prebuild.nix",
            "desktop/ringo/apps/Cargo.toml",
            "apps/Cargo.toml",
        ]:
            self.assertTrue(
                (src_dir / opt_rel).is_file(),
                f"missing build-optimization file in ISO flake-src: {opt_rel}",
            )

        # Confirm latest widget suite, Screen Time, agent-memory GitHub sync, RNIX dynamic cores, and mkStandalonePkgs are baked into ISO flake-src
        self.assertIn(
            "compute_dynamic_build_cores",
            (src_dir / "apps" / "rnix-rs" / "snix" / "build-glue" / "src" / "scheduler.rs").read_text(encoding="utf-8"),
        )
        self.assertIn(
            "mkStandalonePkgs",
            (src_dir / "lib" / "mk-host.nix").read_text(encoding="utf-8"),
        )
        self.assertTrue(
            (src_dir / "desktop" / "ringo" / "shell" / "ringo-common" / "src" / "screen_time.rs").is_file()
        )
        for ui_rel in [
            "ipod_music_widget.rs",
            "ai_quota.rs",
            "calendar_widget.rs",
            "market.rs",
            "memory_graph_widget.rs",
            "screen_time.rs",
            "screen_time_widget.rs",
            "desktop/widget_preview.rs",
        ]:
            self.assertTrue(
                (shell_crates / "ringo-ui" / "src" / ui_rel).is_file(),
                f"missing ringo-ui file in ISO flake-src: {ui_rel}",
            )
        self.assertTrue((gtk_crates / "system-settings" / "src" / "screen_time.rs").is_file())
        self.assertTrue((gtk_crates / "agent-memory-core" / "src" / "github.rs").is_file())

        # Confirm RINGO_SRC_PATH and all 5 nested flake inputs are pre-seeded in flake-inputs.env
        # and cleanly lock + evaluate a thin host Flake completely offline.
        inputs_proc = subprocess.run(
            [
                "nix",
                "eval",
                "--raw",
                f'{REPO_ROOT}#nixosConfigurations.ringo-installer.config.environment.etc."ringo-installer/flake-inputs.env".text',
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        env_text = inputs_proc.stdout
        key_to_input = {
            "RINGO_SRC_PATH": "ringo",
            "NIXPKGS_PATH": "ringo/nixpkgs",
            "NIXPKGS_KERNEL_PATH": "ringo/nixpkgs-kernel",
            "CRANE_PATH": "ringo/crane",
            "HOME_MANAGER_PATH": "ringo/home-manager",
            "NIX_FLATPAK_PATH": "ringo/nix-flatpak",
        }
        override_args: list[str] = []
        found_keys: set[str] = set()
        for line in env_text.splitlines():
            if "=" not in line:
                continue
            k, v = line.split("=", 1)
            k = k.strip()
            v = v.strip()
            if k in key_to_input:
                found_keys.add(k)
                self.assertTrue(Path(v).exists(), f"Pre-seeded flake input path missing for {k}: {v}")
                override_args.extend(["--override-input", key_to_input[k], f"path:{v}"])
        self.assertEqual(found_keys, set(key_to_input.keys()))

        # Build updated RNIX binary to verify nested --override-input and offline locking
        rnix_build = subprocess.run(
            ["nix", "build", "--no-link", "--no-update-lock-file", "--print-out-paths", f"{REPO_ROOT}#rnix"],
            capture_output=True,
            text=True,
            check=True,
        )
        rnix_nix = str(Path(rnix_build.stdout.strip()) / "bin" / "nix")

        with tempfile.TemporaryDirectory() as td:
            thin_host = Path(td) / "thin-host"
            shutil.copytree(REPO_ROOT / "tests" / "fixtures" / "hosts" / "v1_3_dualboot_uefi", thin_host)
            (thin_host / "flake.nix").write_text(
                '{\n  inputs.ringo.url = "github:hatake716/ringo/stable";\n'
                '  outputs = { ringo, ... }: ringo.lib.mkHost { hostDir = ./.; };\n}\n',
                encoding="utf-8",
            )
            lock_res = subprocess.run(
                [
                    rnix_nix,
                    "flake",
                    "lock",
                    "--offline",
                    *override_args,
                ],
                cwd=thin_host,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(lock_res.returncode, 0, lock_res.stderr + "\n" + lock_res.stdout)
            self.assertNotIn("No such file or directory", lock_res.stderr)
            lock_data = json.loads((thin_host / "flake.lock").read_text(encoding="utf-8"))
            self.assertEqual(lock_data["nodes"]["ringo"]["locked"]["type"], "path")
            self.assertEqual(lock_data["nodes"]["nixpkgs"]["locked"]["type"], "path")
            offline_eval = subprocess.run(
                [
                    rnix_nix,
                    "eval",
                    "--offline",
                    "--no-update-lock-file",
                    "--raw",
                    f"path:{thin_host.as_posix()}#nixosConfigurations.ringo.config.boot.kernelPackages.kernel.modDirVersion",
                ],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertEqual(offline_eval.stdout.strip(), "7.4.0-ringo3")

        # Confirm installer uses RNIX, disables legacy channels, and passes --no-channel-copy
        installer_meta = subprocess.run(
            [
                "nix",
                "eval",
                "--json",
                "--no-update-lock-file",
                "--apply",
                "c: { nixPkg = c.nix.package.pname or c.nix.package.name; channelEnable = c.nix.channel.enable; }",
                f"{REPO_ROOT}#nixosConfigurations.ringo-installer.config",
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        imeta = json.loads(installer_meta.stdout)
        self.assertEqual(imeta["nixPkg"], "rnix")
        self.assertFalse(imeta["channelEnable"])
        system_rs = (INSTALLER_CRATE / "src" / "system.rs").read_text(encoding="utf-8")
        self.assertIn('"--no-channel-copy"', system_rs)

        # Confirm disabled enterprise RAID/SAS modules are excluded from installer initrd
        initrd_mods_proc = subprocess.run(
            [
                "nix",
                "eval",
                "--json",
                "--no-update-lock-file",
                f"{REPO_ROOT}#nixosConfigurations.ringo-installer.config.boot.initrd.availableKernelModules",
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        initrd_mods = json.loads(initrd_mods_proc.stdout)
        self.assertNotIn("hpsa", initrd_mods)
        self.assertNotIn("mptspi", initrd_mods)


if __name__ == "__main__":
    unittest.main()
