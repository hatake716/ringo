"""Unit and Nix evaluation tests for the Ringo terminal installer and host parameterization."""

import json
import os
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
        # 1. Missing ringo-install.json uses default ringo / Asia/Tokyo / jp106 / UEFI settings
        expr_default = f"""
        let
          nixpkgs = builtins.getFlake "{REPO_ROOT}";
          lib = nixpkgs.inputs.nixpkgs.lib;
        in import {REPO_ROOT}/lib/install-config.nix {{ inherit lib; configPath = null; }}
        """
        proc = subprocess.run(
            ["nix", "eval", "--impure", "--json", "--expr", expr_default],
            capture_output=True,
            text=True,
            check=True,
        )
        cfg = json.loads(proc.stdout)
        self.assertFalse(cfg["isInstalledHost"])
        self.assertEqual(cfg["userName"], "ringo")
        self.assertTrue(cfg["userIsAdmin"])
        self.assertIsNone(cfg["adminName"])
        self.assertFalse(cfg["separateAdminUser"])
        self.assertEqual(cfg["defaultLocale"], "ja_JP.UTF-8")
        self.assertEqual(cfg["xkbLayout"], "jp")
        self.assertEqual(cfg["consoleKeyMap"], "jp106")
        self.assertEqual(cfg["bootMode"], "uefi")

        # 2. Separate admin + English + US keyboard + BIOS GRUB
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

    def test_dry_run_generates_valid_nix_compatible_sp_overrides(self) -> None:
        # Build installer binary via Nix and exercise all 4 SP choices in --dry-run
        build = subprocess.run(
            ["nix", "build", "--no-link", "--no-update-lock-file", "--print-out-paths", f"{REPO_ROOT}#ringo-installer-rs"],
            capture_output=True,
            text=True,
            check=True,
        )
        bin_path = Path(build.stdout.strip()) / "bin" / "ringo-installer"
        self.assertTrue(bin_path.is_file())

        # Test SP mode choices: 1=None, 2=Intel, 3=AMD, 4=NVIDIA
        expected = {
            "1": (False, "auto"),
            "2": (True, "intel"),
            "3": (True, "amd"),
            "4": (True, "nvidia"),
        }
        for sp_num, (exp_enabled, exp_vendor) in expected.items():
            stdin_seq = f"1\n1\n1\n1\ntaro\n1\npass1234\npass1234\n{sp_num}\n1\n1\n\n"
            proc = subprocess.run(
                [str(bin_path), "--dry-run"],
                input=stdin_seq,
                capture_output=True,
                text=True,
                check=True,
            )
            sp_file = Path("/tmp/ringo-installer-dry-run/sp-mode-overrides.json")
            data = json.loads(sp_file.read_text(encoding="utf-8"))
            self.assertEqual(data["spModeEnabled"], exp_enabled, f"SP={sp_num}")
            self.assertEqual(data["settings"]["amdDualGpu"]["gpuVendor"], exp_vendor, f"SP={sp_num}")
            self.assertEqual(data["features"]["heavyFlatpakApps"], exp_enabled, f"SP={sp_num}")
            self.assertFalse(data["features"]["extraStorage"], f"SP={sp_num}")
            self.assertFalse(data["features"]["wifiDisabledDesktopNet"], f"SP={sp_num}")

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
        self.assertTrue((src_dir / "home" / "ringo-user.nix").is_file())
        self.assertTrue((src_dir / "restore" / "fan-studio" / "profiles.json").is_file())
        # Only generic ringo-user.nix should be present under home/
        home_entries = sorted(p.name for p in (src_dir / "home").iterdir())
        self.assertEqual(home_entries, ["ringo-user.nix"])
        # Private/dev-machine files must never leak into the ISO flake-src
        for forbidden in [
            "sp-mode-overrides.json",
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


if __name__ == "__main__":
    unittest.main()
