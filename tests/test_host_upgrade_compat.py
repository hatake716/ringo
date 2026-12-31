"""End-to-end compatibility tests for thin Ringo host flakes (`inputs.ringo`)."""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
FIXTURES_DIR = REPO_ROOT / "tests" / "fixtures" / "hosts"


def expected_kernel_mod_dir_version() -> str:
    data = json.loads((REPO_ROOT / "pkgs" / "linux-ringo" / "source.json").read_text(encoding="utf-8"))
    return f"{data['version']}{data['localVersion']}"


def write_thin_host_flake(host_dir: Path, channel: str = "stable") -> None:
    (host_dir / "flake.nix").write_text(
        "{\n"
        '  description = "Ringo Test Host";\n'
        f'  inputs.ringo.url = "github:hatake716/ringo/{channel}";\n'
        "  outputs = { ringo, ... }:\n"
        "    ringo.lib.mkHost {\n"
        "      hostDir = ./.;\n"
        "    };\n"
        "}\n",
        encoding="utf-8",
    )


def eval_thin_host_summary(host_dir: Path, ringo_path: Path, config_name: str = "ringo", *, locked_offline: bool = False) -> dict:
    host_target = f"path:{host_dir.as_posix()}#nixosConfigurations.{config_name}.config"
    apply_fn = """cfg:
    let
      normalUserNames = builtins.filter (n: cfg.users.users.${n}.isNormalUser) (builtins.attrNames cfg.users.users);
    in {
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
      normalUsers = normalUserNames;
      hasHello = builtins.any (p: (p.pname or p.name or "") == "hello") cfg.environment.systemPackages;
      allowedTCPPorts = cfg.networking.firewall.allowedTCPPorts;
      hasMountData = cfg.fileSystems ? "/mnt/data";
    }"""
    cmd = ["nix", "eval", "--json"]
    if locked_offline:
        cmd.extend(["--offline", "--no-update-lock-file"])
    else:
        cmd.extend(["--no-write-lock-file", "--override-input", "ringo", f"path:{ringo_path.as_posix()}"])
    cmd.extend([host_target, "--apply", apply_fn])
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise AssertionError(
            f"nix eval failed ({proc.returncode}) for {host_target}:\n{proc.stderr}\n{proc.stdout}"
        )
    return json.loads(proc.stdout)


class HostUpgradeCompatTests(unittest.TestCase):
    def test_all_fixture_hosts_evaluate_via_thin_flake(self) -> None:
        expected_kernel = expected_kernel_mod_dir_version()
        with tempfile.TemporaryDirectory(prefix="ringo-host-compat-") as tmp:
            tmp_dir = Path(tmp)

            # 1. v1_0_minimal: legacy keys & unknown obsolete sp-mode keys
            d10 = tmp_dir / "v1_0_minimal"
            shutil.copytree(FIXTURES_DIR / "v1_0_minimal", d10)
            write_thin_host_flake(d10)
            s10 = eval_thin_host_summary(d10, REPO_ROOT, "ringo")
            self.assertEqual(s10["failedAssertions"], [])
            self.assertEqual(s10["kernelModDirVersion"], expected_kernel)
            self.assertFalse(s10["kernelUseGpucc"])
            self.assertEqual(s10["nixPackageName"], "rnix")
            self.assertEqual(s10["normalUsers"], ["legacyuser"])
            self.assertTrue(s10["systemdBoot"])
            self.assertFalse(s10["spModeEnabled"])

            # 2. v1_3_dualboot_uefi: test explicit lock + offline eval + local.nix + no takeshi leak
            d_dual = tmp_dir / "v1_3_dualboot_uefi"
            shutil.copytree(FIXTURES_DIR / "v1_3_dualboot_uefi", d_dual)
            write_thin_host_flake(d_dual)
            lock_proc = subprocess.run(
                [
                    "nix",
                    "flake",
                    "lock",
                    f"path:{d_dual.as_posix()}",
                    "--override-input",
                    "ringo",
                    f"path:{REPO_ROOT.as_posix()}",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(lock_proc.returncode, 0, lock_proc.stderr + "\n" + lock_proc.stdout)
            self.assertTrue((d_dual / "flake.lock").is_file())
            s_dual = eval_thin_host_summary(d_dual, REPO_ROOT, "ringo", locked_offline=True)
            self.assertEqual(s_dual["failedAssertions"], [])
            self.assertEqual(s_dual["kernelModDirVersion"], expected_kernel)
            self.assertFalse(s_dual["kernelUseGpucc"])
            self.assertEqual(s_dual["nixPackageName"], "rnix")
            self.assertEqual(s_dual["normalUsers"], ["taro"])
            self.assertNotIn("takeshi", s_dual["normalUsers"])
            self.assertTrue(s_dual["grubEnable"])
            self.assertTrue(s_dual["efiSupport"])
            self.assertTrue(s_dual["osProber"])
            self.assertEqual(s_dual["efiSysMountPoint"], "/boot/efi")
            self.assertTrue(s_dual["hasHello"])

            # 3. v1_3_bios_separate_admin: Legacy BIOS GRUB + separate admin user
            d_bios = tmp_dir / "v1_3_bios_separate_admin"
            shutil.copytree(FIXTURES_DIR / "v1_3_bios_separate_admin", d_bios)
            write_thin_host_flake(d_bios)
            s_bios = eval_thin_host_summary(d_bios, REPO_ROOT, "ringo")
            self.assertEqual(s_bios["failedAssertions"], [])
            self.assertEqual(s_bios["kernelModDirVersion"], expected_kernel)
            self.assertFalse(s_bios["kernelUseGpucc"])
            self.assertEqual(s_bios["nixPackageName"], "rnix")
            self.assertEqual(sorted(s_bios["normalUsers"]), ["alice", "sysadmin"])
            self.assertTrue(s_bios["grubEnable"])
            self.assertEqual(s_bios["grubDevice"], "/dev/vda")
            self.assertEqual(s_bios["defaultLocale"], "en_US.UTF-8")

            # 4. v1_3_sp_workstation: full SP profile + RAID/mounts + local.nix + Flatpak
            d_sp = tmp_dir / "v1_3_sp_workstation"
            shutil.copytree(FIXTURES_DIR / "v1_3_sp_workstation", d_sp)
            write_thin_host_flake(d_sp)
            s_sp = eval_thin_host_summary(d_sp, REPO_ROOT, "ringo-sp")
            self.assertEqual(s_sp["failedAssertions"], [])
            self.assertEqual(s_sp["kernelModDirVersion"], expected_kernel)
            self.assertFalse(s_sp["kernelUseGpucc"])
            self.assertEqual(s_sp["nixPackageName"], "rnix")
            self.assertEqual(s_sp["normalUsers"], ["builder"])
            self.assertTrue(s_sp["spModeEnabled"])
            self.assertIn(8080, s_sp["allowedTCPPorts"])
            self.assertTrue(s_sp["hasMountData"])

    def test_public_sync_export_audits_and_evaluates_thin_host(self) -> None:
        sync_py = REPO_ROOT / "public-sync" / "sync.py"
        if not sync_py.is_file():
            self.skipTest("public-sync/sync.py is only present in the mainPC development repo")

        with tempfile.TemporaryDirectory(prefix="ringo-public-eval-") as tmp:
            tmp_dir = Path(tmp)
            export_dir = tmp_dir / "public"
            subprocess.run(
                ["python3", str(sync_py), "--src", str(REPO_ROOT), "--out", str(export_dir)],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertFalse((export_dir / "local-dev.nix").exists())
            self.assertFalse((export_dir / "local-gpucc").exists())
            self.assertFalse((export_dir / "sp-mode-overrides.json").exists())
            self.assertTrue((export_dir / "flake.nix").is_file())
            self.assertTrue((export_dir / "lib" / "mk-host.nix").is_file())

            thin_default = tmp_dir / "thin-default"
            thin_default.mkdir()
            write_thin_host_flake(thin_default)
            (thin_default / "hardware-configuration.nix").write_text(
                (FIXTURES_DIR / "v1_0_minimal" / "hardware-configuration.nix").read_text(encoding="utf-8"),
                encoding="utf-8",
            )
            s = eval_thin_host_summary(thin_default, export_dir, "ringo")
            self.assertEqual(s["failedAssertions"], [])
            self.assertEqual(s["kernelModDirVersion"], expected_kernel_mod_dir_version())
            self.assertFalse(s["kernelUseGpucc"])
            self.assertEqual(s["nixPackageName"], "rnix")
            self.assertEqual(s["normalUsers"], ["ringo"])


if __name__ == "__main__":
    unittest.main()
