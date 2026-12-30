"""Test the CLI contract of the packaged Rust update engine."""

import fcntl
import functools
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SHA256 = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
SHA512 = "sha512-" + "A" * 86 + "=="
URL = "https://example.com/pkg-1.0.tar.gz"
ENTRY = {
    "kind": "release",
    "adapter": "github-release",
    "api": "https://api.github.com/repos/vendor/tool/releases/latest",
    "tagPrefix": "rust-v",
    "asset": "package.tar.gz",
}


@functools.lru_cache(maxsize=1)
def package_update_bin() -> str:
    configured = os.environ.get("PACKAGE_UPDATE_BIN")
    if configured:
        return configured
    out = subprocess.check_output(
        [
            "nix",
            "build",
            "--no-link",
            "--print-out-paths",
            "--no-update-lock-file",
            f"{ROOT}#package-update-rs",
        ],
        text=True,
    ).strip()
    return str(Path(out) / "bin/package-update")


def run_cli(root: Path, *args: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess:
    run_env = dict(os.environ)
    if env:
        run_env.update(env)
    return subprocess.run(
        [package_update_bin(), "--root", str(root), *args],
        env=run_env,
        capture_output=True,
        text=True,
        check=False,
    )


class PackageUpdateCliTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name) / "repo"
        (self.root / "pkgs").mkdir(parents=True)
        self.config = {
            "schemaVersion": 1,
            "excludedRecipes": {"default.nix": "entrypoint"},
            "packages": {"one": dict(ENTRY), "two": dict(ENTRY)},
        }
        self.sources = {
            name: {"version": "1.0", "url": URL, "hash": SHA256}
            for name in ("one", "two")
        }
        self.sources_path = self.root / "pkgs/sources.json"
        for name in ("one", "two", "local-app", "default"):
            (self.root / "pkgs" / f"{name}.nix").write_text("{}")
        (self.root / "pkgs/update-config.json").write_text(json.dumps(self.config))
        self.sources_path.write_text(json.dumps(self.sources, indent=2, sort_keys=True) + "\n")
        self.state_dir = Path(self.temp.name) / "state"
        self.env = {"XDG_STATE_HOME": str(self.state_dir)}

    def test_validate_and_inventory_discover_unregistered_recipe(self):
        val = run_cli(self.root, "validate", env=self.env)
        self.assertEqual(val.returncode, 0, val.stderr)
        self.assertIn("Validated 3 packages; 2 automatic source locks", val.stdout)

        lst = run_cli(self.root, "list", "--json", env=self.env)
        self.assertEqual(lst.returncode, 0, lst.stderr)
        rows = json.loads(lst.stdout)
        self.assertEqual([r["name"] for r in rows], ["local-app", "one", "two"])
        self.assertEqual(rows[0]["kind"], "manual")
        self.assertIn("レビュー", rows[0]["note"])

        human = run_cli(self.root, "list", env=self.env)
        self.assertEqual(human.returncode, 0, human.stderr)
        self.assertIn("local-app", human.stdout)
        self.assertIn("1.0", human.stdout)

    def test_rejects_invalid_https_url_hash_and_claude_checksum_offline(self):
        bad_cfg = json.loads((self.root / "pkgs/update-config.json").read_text())
        bad_cfg["packages"]["one"]["api"] = "http://example.com/releases/latest"
        (self.root / "pkgs/update-config.json").write_text(json.dumps(bad_cfg))
        res = run_cli(self.root, "validate", env=self.env)
        self.assertEqual(res.returncode, 1)
        self.assertIn("HTTPS", res.stderr)

        (self.root / "pkgs/update-config.json").write_text(json.dumps(self.config))
        bad_src = dict(self.sources)
        bad_src["one"] = {"version": "1.0", "url": URL, "hash": "not-a-hash"}
        self.sources_path.write_text(json.dumps(bad_src))
        res2 = run_cli(self.root, "validate", env=self.env)
        self.assertEqual(res2.returncode, 1)

        claude_cfg = json.loads(json.dumps(self.config))
        claude_cfg["packages"]["one"] = {
            "kind": "release",
            "adapter": "claude-code",
            "latest": "https://example.com/latest",
            "baseUrl": "https://example.com/",
        }
        (self.root / "pkgs/update-config.json").write_text(json.dumps(claude_cfg))
        bad_src["one"] = {
            "version": "2.1.3",
            "url": "https://example.com/2.1.3/linux-x64/claude.zst",
            "hash": SHA256,
            "checksum": "ff" * 32,
        }
        self.sources_path.write_text(json.dumps(bad_src))
        res3 = run_cli(self.root, "validate", env=self.env)
        self.assertEqual(res3.returncode, 1)
        self.assertIn("compressed asset SHA256", res3.stderr)

    def test_validates_new_ai_adapters_and_rejects_bad_locks_offline(self):
        cfg = json.loads(json.dumps(self.config))
        cfg["packages"]["one"] = {
            "kind": "release",
            "adapter": "antigravity-hub",
            "manifest": "https://example.com/latest-x64-linux.yml",
            "baseUrl": "https://example.com/hub",
            "asset": "linux-x64/Antigravity.tar.gz",
        }
        cfg["packages"]["two"] = {
            "kind": "release",
            "adapter": "chatgpt-apt",
            "index": "https://example.com/Packages.gz",
            "baseUrl": "https://example.com/apt/",
            "package": "chatgpt",
            "architecture": "amd64",
            "primaryRuntimeManifest": "https://example.com/LATEST.json",
        }
        (self.root / "pkgs/update-config.json").write_text(json.dumps(cfg))

        good_src = {
            "one": {
                "version": "2.43.1",
                "url": "https://example.com/hub/2.43.1-1234/linux-x64/Antigravity.tar.gz",
                "hash": SHA256,
                "buildId": "1234",
            },
            "two": {
                "version": "26.1218.102019",
                "url": "https://example.com/apt/pool/chatgpt.deb",
                "hash": SHA256,
                "primaryRuntime": {
                    "version": "26.1221.11919",
                    "url": "https://example.com/runtime.tar.xz",
                    "hash": SHA256,
                },
            },
        }
        self.sources_path.write_text(json.dumps(good_src))
        ok = run_cli(self.root, "validate", env=self.env)
        self.assertEqual(ok.returncode, 0, ok.stderr)

        # Missing buildId must be rejected.
        bad_hub = json.loads(json.dumps(good_src))
        del bad_hub["one"]["buildId"]
        self.sources_path.write_text(json.dumps(bad_hub))
        fail_hub = run_cli(self.root, "validate", env=self.env)
        self.assertEqual(fail_hub.returncode, 1)
        self.assertIn("buildId", fail_hub.stderr)

        # Missing primaryRuntime must be rejected.
        bad_gpt = json.loads(json.dumps(good_src))
        del bad_gpt["two"]["primaryRuntime"]
        self.sources_path.write_text(json.dumps(bad_gpt))
        fail_gpt = run_cli(self.root, "validate", env=self.env)
        self.assertEqual(fail_gpt.returncode, 1)
        self.assertIn("primaryRuntime", fail_gpt.stderr)

        # Escaping asset relpath for antigravity-hub must be rejected.
        bad_cfg = json.loads(json.dumps(cfg))
        bad_cfg["packages"]["one"]["asset"] = "../escape.tar.gz"
        (self.root / "pkgs/update-config.json").write_text(json.dumps(bad_cfg))
        self.sources_path.write_text(json.dumps(good_src))
        fail_asset = run_cli(self.root, "validate", env=self.env)
        self.assertEqual(fail_asset.returncode, 1)
        self.assertIn("asset", fail_asset.stderr)

    def test_cli_validation_for_non_release_and_version_flag_and_shell_payload(self):
        res_non_rel = run_cli(self.root, "check", "local-app", env=self.env)
        self.assertEqual(res_non_rel.returncode, 1)
        self.assertIn("no automatic release updater", res_non_rel.stderr)

        res_multi_ver = run_cli(self.root, "update", "one", "two", "--version", "2.0", env=self.env)
        self.assertEqual(res_multi_ver.returncode, 1)
        self.assertIn("exactly one", res_multi_ver.stderr)

        res_jobs = run_cli(self.root, "check", "--jobs", "17", env=self.env)
        self.assertEqual(res_jobs.returncode, 2)

        res_build = run_cli(self.root, "build", "one;touch /tmp/pwn", env=self.env)
        self.assertEqual(res_build.returncode, 1)
        self.assertIn("Unknown package", res_build.stderr)

    def test_concurrent_update_flock_rejected(self):
        import hashlib

        repo_hash = hashlib.sha256(str(self.root.resolve()).encode()).hexdigest()[:16]
        lock_dir = self.state_dir / "nixos-package-update" / repo_hash
        lock_dir.mkdir(parents=True, exist_ok=True)
        lock_file = lock_dir / "update.lock"
        with lock_file.open("a") as handle:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
            res = run_cli(self.root, "update", "one", env=self.env)
            self.assertEqual(res.returncode, 1)
            self.assertIn("Another package update", res.stderr)

    def test_flake_diff_reports_short_revisions(self):
        old = self.root / "old.lock"
        new = self.root / "new.lock"
        old.write_text(
            json.dumps(
                {
                    "nodes": {
                        "nixpkgs": {"locked": {"rev": "0123456789abcdef"}},
                        "home-manager": {"locked": {"rev": "fedcba9876543210"}},
                    }
                }
            )
        )
        new.write_text(
            json.dumps(
                {
                    "nodes": {
                        "nixpkgs": {"locked": {"rev": "aaaaabbbbbccccc1"}},
                        "home-manager": {"locked": {"rev": "1111122222333334"}},
                    }
                }
            )
        )
        res = run_cli(self.root, "flake-diff", str(old), str(new), env=self.env)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("nixpkgs: 0123456789ab → aaaaabbbbbcc", res.stdout)
        self.assertIn("home-manager: fedcba987654 → 111112222233", res.stdout)

    def test_sync_ringo_cli_skips_dev_repo_and_validates_args(self):
        help_res = run_cli(self.root, "--help", env=self.env)
        self.assertEqual(help_res.returncode, 0)
        self.assertIn("--keep-flake-lock", help_res.stdout)

        # Upstream dev repo (has public-sync/sync.py) must skip overwrite cleanly.
        (self.root / "public-sync").mkdir(parents=True)
        (self.root / "public-sync/sync.py").write_text("#!/usr/bin/env python3\n")
        res = run_cli(self.root, "sync-ringo", env=self.env)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("スキップ", res.stdout)

        res_keep = run_cli(self.root, "sync-ringo", "--keep-flake-lock", env=self.env)
        self.assertEqual(res_keep.returncode, 0, res_keep.stderr)
        self.assertIn("スキップ", res_keep.stdout)

        # Reject non-HTTPS repo URL & invalid branch names.
        bad_url = run_cli(self.root, "sync-ringo", "--repo", "http://github.com/hatake716/ringo", env=self.env)
        self.assertEqual(bad_url.returncode, 1)
        self.assertIn("HTTPS", bad_url.stderr)

        bad_branch = run_cli(self.root, "sync-ringo", "--branch", "../evil", env=self.env)
        self.assertEqual(bad_branch.returncode, 1)
        self.assertIn("Invalid upstream branch", bad_branch.stderr)

    def test_update_all_flag_validation(self):
        help_res = run_cli(self.root, "--help", env=self.env)
        self.assertEqual(help_res.returncode, 0)
        self.assertIn("--all", help_res.stdout)

        conflict = run_cli(self.root, "update", "--all", "one", env=self.env)
        self.assertEqual(conflict.returncode, 2)
        self.assertIn("--all", conflict.stderr)

        conflict_ver = run_cli(self.root, "update", "--all", "--version", "2.0", env=self.env)
        self.assertEqual(conflict_ver.returncode, 2)
        self.assertIn("--version", conflict_ver.stderr)


if __name__ == "__main__":
    unittest.main()
