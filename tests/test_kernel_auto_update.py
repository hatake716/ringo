"""Unit tests for the Ringo kernel auto-update engine (pkgs/linux-ringo/update-kernel.py)."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parent.parent
UPDATER_PATH = REPO_ROOT / "pkgs" / "linux-ringo" / "update-kernel.py"
SOURCE_JSON_PATH = REPO_ROOT / "pkgs" / "linux-ringo" / "source.json"


def load_updater():
    spec = importlib.util.spec_from_file_location("ringo_update_kernel", UPDATER_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


uk = load_updater()


def sample_source(version: str = "7.4.0", src_version: str = "7.4", branch: str = "7.4") -> dict:
    major = branch.split(".")[0]
    return {
        "branch": branch,
        "hash": "sha256-WeSkSScQEgwru7QwiiMBN9QOXDrd/aZW70QxU/AsXbY=",
        "localVersion": "-ringo4",
        "moniker": "mainline" if src_version == branch else "stable",
        "released": "2026-12-20",
        "srcVersion": src_version,
        "track": "latest",
        "url": f"https://cdn.kernel.org/pub/linux/kernel/v{major}.x/linux-{src_version}.tar.xz",
        "version": version,
    }


def init_git_repo(path: Path) -> None:
    subprocess.run(["git", "init", "-q", "-b", "master", str(path)], check=True)
    subprocess.run(["git", "-C", str(path), "config", "user.name", "Test User"], check=True)
    subprocess.run(["git", "-C", str(path), "config", "user.email", "test@example.invalid"], check=True)


def commit_all(path: Path, msg: str) -> None:
    subprocess.run(["git", "-C", str(path), "add", "-A"], check=True)
    subprocess.run(["git", "-C", str(path), "commit", "-q", "-m", msg], check=True)


class KernelAutoUpdateTests(unittest.TestCase):
    def test_version_normalization_and_validation(self) -> None:
        self.assertEqual(uk.normalize_kernel_version("7.4"), ("7.4", "7.4.0", "7.4", "7"))
        self.assertEqual(uk.normalize_kernel_version("7.4.0"), ("7.4", "7.4.0", "7.4", "7"))
        self.assertEqual(uk.normalize_kernel_version("7.4.2"), ("7.4.2", "7.4.2", "7.4", "7"))
        for bad in ("7.5-rc1", "next-20261230", "7.4.1-dirty", "abc"):
            with self.assertRaises(uk.KernelUpdateError):
                uk.normalize_kernel_version(bad)

        with self.assertRaises(uk.KernelUpdateError):
            uk.validate_kernel_url("http://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.4.tar.xz")
        with self.assertRaises(uk.KernelUpdateError):
            uk.validate_kernel_url("https://evil.example/linux-7.4.tar.xz")
        with self.assertRaises(uk.KernelUpdateError):
            uk.validate_kernel_url(
                "https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.5.tar.xz",
                expected_src_version="7.4",
            )

    def test_releases_json_parsing_tracks_fallback_and_filters(self) -> None:
        releases_data = {
            "latest_stable": {"version": "7.5"},
            "releases": [
                {
                    "moniker": "mainline",
                    "version": "7.5",
                    "iseol": False,
                    "released": {"isodate": "2027-01-10"},
                    "source": "https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.5.tar.xz",
                },
                {
                    "moniker": "mainline",
                    "version": "7.6-rc1",
                    "iseol": False,
                    "released": {"isodate": "2027-01-15"},
                    "source": "https://cdn.kernel.org/pub/linux/kernel/v7.x/testing/linux-7.6-rc1.tar.xz",
                },
                {
                    "moniker": "stable",
                    "version": "7.4.3",
                    "iseol": False,
                    "released": {"isodate": "2027-01-08"},
                    "source": "https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.4.3.tar.xz",
                },
                {
                    "moniker": "stable",
                    "version": "7.4.9",
                    "iseol": True,
                    "released": {"isodate": "2027-01-09"},
                    "source": "https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.4.9.tar.xz",
                },
                {
                    "moniker": "stable",
                    "version": "7.8",
                    "iseol": False,
                    "released": {"isodate": "2027-01-11"},
                    "source": "https://evil.example/linux-7.8.tar.xz",
                },
                {
                    "moniker": "linux-next",
                    "version": "next-20270112",
                    "iseol": False,
                    "source": None,
                },
            ],
        }
        cur = sample_source("7.4.0", "7.4", "7.4")

        latest = uk.parse_releases_json(releases_data, cur, track="latest")
        self.assertEqual([c["version"] for c in latest], ["7.5.0", "7.4.3"])

        fallback = uk.parse_releases_json(
            releases_data, cur, track="latest", exclude_versions={"7.5"}
        )
        self.assertEqual([c["version"] for c in fallback], ["7.4.3"])

        branch_only = uk.parse_releases_json(releases_data, cur, track="branch")
        self.assertEqual([c["version"] for c in branch_only], ["7.4.3"])

        # Same version yields no upgrade.
        same = sample_source("7.4.3", "7.4.3", "7.4")
        self.assertEqual(uk.parse_releases_json(releases_data, same, track="branch"), [])

    def test_sha256sums_asc_parsing_matches_current_sri(self) -> None:
        sample_asc = (
            "-----BEGIN PGP SIGNED MESSAGE-----\n"
            "Hash: SHA256\n\n"
            "df84946a4ed73cf1a180ba0e277663cf6876ad670d8edc6d82998c9ac1706cbe  linux-7.4.tar.gz\n"
            "59e4a4492710120c2bbbb4308a230137d40e5c3addfda656ef443153f02c5db6  linux-7.4.tar.xz\n"
            "-----END PGP SIGNATURE-----\n"
        )
        sri = uk.parse_sha256sums_asc(sample_asc, "linux-7.4.tar.xz")
        self.assertEqual(sri, "sha256-WeSkSScQEgwru7QwiiMBN9QOXDrd/aZW70QxU/AsXbY=")
        self.assertIsNone(uk.parse_sha256sums_asc(sample_asc, "linux-9.9.tar.xz"))

    def test_apply_is_atomic_and_recipe_hash_ignores_source_json(self) -> None:
        with tempfile.TemporaryDirectory(prefix="ringo-kernel-recipe-") as tmp:
            root = Path(tmp)
            (root / "pkgs/linux-ringo/patches").mkdir(parents=True)
            (root / "pkgs/linux-ringo.nix").write_text("{ }", encoding="utf-8")
            (root / "pkgs/linux-ringo/patches/0001.patch").write_text("diff a\n", encoding="utf-8")
            src_path = root / "pkgs/linux-ringo/source.json"
            uk.write_source_json_atomic(src_path, sample_source("7.4.0", "7.4", "7.4"))

            h1 = uk.compute_recipe_hash(root)
            rc = uk.main([
                "apply",
                "--root", str(root),
                "--version", "7.4.1",
                "--hash", "sha256-WeSkSScQEgwru7QwiiMBN9QOXDrd/aZW70QxU/AsXbY=",
                "--moniker", "stable",
                "--released", "2026-12-30",
            ])
            self.assertEqual(rc, 0)
            loaded = uk.load_source_json(src_path)
            self.assertEqual(loaded["version"], "7.4.1")
            self.assertEqual(loaded["srcVersion"], "7.4.1")
            self.assertEqual(loaded["branch"], "7.4")
            self.assertEqual(uk.compute_recipe_hash(root), h1)

            # Modifying a patch changes recipe-hash.
            (root / "pkgs/linux-ringo/patches/0001.patch").write_text("diff b\n", encoding="utf-8")
            self.assertNotEqual(uk.compute_recipe_hash(root), h1)

    def test_sync_local_fast_forward_preserves_unrelated_dirty_files(self) -> None:
        with tempfile.TemporaryDirectory(prefix="ringo-kernel-sync-ff-") as tmp:
            base = Path(tmp)
            bare = base / "origin.git"
            subprocess.run(["git", "init", "-q", "--bare", "-b", "master", str(bare)], check=True)

            seed = base / "seed"
            init_git_repo(seed)
            (seed / "pkgs/linux-ringo").mkdir(parents=True)
            uk.write_source_json_atomic(seed / "pkgs/linux-ringo/source.json", sample_source("7.4.0", "7.4", "7.4"))
            (seed / "pkgs/sources.json").write_text('{"claude-desktop":{"version":"1.0"}}\n', encoding="utf-8")
            (seed / "flake.lock").write_text('{"nodes":{}}\n', encoding="utf-8")
            commit_all(seed, "initial")
            subprocess.run(["git", "-C", str(seed), "remote", "add", "origin", str(bare)], check=True)
            subprocess.run(["git", "-C", str(seed), "push", "-q", "origin", "master"], check=True)

            local = base / "local"
            subprocess.run(["git", "clone", "-q", str(bare), str(local)], check=True)
            subprocess.run(["git", "-C", str(local), "config", "user.name", "Local User"], check=True)
            subprocess.run(["git", "-C", str(local), "config", "user.email", "local@example.invalid"], check=True)

            # Advance origin with kernel source.json only.
            uk.write_source_json_atomic(seed / "pkgs/linux-ringo/source.json", sample_source("7.4.1", "7.4.1", "7.4"))
            commit_all(seed, "chore(kernel): bump to 7.4.1-ringo4")
            subprocess.run(["git", "-C", str(seed), "push", "-q", "origin", "master"], check=True)

            # (a) Local unrelated dirty file (pkgs/sources.json) must survive fast-forward.
            (local / "pkgs/sources.json").write_text('{"claude-desktop":{"version":"1.1"}}\n', encoding="utf-8")
            rc = uk.main(["sync-local", "--root", str(local), "--json"])
            self.assertEqual(rc, 0)
            self.assertEqual(uk.load_source_json(local / "pkgs/linux-ringo/source.json")["version"], "7.4.1")
            self.assertIn('"1.1"', (local / "pkgs/sources.json").read_text(encoding="utf-8"))

            # (b) Local dirty source.json must skip cleanly without overwriting.
            uk.write_source_json_atomic(seed / "pkgs/linux-ringo/source.json", sample_source("7.4.2", "7.4.2", "7.4"))
            commit_all(seed, "chore(kernel): bump to 7.4.2-ringo4")
            subprocess.run(["git", "-C", str(seed), "push", "-q", "origin", "master"], check=True)
            uk.write_source_json_atomic(local / "pkgs/linux-ringo/source.json", sample_source("7.4.9", "7.4.9", "7.4"))
            rc_dirty = uk.main(["sync-local", "--root", str(local), "--json"])
            self.assertEqual(rc_dirty, 0)
            self.assertEqual(uk.load_source_json(local / "pkgs/linux-ringo/source.json")["version"], "7.4.9")

    def test_sync_local_diverged_respects_cache_gate(self) -> None:
        with tempfile.TemporaryDirectory(prefix="ringo-kernel-sync-div-") as tmp:
            base = Path(tmp)
            bare = base / "origin.git"
            subprocess.run(["git", "init", "-q", "--bare", "-b", "master", str(bare)], check=True)

            seed = base / "seed"
            init_git_repo(seed)
            (seed / "pkgs/linux-ringo").mkdir(parents=True)
            uk.write_source_json_atomic(seed / "pkgs/linux-ringo/source.json", sample_source("7.4.0", "7.4", "7.4"))
            (seed / "note.txt").write_text("base\n", encoding="utf-8")
            commit_all(seed, "initial")
            subprocess.run(["git", "-C", str(seed), "remote", "add", "origin", str(bare)], check=True)
            subprocess.run(["git", "-C", str(seed), "push", "-q", "origin", "master"], check=True)

            local = base / "local"
            subprocess.run(["git", "clone", "-q", str(bare), str(local)], check=True)
            subprocess.run(["git", "-C", str(local), "config", "user.name", "Local User"], check=True)
            subprocess.run(["git", "-C", str(local), "config", "user.email", "local@example.invalid"], check=True)

            # Diverge local and origin.
            (local / "note.txt").write_text("local change\n", encoding="utf-8")
            commit_all(local, "local commit")

            uk.write_source_json_atomic(seed / "pkgs/linux-ringo/source.json", sample_source("7.4.2", "7.4.2", "7.4"))
            commit_all(seed, "remote kernel bump")
            subprocess.run(["git", "-C", str(seed), "push", "-q", "origin", "master"], check=True)

            # Uncached candidate must be skipped.
            with mock.patch.object(uk, "evaluate_candidate_kernel_store_paths", return_value={"linux-ringo": ["/nix/store/aaa-k"]}), \
                 mock.patch.object(uk, "check_cache_presence", return_value={"cached": False, "missing": ["/nix/store/aaa-k"]}):
                rc_miss = uk.main(["sync-local", "--root", str(local), "--json"])
            self.assertEqual(rc_miss, 0)
            self.assertEqual(uk.load_source_json(local / "pkgs/linux-ringo/source.json")["version"], "7.4.0")

            # Cached candidate updates source.json cleanly.
            with mock.patch.object(uk, "evaluate_candidate_kernel_store_paths", return_value={"linux-ringo": ["/nix/store/aaa-k"]}), \
                 mock.patch.object(uk, "check_cache_presence", return_value={"cached": True, "missing": []}):
                rc_hit = uk.main(["sync-local", "--root", str(local), "--json"])
            self.assertEqual(rc_hit, 0)
            self.assertEqual(uk.load_source_json(local / "pkgs/linux-ringo/source.json")["version"], "7.4.2")

    def test_public_sync_includes_kernel_updater_and_candidate_workflow(self) -> None:
        sync_py = REPO_ROOT / "public-sync" / "sync.py"
        if not sync_py.is_file():
            self.skipTest("public-sync/sync.py only present in development repo")
        with tempfile.TemporaryDirectory(prefix="ringo-kernel-pub-audit-") as tmp:
            out_dir = Path(tmp) / "export"
            subprocess.run(
                ["python3", str(sync_py), "--src", str(REPO_ROOT), "--out", str(out_dir)],
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertTrue((out_dir / "pkgs/linux-ringo/source.json").is_file())
            self.assertTrue((out_dir / "pkgs/linux-ringo/update-kernel.py").is_file())
            self.assertTrue((out_dir / ".github/workflows/build-kernel-candidate.yml").is_file())
            self.assertFalse((out_dir / ".github/workflows/auto-update-kernel.yml").exists())
            self.assertEqual(
                uk.load_source_json(out_dir / "pkgs/linux-ringo/source.json"),
                uk.load_source_json(SOURCE_JSON_PATH),
            )


if __name__ == "__main__":
    unittest.main()
