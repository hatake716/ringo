"""Run with python3 tests/steam_gpu_topology.py. Builds and exercises the Steam launcher
against simulated GPUs in an unprivileged mount namespace, without a Windows VM.
"""

import fcntl
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory


ROOT = Path(__file__).resolve().parents[1]


def build_binary(attribute, name):
    output = subprocess.check_output(
        ["nix", "build", "--no-link", "--print-out-paths", "--no-update-lock-file",
         f"{ROOT}#{attribute}"], text=True,
    ).strip()
    for root in output.splitlines():
        candidate = Path(root) / "bin" / name
        if candidate.exists():
            return candidate
    return Path(output.splitlines()[0]) / "bin" / name


def add_radeon(sysfs, bdf, subsystem, render_index):
    dev = sysfs / "bus/pci/devices" / bdf
    render = f"renderD{render_index}"
    node = sysfs / "class/drm" / render
    node.mkdir(parents=True)
    dev.mkdir(parents=True)
    (node / "device").symlink_to("/sys/bus/pci/devices/" + bdf)
    (dev / "driver").symlink_to("/sys/drivers/amdgpu")
    (dev / "class").write_text("0x030000\n")
    vendor, device = subsystem.split(":")
    (dev / "subsystem_vendor").write_text(vendor + "\n")
    (dev / "subsystem_device").write_text(device + "\n")
    (dev / "drm").mkdir()
    (dev / "drm" / render).touch()


def check(root, wrapper, bwrap):
    sysfs = root / "sys"
    locks = root / "locks"
    locks.mkdir()
    lock = locks / "win11-gpu.lock"
    lock.touch()
    dll = root / "Lossless.dll"
    dll.write_bytes(b"MZ")
    # Vulkan cannot enumerate this synthetic ASRock. Use the test helper hook so
    # steam-dual-gpu resolves the exact PCI argument to a known Vulkan UUID.
    uuid_helper = locks / "gpu-uuid"
    uuid_helper.write_text(
        "#!/bin/sh\n"
        "case \"$1\" in\n"
        "  0000:0d:04.1) echo test-asrock-uuid ;;\n"
        "  0000:12:01.0) echo test-asus-uuid ;;\n"
        "esac\n"
    )
    uuid_helper.chmod(0o755)

    def run(*args):
        return subprocess.check_output([
            bwrap, "--ro-bind", "/", "/", "--dev", "/dev", "--ro-bind", sysfs, "/sys",
            "--ro-bind", locks, "/run/lock",
            "--setenv", "STEAM_DUAL_GPU_UUID_HELPER", "/run/lock/gpu-uuid",
            wrapper, "--no-gamemode", "--dll", dll, *args,
        ], text=True)

    def env(*args):
        return dict(line.split("=", 1) for line in run(*args, "--print-env").splitlines()
                    if "=" in line)

    def assert_asus_only(*args):
        selected = env(*args)
        assert selected["RENDER_PCI"] == "0000:12:01.0"
        assert selected["DRI_PRIME"] == "pci-0000_12_01_0"
        assert selected["DISABLE_LSFGVK"] == "1" and "LSFGVK_GPU" not in selected
        assert selected["MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE"] == "1"

    def assert_game_lock(expected, *extra_args):
        # Even a pressure-vessel/Proton child that closes inherited FDs must
        # keep the launcher lease whenever ASRock is used (Render or FG), and leave it free for ASUS alone.
        code = """import fcntl, os, sys
assert "STEAM_DUAL_GPU_UUID_HELPER" not in os.environ
os.closerange(3, 1024)
with open('/run/lock/win11-gpu.lock') as stream:
    try:
        fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        busy = False
    except BlockingIOError:
        busy = True
    assert busy == (sys.argv[1] == 'True')
"""
        run(*extra_args, "--", sys.executable, "-c", code, str(expected))
        with lock.open() as stream:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)

    add_radeon(sysfs, "0000:12:01.0", "0x1043:0x060d", 131)
    assert_asus_only()
    assert_game_lock(False)
    add_radeon(sysfs, "0000:0d:04.1", "0x1849:0x5324", 128)

    # Wide/unspecified PCIe auto-selects display-render: ASUS (display GPU) renders, ASRock (PCIe 4.0 x16) handles FG.
    dual = env()
    assert dual["ROLE"] == "display-render"
    assert dual["RENDER_PCI"] == "0000:12:01.0" and dual["FG_PCI"] == "0000:0d:04.1"
    assert dual["LSFGVK_GPU"] == "0000:0d:04.1" and dual["DXVK_FILTER_DEVICE_UUID"] == "test-asus-uuid"
    assert_game_lock(True)

    # Simulate narrow B550 PCIe 3.0 x4 on ASUS + wide PCIe 4.0 x16 on ASRock:
    # auto defaults to single-native on ASUS without locking ASRock, while --fg opts into single-fg.
    (sysfs / "bus/pci/devices/0000:12:01.0/current_link_speed").write_text("8.0 GT/s PCIe\n")
    (sysfs / "bus/pci/devices/0000:12:01.0/current_link_width").write_text("4\n")
    (sysfs / "bus/pci/devices/0000:0d:04.1/current_link_speed").write_text("16.0 GT/s PCIe\n")
    (sysfs / "bus/pci/devices/0000:0d:04.1/current_link_width").write_text("16\n")
    narrow_auto = env()
    assert narrow_auto["ROLE"] == "single-native"
    assert narrow_auto["RENDER_PCI"] == "0000:12:01.0" and narrow_auto.get("FG_PCI", "") == ""
    assert narrow_auto.get("LSFGVK_GPU", "") == ""
    assert narrow_auto["DISABLE_LSFGVK_DUAL_GPU"] == "1"
    assert narrow_auto["MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE"] == "1"
    assert_game_lock(False)

    narrow_fg = env("--fg")
    assert narrow_fg["ROLE"] == "single-fg"
    assert narrow_fg["RENDER_PCI"] == "0000:12:01.0" and narrow_fg["FG_PCI"] == "0000:12:01.0"
    assert narrow_fg["LSFGVK_FLOW_SCALE"] == "0.75"
    assert narrow_fg.get("LSFGVK_GPU", "") == ""
    assert_game_lock(False, "--fg")

    # Explicit display-render still overrides auto when dual-GPU VRAM offload is wanted.
    explicit_dual = env("--role", "display-render")
    assert explicit_dual["ROLE"] == "display-render"
    assert explicit_dual["RENDER_PCI"] == "0000:12:01.0" and explicit_dual["FG_PCI"] == "0000:0d:04.1"
    assert explicit_dual["LSFGVK_GPU"] == "0000:0d:04.1"
    assert_game_lock(True, "--role", "display-render")

    # compute-render role preserves ASRock render + ASUS FG.
    compute = env("--role", "compute-render")
    assert compute["ROLE"] == "compute-render"
    assert compute["RENDER_PCI"] == "0000:0d:04.1" and compute["FG_PCI"] == "0000:12:01.0"
    assert compute["LSFGVK_GPU"] == "0000:12:01.0" and compute["DXVK_FILTER_DEVICE_UUID"] == "test-asrock-uuid"
    assert_game_lock(True, "--role", "compute-render")

    # single-fg role runs FG on ASUS alone and does not hold ASRock VM lease.
    single = env("--role", "single-fg")
    assert single["ROLE"] == "single-fg"
    assert single["RENDER_PCI"] == "0000:12:01.0" and single["FG_PCI"] == "0000:12:01.0"
    assert single["LSFGVK_FLOW_SCALE"] == "0.75"
    assert single.get("LSFGVK_GPU", "") == ""
    assert_game_lock(False, "--role", "single-fg")

    with lock.open() as stream:
        fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert_asus_only()
        assert_asus_only("--render-pci", "0000:0d:04.1", "--fg-pci", "0000:12:01.0")
    lock.unlink()
    assert env()["RENDER_PCI"] == "0000:12:01.0"  # generations without a VM lock
    assert env("--role", "compute-render")["RENDER_PCI"] == "0000:0d:04.1"


if __name__ == "__main__":
    wrapper = build_binary("steam-dual-gpu", "steam-dual-gpu")
    bwrap = build_binary("nixosConfigurations.nixos.pkgs.bubblewrap", "bwrap")
    with TemporaryDirectory() as directory:
        check(Path(directory), wrapper, bwrap)
    print("Steam GPU selection and VM lease checks passed")
