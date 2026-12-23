"""Exercise Lossless.dll discovery via the `steam-dual-gpu --find-dll` binary."""

import functools
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
METADATA_LIMIT = 4 * 1024 * 1024


def _escape_vdf(text):
    return (
        text.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\t", "\\t")
    )


def dump_vdf(document, indent=0):
    lines = []
    pad = "\t" * indent
    for key, value in document.items():
        quoted_key = f'"{_escape_vdf(str(key))}"'
        if isinstance(value, dict):
            lines.append(f"{pad}{quoted_key}")
            lines.append(f"{pad}{{")
            lines.append(dump_vdf(value, indent + 1))
            lines.append(f"{pad}}}")
        else:
            quoted_val = f'"{_escape_vdf(str(value))}"'
            lines.append(f"{pad}{quoted_key}\t\t{quoted_val}")
    return "\n".join(lines)


@functools.lru_cache(maxsize=1)
def wrapper_binary():
    configured = os.environ.get("STEAM_DUAL_GPU_BIN")
    if configured:
        return configured
    output = subprocess.check_output(
        [
            "nix",
            "build",
            "--no-link",
            "--print-out-paths",
            "--no-update-lock-file",
            f"{ROOT}#steam-dual-gpu",
        ],
        text=True,
    ).strip()
    return str(Path(output) / "bin/steam-dual-gpu")


class DiscoveryTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.home = Path(self.temp.name) / "home"
        self.home.mkdir()
        self.root = self.home / ".local/share/Steam"

    def metadata(self, path, document):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(dump_vdf(document) + "\n", encoding="utf-8")

    def library_file(self, entries, root=None):
        self.metadata(
            (root or self.root) / "steamapps/libraryfolders.vdf",
            {"libraryfolders": entries},
        )

    def dll(self, library, install="Lossless Scaling", data=b"MZ-test"):
        path = library / "steamapps/common" / install / "Lossless.dll"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def find(self, environment=None):
        env = dict(os.environ)
        env["HOME"] = str(self.home)
        if environment and "XDG_DATA_HOME" in environment:
            env["XDG_DATA_HOME"] = environment["XDG_DATA_HOME"]
        else:
            env.pop("XDG_DATA_HOME", None)
        proc = subprocess.run(
            [wrapper_binary(), "--find-dll"],
            env=env,
            capture_output=True,
            text=True,
        )
        if proc.returncode == 0:
            self.assertEqual(proc.stderr, "")
            return Path(proc.stdout.rstrip("\n"))
        self.assertEqual(proc.returncode, 1)
        self.assertEqual(proc.stdout, "")
        return None

    def test_moved_from_external_library_to_client_root(self):
        old = Path(self.temp.name) / "former external/SteamLibrary"
        self.library_file({"0": {"path": str(self.root)}, "1": {"path": str(old)}})
        expected = self.dll(self.root)
        self.assertEqual(self.find(), expected)

    def test_root_copy_takes_precedence_over_registered_library_copy(self):
        external = Path(self.temp.name) / "external"
        self.library_file({"0": {"path": str(external)}})
        self.dll(external)
        expected = self.dll(self.root)
        self.assertEqual(self.find(), expected)

    def test_move_between_registered_libraries_is_detected_next_run(self):
        first, second = (Path(self.temp.name) / name for name in ["old disk", "new disk"])
        self.library_file({"1": {"path": str(first)}, "2": {"path": str(second)}})
        previous = self.dll(first)
        self.assertEqual(self.find(), previous)
        previous.unlink()
        expected = self.dll(second)
        self.assertEqual(self.find(), expected)

    def test_manifest_install_dir_and_escaped_unicode_library_path(self):
        external = Path(self.temp.name) / 'ゲーム \\ disk "quoted"'
        self.library_file({"0": {"path": str(self.root)}, "1": {"path": str(external)}})
        self.metadata(
            external / "steamapps/appmanifest_993090.acf",
            {"AppState": {"appid": "993090", "installdir": '別名 "Lossless"'}},
        )
        expected = self.dll(external, '別名 "Lossless"')
        self.assertEqual(self.find(), expected)

    def test_legacy_libraryfolders_layout(self):
        external = Path(self.temp.name) / "legacy library"
        self.metadata(
            self.root / "steamapps/libraryfolders.vdf",
            {"LibraryFolders": {"TimeNextStatsReport": "0", "1": str(external)}},
        )
        expected = self.dll(external)
        self.assertEqual(self.find(), expected)

    def test_stale_manifest_and_malformed_library_metadata_keep_known_root(self):
        manifest = self.root / "steamapps/appmanifest_993090.acf"
        self.metadata(manifest, {"AppState": {"appid": "993090", "installdir": "stale"}})
        (self.root / "steamapps/libraryfolders.vdf").write_text(
            '"libraryfolders"\n{\n"broken', encoding="utf-8"
        )
        expected = self.dll(self.root)
        self.assertEqual(self.find(), expected)

    def test_xdg_root_and_symlink_aliases(self):
        data = self.home / "custom data"
        actual = data / "Steam"
        expected = self.dll(actual)
        (self.home / ".steam").mkdir()
        (self.home / ".steam/steam").symlink_to(actual, target_is_directory=True)
        (self.home / ".steam/root").symlink_to(actual, target_is_directory=True)
        self.assertEqual(self.find({"XDG_DATA_HOME": str(data)}), expected)

    def test_empty_or_missing_dll_is_not_selected(self):
        external = Path(self.temp.name) / "installed"
        self.library_file({"1": {"path": str(external)}})
        self.dll(self.root, data=b"")
        self.assertIsNone(self.find())
        expected = self.dll(external)
        self.assertEqual(self.find(), expected)

    @unittest.skipIf(os.geteuid() == 0, "root can read files without read permission")
    def test_unreadable_root_dll_does_not_hide_accessible_library(self):
        external = Path(self.temp.name) / "accessible library"
        self.library_file({"1": {"path": str(external)}})
        self.dll(self.root).chmod(0)
        expected = self.dll(external)
        self.assertEqual(self.find(), expected)

    def test_oversized_metadata_is_ignored_without_losing_known_root(self):
        metadata = self.root / "steamapps/libraryfolders.vdf"
        metadata.parent.mkdir(parents=True)
        metadata.write_bytes(b" " * (METADATA_LIMIT + 1))
        expected = self.dll(self.root)
        self.assertEqual(self.find(), expected)

    def test_relative_library_and_parent_traversal_are_not_followed(self):
        self.library_file({"1": {"path": "relative library"}})
        self.metadata(
            self.root / "steamapps/appmanifest_993090.acf",
            {"AppState": {"appid": "993090", "installdir": "../../elsewhere"}},
        )
        expected = self.dll(self.root)
        self.assertEqual(self.find(), expected)

    def test_cli_stdout_is_only_resolved_path_and_missing_error_goes_to_stderr(self):
        env = dict(os.environ, HOME=str(self.home), XDG_DATA_HOME=str(self.home / ".local/share"))
        missing = subprocess.run(
            [wrapper_binary(), "--find-dll"], env=env, capture_output=True, text=True
        )
        self.assertEqual(missing.returncode, 1)
        self.assertEqual(missing.stdout, "")
        self.assertIn("--dll PATH", missing.stderr)
        expected = self.dll(self.root)
        present = subprocess.run(
            [wrapper_binary(), "--find-dll"], env=env, capture_output=True, text=True
        )
        self.assertEqual(present.returncode, 0)
        self.assertEqual(present.stdout, str(expected) + "\n")
        self.assertEqual(present.stderr, "")


if __name__ == "__main__":
    unittest.main()
