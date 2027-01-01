#!/usr/bin/env python3
"""
Ringo Kernel v4-gpucc (`7.4.0-ringo4-gpucc`) Unified GPU Build & Verification Engine.

Replaces LLVM/Rust kernel components with pure C (`CONFIG_RUST=n`) and builds
~87% of kernel C translation units (+ all *.mod.c) on AMD Radeon GPUs via `gpucc`,
delegating real-hardware-specific + ROCm/KFD TTM/IOMMU/DMA paths (`REAL_HW_CPU_CC_PREFIXES`, ~8%) and
core OS latency/boot hotpaths (~5%, ~577 TUs) to CPU GCC:
  1. prepare         - Resolve Nix recipe/src/config, unpack Linux 7.4, apply Ringo
                       C files + patches 0001..0010, run olddefconfig + prepare + objtool
  2. builtin         - Capture 100% of built-in C TUs, compile via `gpucc-client`
                       daemon, run objtool, link LZ4 bzImage + vmlinux
  3. modules-capture - Capture 100% of loadable module leaf C TUs (`modules.order`)
  4. modules-gpu     - Compile 100% of loadable module C TUs via `gpucc-client`, run objtool
  5. modules-link    - Relink composite module .o, run modpost, compile 100% of
                       `*.mod.c` + `scripts/module-common.c` via `gpucc-client`, link `.ko`
  6. v4l2loopback    - Capture & compile out-of-tree `v4l2loopback.c` and `.mod.c` via
                       `gpucc-client`, link `v4l2loopback.ko`, verify vermagic
  7. stage           - Stage bzImage, vmlinux, `.config`, System.map, modules + depmod
  8. qemu            - Boot staged kernel + initramfs (BusyBox + kmod) in QEMU/KVM
                       and verify Ringo sysctls, /proc views, bore-io, ntsync, zram,
                       v4l2loopback, sch_cake, ext4, loopback, zero oops/panics

Usage:
  ./update.sh build-kernel-gpucc [--phase all] [--clean] [--only-failed]
"""

from __future__ import annotations

import argparse
import collections
import concurrent.futures
import fcntl
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve()
REPO_ROOT = SCRIPT_PATH.parents[2]
SOURCE_JSON_PATH = SCRIPT_PATH.parent / "source.json"
PATCHES_DIR = SCRIPT_PATH.parent / "patches"

ALL_PHASES = [
    "prepare",
    "builtin",
    "modules-capture",
    "modules-gpu",
    "modules-link",
    "v4l2loopback",
    "stage",
    "qemu",
]

# Real-hardware-specific + ROCm/KFD TTM/IOMMU/DMA paths delegated to CPU GCC by default
# (~8% of C TUs; remaining non-excluded kernel C TUs + all *.mod.c compile on GPU via gpucc).
REAL_HW_CPU_CC_PREFIXES = (
    "drivers/iommu/",
    "drivers/gpu/drm/ttm/",
    "kernel/dma/",
    "arch/x86/platform/efi/",
    "drivers/firmware/efi/",
    "drivers/gpu/drm/amd/",
)

# Core OS hotpaths (~4.4% of C TUs; 547 TUs) delegated to CPU GCC -O2 so boot
# speed, page faults, fork, VFS/ext4, Wayland/D-Bus IPC, core DRM, and HID/evdev
# input run at native -O2 speed while keeping ~87-88% GPU compilation.
HOTPATH_CPU_CC_PREFIXES = (
    "mm/",
    "kernel/sched/",
    "kernel/locking/",
    "kernel/rcu/",
    "kernel/time/",
    "kernel/irq/",
    "kernel/futex/",
    "kernel/entry/",
    "fs/ext4/",
    "net/unix/",
    "net/core/",
    "arch/x86/mm/",
    "arch/x86/entry/",
    "arch/x86/lib/",
    "lib/zstd/",
    "lib/lz4/",
)

HOTPATH_CPU_CC_EXACT_FILES = frozenset((
    "kernel/fork.c",
    "kernel/exit.c",
    "kernel/signal.c",
    "kernel/softirq.c",
    "kernel/workqueue.c",
    "lib/maple_tree.c",
    "lib/xarray.c",
    "lib/rbtree.c",
    "lib/string.c",
    "lib/bitmap.c",
    "lib/find_bit.c",
    "lib/iov_iter.c",
    "lib/idr.c",
    "lib/radix-tree.c",
    "lib/rhashtable.c",
    "drivers/hid/hid-core.c",
    "drivers/hid/hid-input.c",
    "drivers/hid/usbhid/hid-core.c",
    "drivers/input/input.c",
    "drivers/input/evdev.c",
    "drivers/gpu/drm/drm_buddy.c",
    "drivers/gpu/drm/drm_exec.c",
    "drivers/gpu/drm/drm_suballoc.c",
    "drivers/gpu/drm/drm_gem_ttm_helper.c",
    "drivers/gpu/drm/drm_fbdev_ttm.c",
    "drivers/gpu/drm/drm_gpusvm.c",
    "drivers/gpu/drm/drm_gpuvm.c",
    "drivers/gpu/ringo_gpu_c.c",
    "drivers/gpu/ringo_gpu_ffi.c",
))

EXCLUDED_CC_PREFIXES = (
    "scripts/",
    "tools/",
    "arch/x86/tools/",
    "arch/x86/boot/",
    "arch/x86/realmode/",
    "arch/x86/entry/vdso/",
    "arch/x86/purgatory/",
    "drivers/firmware/efi/libstub/",
    *REAL_HW_CPU_CC_PREFIXES,
)


def is_module_compile_args(args: list[str]) -> bool:
    for idx, tok in enumerate(args):
        if tok == "-DMODULE" or (tok == "-D" and idx + 1 < len(args) and args[idx + 1] == "MODULE"):
            return True
    return False


def is_cpu_delegated_tu(norm_src: str, norm_obj: str, args: list[str]) -> bool:
    if any(norm_obj.startswith(p) or norm_src.startswith(p) for p in EXCLUDED_CC_PREFIXES):
        return True
    if any(norm_obj.startswith(p) or norm_src.startswith(p) for p in HOTPATH_CPU_CC_PREFIXES):
        return True
    if norm_src in HOTPATH_CPU_CC_EXACT_FILES:
        return True
    # Top-level core VFS files (`fs/*.c`) without pulling in modular filesystems
    if norm_src.startswith("fs/") and norm_src.count("/") == 1:
        return True
    # Built-in core DRM (`drivers/gpu/drm/*` when not compiling a loadable module)
    if not is_module_compile_args(args) and (
        norm_src.startswith("drivers/gpu/drm/") or norm_obj.startswith("drivers/gpu/drm/")
    ):
        return True
    return False

FATAL_LOG_RE = re.compile(
    r"Kernel panic|Oops:|BUG:|WARNING:|Call Trace:|UBSAN:|KASAN:|segfault|Bad page|"
    r"general protection fault|rcu_sched|soft lockup|hung_task"
)
BENIGN_SRSO_SUBSTR = "kernel not compiled with MITIGATION_SRSO"


def default_work_dir() -> Path:
    xdg = os.environ.get("XDG_CACHE_HOME")
    base = Path(xdg) if xdg else (Path.home() / ".cache")
    return base / "ringo" / "kernel-gpucc"


def resolve_gpucc_bins(gpucc_dir_arg: str | None) -> tuple[Path, Path]:
    candidates: list[Path] = []
    if gpucc_dir_arg:
        candidates.append(Path(gpucc_dir_arg))
    env_dir = os.environ.get("RINGO_GPUCC_DIR")
    if env_dir:
        candidates.append(Path(env_dir))
    which_gpucc = shutil.which("gpucc")
    if which_gpucc:
        candidates.append(Path(which_gpucc).resolve().parent)
    candidates.append(Path.home() / "git" / "gpucc-ROCm-HIP" / "build")
    candidates.append(Path.home() / "git" / "gpucc-ROCm-HIP")

    for base in candidates:
        g = base / "gpucc"
        c = base / "gpucc-client"
        if g.is_file() and os.access(g, os.X_OK) and c.is_file() and os.access(c, os.X_OK):
            return g.resolve(), c.resolve()
        gb = base / "build" / "gpucc"
        cb = base / "build" / "gpucc-client"
        if gb.is_file() and os.access(gb, os.X_OK) and cb.is_file() and os.access(cb, os.X_OK):
            return gb.resolve(), cb.resolve()

    raise SystemExit(
        "ERROR: Could not locate `gpucc` and `gpucc-client`. "
        "Pass --gpucc-dir DIR or set RINGO_GPUCC_DIR."
    )


def ensure_kernel_dev_env() -> None:
    if os.environ.get("RINGO_IN_KERNEL_SHELL") == "1":
        return
    required = ["make", "gcc", "ld.bfd", "as", "ar", "nm", "objcopy", "readelf", "bison", "flex", "bc", "kmod", "mkfs.ext4", "cpio", "qemu-system-x86_64"]
    if all(shutil.which(cmd) for cmd in required):
        return
    if not shutil.which("nix"):
        missing = [c for c in required if not shutil.which(c)]
        raise SystemExit(f"ERROR: Missing required build tools ({missing}) and `nix` not found.")
    env = os.environ.copy()
    env["RINGO_IN_KERNEL_SHELL"] = "1"
    cmd = [
        "nix",
        "develop",
        "--no-update-lock-file",
        f"{REPO_ROOT}#kernel",
        "-c",
        sys.executable,
        str(SCRIPT_PATH),
        *sys.argv[1:],
    ]
    os.execvpe("nix", cmd, env)


def req_bin(name: str) -> str:
    p = shutil.which(name)
    if not p:
        raise SystemExit(f"Required tool `{name}` not found in PATH.")
    return p


def resolve_kmod_bin(name: str = "depmod") -> str:
    kmod = shutil.which("kmod")
    if kmod:
        sibling = Path(kmod).parent / name
        if sibling.exists():
            return str(sibling)
        if name == "kmod":
            return kmod
    return req_bin(name)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 16)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def load_source_meta() -> tuple[str, str, str]:
    data = json.loads(SOURCE_JSON_PATH.read_text(encoding="utf-8"))
    ver = data["version"]
    local = data["localVersion"]
    return ver, local, f"{ver}{local}"


def parse_depfile_and_io(args: list[str]):
    src = None
    out_obj = None
    depfile = None
    has_c_flag = False
    is_pp_or_asm_only = False
    i = 0
    while i < len(args):
        a = args[i]
        if a == "-c":
            has_c_flag = True
        elif a in ("-E", "-S", "-v", "--version", "-dumpversion", "-dumpmachine", "-print-file-name", "-print-libgcc-file-name"):
            is_pp_or_asm_only = True
        elif a.startswith("-print-"):
            is_pp_or_asm_only = True
        elif a == "-o" and i + 1 < len(args):
            out_obj = args[i + 1]
            i += 1
        elif a.startswith("-Wp,-MMD,") or a.startswith("-Wp,-MD,"):
            depfile = a.split(",", 2)[2]
        elif a in ("-MF", "-MT", "-MQ") and i + 1 < len(args):
            if a == "-MF":
                depfile = args[i + 1]
            i += 1
        elif not a.startswith("-") and a != "-":
            if a.endswith((".c", ".S", ".s")) or a == "/dev/null":
                src = a
        i += 1
    return has_c_flag, is_pp_or_asm_only, src, out_obj, depfile


def _rel_or_abs(path_str: str, base: Path) -> str:
    p = Path(path_str)
    if p.is_absolute():
        try:
            return os.path.normpath(str(p.resolve().relative_to(base.resolve())))
        except ValueError:
            return os.path.normpath(str(p.resolve()))
    return os.path.normpath(path_str)


def _rel_from_bases(path_str: str, bases: list[Path]) -> str:
    raw = Path(path_str)
    cand = raw.resolve() if raw.is_absolute() else (Path.cwd() / raw).resolve()
    for base in bases:
        try:
            return os.path.normpath(str(cand.relative_to(base.resolve())))
        except ValueError:
            pass
    return os.path.normpath(path_str)


def handle_capture_cc_mode() -> None:
    real_cc = os.environ.get("GPUCC_REAL_CC") or req_bin("gcc")
    stub_obj = os.environ["GPUCC_EMPTY_STUB_O"]
    manifest_path = os.environ["GPUCC_MANIFEST_PATH"]
    capture_base = Path(os.environ["GPUCC_CAPTURE_BASE"])
    srctree_env = os.environ.get("GPUCC_SRCTREE")
    srctree_path = Path(srctree_env).resolve() if srctree_env else None
    rel_bases = [capture_base] + ([srctree_path] if srctree_path is not None else [])

    args = sys.argv[2:]
    has_c, is_pp_asm, src, out_obj, depfile = parse_depfile_and_io(args)

    norm_obj = _rel_from_bases(out_obj, [capture_base]) if out_obj else ""
    norm_src = _rel_from_bases(src, rel_bases) if src else ""

    if os.environ.get("GPUCC_LINK_MODE") == "1":
        if (
            has_c
            and not is_pp_asm
            and src
            and out_obj
            and src.endswith(".c")
            and norm_src not in ("init/version-timestamp.c", ".vmlinux.export.c")
            and not norm_src.startswith(".tmp_vmlinux")
            and not is_cpu_delegated_tu(norm_src, norm_obj, args)
        ):
            sys.stderr.write(
                f"ERROR: GPUCC_LINK_MODE=1 refused compiling kernel C TU on CPU during link: "
                f"{norm_src} -> {norm_obj}\n"
            )
            sys.exit(2)
        os.execv(real_cc, [real_cc] + args)

    capture_modfinal_only = os.environ.get("GPUCC_CAPTURE_MODFINAL") == "1"
    is_modfinal_c = bool(src) and (
        norm_src.endswith(".mod.c") or os.path.basename(norm_src) == "module-common.c"
    )

    if capture_modfinal_only:
        should_delegate = not (has_c and not is_pp_asm and src and out_obj and is_modfinal_c)
        if has_c and not is_pp_asm and src and out_obj and src.endswith(".c") and not is_modfinal_c:
            if (
                norm_src not in ("init/version-timestamp.c", ".vmlinux.export.c")
                and not norm_src.startswith(".tmp_vmlinux")
                and not is_cpu_delegated_tu(norm_src, norm_obj, args)
            ):
                sys.stderr.write(
                    f"ERROR: GPUCC_CAPTURE_MODFINAL=1 unexpected regular C compile: {norm_src}\n"
                )
                sys.exit(2)
    else:
        should_delegate = (
            not has_c
            or is_pp_asm
            or not src
            or not out_obj
            or not src.endswith(".c")
            or norm_src in ("init/version-timestamp.c", ".vmlinux.export.c")
            or norm_src.startswith(".tmp_vmlinux")
            or is_cpu_delegated_tu(norm_src, norm_obj, args)
        )

    if should_delegate:
        os.execv(real_cc, [real_cc] + args)

    os.makedirs(os.path.dirname(os.path.abspath(out_obj)), exist_ok=True)
    shutil.copyfile(stub_obj, out_obj)
    if depfile:
        os.makedirs(os.path.dirname(os.path.abspath(depfile)), exist_ok=True)
        with open(depfile, "w", encoding="utf-8") as df:
            df.write(f"{out_obj}: {src}\n")

    if srctree_path is not None or Path(src).is_absolute():
        compile_src = str((Path.cwd() / src).resolve())
    else:
        compile_src = norm_src

    lock_path = manifest_path + ".lock"
    rec = json.dumps({"src": compile_src, "src_rel": norm_src, "obj": norm_obj, "args": args}) + "\n"
    with open(lock_path, "a", encoding="utf-8") as lf:
        fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
        with open(manifest_path, "a", encoding="utf-8") as mf:
            mf.write(rec)
        fcntl.flock(lf.fileno(), fcntl.LOCK_UN)


def ensure_empty_stub_o(work: Path) -> Path:
    stub = work / "empty_stub.o"
    if stub.exists():
        return stub
    work.mkdir(parents=True, exist_ok=True)
    asm_bin = os.environ.get("GPUCC_AS") or req_bin("as")
    asm_txt = "\t.section .note.gpucc_stub,\"\",@note\n\t.local __gpucc_stub_local\n__gpucc_stub_local:\n"
    subprocess.run([asm_bin, "--64", "-o", str(stub), "-"], input=asm_txt, text=True, check=True)
    return stub


def write_capture_stub_script(work: Path) -> Path:
    stub_cc = work / "capture_cc.sh"
    stub_cc.write_text(
        f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(SCRIPT_PATH))} --capture-cc \"$@\"\n",
        encoding="utf-8",
    )
    stub_cc.chmod(0o755)
    return stub_cc


def kbuild_base_args() -> list[str]:
    return [
        "ARCH=x86_64",
        f"HOSTCC={req_bin('gcc')}",
        f"LD={req_bin('ld.bfd')}",
        f"AR={req_bin('ar')}",
        f"NM={req_bin('nm')}",
        f"STRIP={req_bin('strip')}",
        f"OBJCOPY={req_bin('objcopy')}",
        f"OBJDUMP={req_bin('objdump')}",
        f"READELF={req_bin('readelf')}",
        f"DEPMOD={resolve_kmod_bin('depmod')}",
    ]


def nix_build_store_paths(attrs: list[str]) -> dict[str, Path]:
    cmd = [
        "nix",
        "build",
        "--no-link",
        "--print-out-paths",
        "--no-update-lock-file",
        *[f"{REPO_ROOT}#{a}" for a in attrs],
    ]
    out = subprocess.check_output(cmd, text=True).splitlines()
    if len(out) != len(attrs):
        raise SystemExit(f"Expected {len(attrs)} store paths from nix build, got {len(out)}: {out}")
    return {a: Path(p.strip()) for a, p in zip(attrs, out)}


def stem_ident(src_rel: str) -> str:
    s = Path(src_rel).stem
    return "".join(ch if (ch.isalnum() or ch == "_") else "_" for ch in s)


def parse_kbuild_tu_flags(
    args: list[str],
    src_rel: str,
    srctree: Path | None = None,
    objtree: Path | None = None,
) -> tuple[tuple[str, ...], tuple[tuple[str, str], ...], dict[str, str]]:
    non_inc: list[str] = []
    incs: list[tuple[str, str]] = []
    meta: dict[str, str] = {
        "basename": "",
        "modname": "",
        "modident": "",
        "modfile": "",
    }
    i = 0
    keep_single = {
        "-nostdinc",
        "-funsigned-char",
        "-fsigned-char",
        "-mno-sse",
        "-mno-sse2",
        "-msse",
        "-msse2",
        "-mhard-float",
        "-msoft-float",
        "-mno-red-zone",
        "-fno-PIE",
        "-fno-pie",
        "-fstack-protector",
        "-fstack-protector-strong",
        "-fstack-protector-all",
        "-fno-stack-protector",
    }
    keep_prefixes = (
        "-mcmodel=",
        "-std=",
        "-fcf-protection=",
        "-mindirect-branch=",
        "-mfunction-return=",
        "-mharden-sls=",
        "-mstack-protector-guard=",
        "-mstack-protector-guard-reg=",
        "-mstack-protector-guard-symbol=",
        "-fmacro-prefix-map=",
        "-ffile-prefix-map=",
    )
    inc_slot: int | None = None

    def record_inc(flag_kind: str, dir_val: str) -> None:
        nonlocal inc_slot
        if inc_slot is None:
            inc_slot = len(non_inc)
            non_inc.append("__INC_PLACEHOLDER__")
        incs.append((flag_kind, dir_val))

    def rewrite_kbuild_def(body: str) -> str:
        for prefix, mkey, macro_tok in (
            ("KBUILD_BASENAME=", "basename", "__GPUCC_TU_BASENAME__"),
            ("KBUILD_MODNAME=", "modname", "__GPUCC_TU_MODNAME__"),
            ("__KBUILD_MODNAME=", "modident", "__GPUCC_TU_MODIDENT__"),
            ("KBUILD_MODFILE=", "modfile", "__GPUCC_TU_MODFILE__"),
        ):
            if body.startswith(prefix):
                rhs = body[len(prefix) :]
                if "\t" not in rhs and "\n" not in rhs:
                    meta[mkey] = rhs
                    return prefix + macro_tok
                return body
        return body

    while i < len(args):
        a = args[i]
        if a in keep_single or a.startswith(keep_prefixes):
            non_inc.append(a)
        elif a in ("-I", "-isystem", "-D", "-U", "-include", "-imacros") and i + 1 < len(args):
            val = args[i + 1]
            if a in ("-I", "-isystem"):
                if "/lib/clang/" in val or "/lib/gcc/" in val or "/include-fixed" in val:
                    i += 2
                    continue
                record_inc(a, val)
                i += 2
                continue
            if a == "-D":
                if val == "WARN_CONTEXT_ANALYSIS":
                    i += 2
                    continue
                val = rewrite_kbuild_def(val)
            non_inc.extend([a, val])
            i += 1
        elif a.startswith(("-I", "-isystem", "-D", "-U")):
            if a.startswith(("-I", "-isystem")):
                if "/lib/clang/" in a or "/lib/gcc/" in a or "/include-fixed" in a:
                    i += 1
                    continue
                pref = "-isystem" if a.startswith("-isystem") else "-I"
                record_inc(pref, a[len(pref) :])
                i += 1
                continue
            if a == "-DWARN_CONTEXT_ANALYSIS":
                i += 1
                continue
            if a.startswith("-D"):
                a = "-D" + rewrite_kbuild_def(a[2:])
            non_inc.append(a)
        i += 1

    non_inc.extend(["-D__GNUC__=13", "-D__GNUC_MINOR__=3", "-D__GNUC_PATCHLEVEL__=0"])
    if os.path.normpath(src_rel) == "lib/string_helpers.c":
        fortify_inc = "include/linux/fortify-string.h"
        if srctree is not None and (srctree / fortify_inc).is_file():
            fortify_inc = str((srctree / fortify_inc).resolve())
        non_inc.extend(["-include", fortify_inc])
    for base_dir in (srctree, objtree):
        if base_dir is not None:
            pm = f"-fmacro-prefix-map={base_dir.resolve()}/="
            if pm not in non_inc:
                non_inc.append(pm)
    return tuple(non_inc), tuple(incs), meta


def group_tus_for_manifest(
    tus: list[dict],
    srctree: Path | None = None,
    objtree: Path | None = None,
) -> list[tuple[tuple[str, ...], list[tuple[dict, dict]]]]:
    by_non_inc: dict[tuple[str, ...], list[tuple[dict, tuple[tuple[str, str], ...], dict[str, str]]]] = (
        collections.defaultdict(list)
    )
    for it in tus:
        non_inc, incs, meta = parse_kbuild_tu_flags(
            it["args"],
            it.get("src_rel") or it["src"],
            srctree=srctree,
            objtree=objtree,
        )
        by_non_inc[non_inc].append((it, incs, meta))

    raw_groups: dict[tuple[str, ...], list[tuple[dict, dict]]] = collections.defaultdict(list)
    for non_inc, entries in by_non_inc.items():
        base_incs = collections.Counter(incs for _, incs, _ in entries).most_common(1)[0][0]
        base_len = len(base_incs)

        def build_flg(shared_incs: tuple[tuple[str, str], ...]) -> tuple[str, ...]:
            out: list[str] = []
            flat_inc = [x for pair in shared_incs for x in pair]
            placed = False
            for tok in non_inc:
                if tok == "__INC_PLACEHOLDER__":
                    out.extend(flat_inc)
                    placed = True
                else:
                    out.append(tok)
            if not placed:
                out = flat_inc + out
            return tuple(out)

        base_flg = build_flg(base_incs)
        for it, incs, meta in entries:
            m: dict = dict(meta)
            if len(incs) >= base_len and incs[:base_len] == base_incs:
                m["extra_inc_dirs"] = [val for _, val in incs[base_len:]]
                raw_groups[base_flg].append((it, m))
            else:
                m["extra_inc_dirs"] = []
                raw_groups[build_flg(incs)].append((it, m))

    ordered: list[tuple[tuple[str, ...], list[tuple[dict, dict]]]] = []
    for flg, items_meta in sorted(raw_groups.items(), key=lambda kv: (-len(kv[1]), kv[1][0][0]["src"])):
        sub_batches: list[list[tuple[dict, dict]]] = []
        seen_per_batch: list[set[str]] = []
        for entry in items_meta:
            src_key = os.path.normpath(entry[0]["src"])
            placed = False
            for sb, seen in zip(sub_batches, seen_per_batch):
                if src_key not in seen:
                    seen.add(src_key)
                    sb.append(entry)
                    placed = True
                    break
            if not placed:
                sub_batches.append([entry])
                seen_per_batch.append({src_key})
        for sb in sub_batches:
            ordered.append((flg, sb))
    ordered.sort(key=lambda kv: (-len(kv[1]), kv[1][0][0]["src"]))
    return ordered


def parse_gpucc_profile(text: str) -> dict[str, float | int]:
    res: dict[str, float | int] = {}
    m = re.search(
        r"Arch=(\w+) TUs=(\d+) Waves=(\d+) Funcs=(\d+) Tokens=(\d+) PP=([\d.]+)MB Code=([\d.]+)KB",
        text,
    )
    if m:
        res["tus"] = int(m.group(2))
        res["waves"] = int(m.group(3))
        res["funcs"] = int(m.group(4))
        res["tokens"] = int(m.group(5))
        res["pp_mb"] = float(m.group(6))
        res["code_kb"] = float(m.group(7))
    for k, v in re.findall(r"([A-Za-z0-9_+()]+)=([\d.]+)ms", text):
        res[k] = float(v)
    return res


def gpu_env() -> dict[str, str]:
    env = os.environ.copy()
    if not env.get("GPUCC_AS"):
        env["GPUCC_AS"] = req_bin("as")
    return env


def run_gpucc_batch(
    exe: Path,
    flg: tuple[str, ...],
    items_meta: list[tuple[dict, dict]],
    out_dir: Path,
    cwd: Path,
    sock_path: Path | None = None,
    timeout_s: int = 180,
) -> tuple[subprocess.CompletedProcess[str], float]:
    out_dir.mkdir(parents=True, exist_ok=True)
    srcs = [it["src"] for it, _ in items_meta]
    outs = expected_obj_paths(srcs, out_dir)
    tsv_lines: list[str] = []
    for (it, meta), out_p in zip(items_meta, outs):
        cols = [
            it["src"],
            str(out_p),
            meta["basename"],
            meta["modname"],
            meta["modident"],
            meta["modfile"],
        ] + meta.get("extra_inc_dirs", [])
        tsv_lines.append("\t".join(cols))
    tsv_path = out_dir / "tu_manifest.tsv"
    tsv_path.write_text("\n".join(tsv_lines) + "\n", encoding="utf-8")

    cmd = [str(exe)]
    if sock_path is not None:
        cmd.extend(["--daemon-sock", str(sock_path)])
    cmd.extend(["--arch=D", "--profile", "--batch-size", "320"])
    cmd.extend(list(flg))
    cmd.extend(["--tu-manifest", str(tsv_path)])
    t0 = time.perf_counter()
    r = subprocess.run(
        cmd,
        cwd=cwd,
        env=gpu_env(),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout_s,
    )
    dt = time.perf_counter() - t0
    return r, dt


def stop_gpucc_daemon(client_exe: Path, sock_path: Path, cwd: Path) -> None:
    if not sock_path.exists():
        return
    try:
        subprocess.run(
            [str(client_exe), "--daemon-sock", str(sock_path), "--daemon-stop"],
            cwd=cwd,
            env=gpu_env(),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=10,
        )
    except Exception:
        pass
    try:
        if sock_path.exists():
            sock_path.unlink()
    except OSError:
        pass


def expected_obj_paths(srcs: list[str], out_dir: Path) -> list[Path]:
    stem_counts = collections.Counter(Path(s).stem for s in srcs)
    res: list[Path] = []
    for idx, s in enumerate(srcs):
        st = Path(s).stem
        name = f"{idx:04d}_{st}.o" if stem_counts[st] > 1 else f"{st}.o"
        res.append(out_dir / name)
    return res


def chunk_size_for_flags(flg: tuple[str, ...]) -> int:
    n = len(flg)
    if n > 45:
        return 32
    if n > 35:
        return 128
    return 256


def compile_tus_on_gpu(
    phase_name: str,
    tus: list[dict],
    work: Path,
    kdir: Path,
    gpucc_exe: Path,
    client_exe: Path,
    comp_subdir: str,
    report_path: Path,
    only_failed: bool = False,
    srctree: Path | None = None,
) -> dict[str, Path]:
    comp_dir = work / comp_subdir
    sock_path = Path(tempfile.gettempdir()) / f"gpucc-{os.getpid()}.sock"
    stop_gpucc_daemon(client_exe, sock_path, kdir)

    prev_compiled: dict[str, Path] = {}
    retry_srcs: set[str] | None = None
    if only_failed:
        if not report_path.exists():
            raise SystemExit(f"--only-failed requested for {phase_name}, but {report_path} does not exist.")
        prev = json.loads(report_path.read_text(encoding="utf-8"))
        for obj_rel, p_str in prev.get("compiled_map", {}).items():
            p = Path(p_str)
            if p.exists():
                prev_compiled[obj_rel] = p
        retry_srcs = {f["obj"] for f in prev.get("failures", [])}
        if not retry_srcs:
            print(f"==> {phase_name}: 0 previous failures to retry.")
            return prev_compiled
        tus = [it for it in tus if it["obj"] in retry_srcs]
    else:
        shutil.rmtree(comp_dir, ignore_errors=True)
    comp_dir.mkdir(parents=True, exist_ok=True)

    ordered = group_tus_for_manifest(tus, srctree=srctree, objtree=kdir)
    print(f"==> {phase_name}: Compiling {len(tus)} C TUs across {len(ordered)} flag groups on GPU...")

    compiled_map: dict[str, Path] = dict(prev_compiled)
    failures: list[dict] = []
    group_stats: list[dict] = []
    t_start = time.perf_counter()

    try:
        for g_idx, (flg, gitems) in enumerate(ordered):
            csize = chunk_size_for_flags(flg)
            chunks = [gitems[k : k + csize] for k in range(0, len(gitems), csize)]
            for c_idx, citems in enumerate(chunks):
                cdir = comp_dir / (f"g{g_idx:04d}" if len(chunks) == 1 else f"g{g_idx:04d}_c{c_idx:03d}")
                srcs = [it["src"] for it, _ in citems]
                try:
                    r, dt = run_gpucc_batch(client_exe, flg, citems, cdir, cwd=kdir, sock_path=sock_path, timeout_s=180)
                    rc = r.returncode
                except subprocess.TimeoutExpired:
                    r = None
                    rc = -9
                    dt = 180.0
                    stop_gpucc_daemon(client_exe, sock_path, kdir)

                prof = parse_gpucc_profile(r.stdout) if (r and r.stdout) else {}
                if rc == 0:
                    outs = expected_obj_paths(srcs, cdir)
                    missing = [it["src"] for (it, _), p in zip(citems, outs) if not p.exists()]
                    if not missing:
                        for (it, _), p in zip(citems, outs):
                            compiled_map[it["obj"]] = p
                        group_stats.append(
                            {
                                "group": g_idx,
                                "chunk": c_idx,
                                "tus": len(srcs),
                                "rc": 0,
                                "wall_s": round(dt, 4),
                                "prof": prof,
                            }
                        )
                        if g_idx < 5 or (g_idx + 1) % 50 == 0 or (g_idx == len(ordered) - 1 and c_idx == len(chunks) - 1):
                            print(
                                f"  [{phase_name} {g_idx:4d}/{len(ordered)} c{c_idx}] "
                                f"{len(srcs):4d} TUs OK in {dt:.3f}s (GPU={prof.get('GPU_Total', 0):.1f}ms)"
                            )
                        continue
                    print(f"  [{phase_name} {g_idx:4d} c{c_idx}] rc=0 but missing {len(missing)} objs! Isolating...")
                else:
                    err_tail = (r.stderr or r.stdout or f"EXIT_{rc}").strip()[-400:] if r else "TIMEOUT"
                    print(f"  [{phase_name} {g_idx:4d} c{c_idx}] FAILED ({len(srcs)} TUs, rc={rc}, {dt:.2f}s): {err_tail}")
                    stop_gpucc_daemon(client_exe, sock_path, kdir)

                for s_idx, entry in enumerate(citems):
                    it, _ = entry
                    sdir = cdir / f"iso_{s_idx:04d}"
                    try:
                        sr, _ = run_gpucc_batch(
                            client_exe, flg, [entry], sdir, cwd=kdir, sock_path=sock_path, timeout_s=60
                        )
                        src_rc = sr.returncode
                    except subprocess.TimeoutExpired:
                        sr = None
                        src_rc = -9
                        stop_gpucc_daemon(client_exe, sock_path, kdir)
                    out_p = expected_obj_paths([it["src"]], sdir)[0]
                    if src_rc == 0 and out_p.exists():
                        compiled_map[it["obj"]] = out_p
                    else:
                        if sr is None or src_rc < 0:
                            stop_gpucc_daemon(client_exe, sock_path, kdir)
                        msg = (sr.stderr or sr.stdout or f"EXIT_{src_rc}").strip()[-1000:] if sr else "TIMEOUT"
                        failures.append(
                            {
                                "src": it["src"],
                                "obj": it["obj"],
                                "rc": src_rc,
                                "flags": list(flg),
                                "err": msg,
                            }
                        )
                        last_line = msg.splitlines()[-1] if msg else "unknown"
                        print(f"    FAIL TU: {it['src']} -> {it['obj']} (rc={src_rc}): {last_line}")
    finally:
        stop_gpucc_daemon(client_exe, sock_path, kdir)

    wall_s = time.perf_counter() - t_start
    print(
        f"==> {phase_name} finished in {wall_s:.2f}s: "
        f"{len(compiled_map)} compiled, {len(failures)} failed"
    )
    rep = {
        "phase": phase_name,
        "input_tus": len(tus),
        "gpu_ok": len(compiled_map),
        "gpu_fail": len(failures),
        "wall_s": round(wall_s, 3),
        "groups": group_stats,
        "failures": failures,
        "compiled_map": {k: str(v) for k, v in compiled_map.items()},
    }
    report_path.write_text(json.dumps(rep, indent=2), encoding="utf-8")
    if failures:
        raise SystemExit(f"{len(failures)} TUs failed in {phase_name}; inspect {report_path}")
    return compiled_map


def objtool_flags_from_config(kdir: Path, is_module: bool) -> list[str]:
    cfg_txt = (kdir / ".config").read_text(encoding="utf-8", errors="ignore")
    enabled = set(re.findall(r"^CONFIG_([A-Za-z0-9_]+)=y$", cfg_txt, flags=re.M))
    if any(k in enabled for k in ("LTO_CLANG", "X86_KERNEL_IBT", "KLP_BUILD")):
        return []
    flags: list[str] = []
    if "HAVE_JUMP_LABEL_HACK" in enabled:
        flags.append("--hacks=jump_label")
    if "HAVE_NOINSTR_HACK" in enabled:
        flags.append("--hacks=noinstr")
    if "MITIGATION_CALL_DEPTH_TRACKING" in enabled:
        flags.append("--hacks=skylake")
    if "UNWINDER_ORC" in enabled:
        flags.append("--orc")
    if "STACK_VALIDATION" in enabled:
        flags.append("--stackval")
    if "HAVE_STATIC_CALL_INLINE" in enabled:
        flags.append("--static-call")
    if "HAVE_UACCESS_VALIDATION" in enabled:
        flags.append("--uaccess")
    if "OBJTOOL_WERROR" in enabled:
        flags.append("--werror")
    if "X86_KERNEL_IBT" in enabled:
        flags.append("--ibt")
    if "MITIGATION_RETPOLINE" in enabled:
        flags.append("--retpoline")
    if "MITIGATION_RETHUNK" in enabled:
        flags.append("--rethunk")
    if "MITIGATION_SLS" in enabled:
        flags.append("--sls")
    if is_module:
        flags.append("--module")
    return flags


def install_and_objtool(
    kdir: Path,
    base_dir: Path,
    compiled_map: dict[str, Path],
    is_module: bool,
) -> dict[str, str]:
    objtool_bin = kdir / "tools/objtool/objtool"
    cfg_txt = (kdir / ".config").read_text(encoding="utf-8", errors="ignore")
    objtool_enabled = "CONFIG_OBJTOOL=y" in cfg_txt and objtool_bin.exists()
    ot_flags = objtool_flags_from_config(kdir, is_module=is_module) if objtool_enabled else []

    installed_targets: list[tuple[str, Path]] = []
    for obj_rel, src_obj in compiled_map.items():
        dst = Path(obj_rel) if os.path.isabs(obj_rel) else (base_dir / obj_rel)
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src_obj, dst)
        installed_targets.append((obj_rel, dst))

    sha_map: dict[str, str] = {}
    if objtool_enabled and ot_flags:
        ot_fails: list[tuple[str, int, str]] = []
        ot_warns = 0
        t0 = time.perf_counter()

        def run_one(item: tuple[str, Path]) -> tuple[str, Path, int, str]:
            obj_rel, dst = item
            r = subprocess.run(
                [str(objtool_bin), *ot_flags, str(dst)],
                cwd=kdir,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            return obj_rel, dst, r.returncode, r.stderr.strip()

        with concurrent.futures.ThreadPoolExecutor(max_workers=os.cpu_count() or 8) as ex:
            for obj_rel, dst, rc, err in ex.map(run_one, installed_targets):
                if rc != 0:
                    ot_fails.append((obj_rel, rc, err))
                elif err:
                    ot_warns += 1
                sha_map[obj_rel] = sha256_file(dst)
        dt = time.perf_counter() - t0
        print(
            f"==> objtool ({'module' if is_module else 'builtin'} {' '.join(ot_flags)}) "
            f"in {dt:.2f}s: fail={len(ot_fails)}, warn_files={ot_warns}/{len(installed_targets)}"
        )
        for obj_rel, rc, err in ot_fails[:15]:
            print(f"  objtool FAIL {obj_rel} rc={rc}: {err[:300]}")
        if ot_fails:
            raise SystemExit(f"objtool failed on {len(ot_fails)} object(s)")
    else:
        for obj_rel, dst in installed_targets:
            sha_map[obj_rel] = sha256_file(dst)

    return sha_map


def check_vmlinux_o_relocs(vmlinux_o: Path) -> tuple[int, list[str]]:
    readelf_bin = req_bin("readelf")
    p = subprocess.Popen([readelf_bin, "-rW", str(vmlinux_o)], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    true_symless = 0
    examples: list[str] = []
    assert p.stdout is not None
    for ln in p.stdout:
        parts = ln.split()
        if len(parts) >= 4 and len(parts[0]) == 16 and parts[2].startswith("R_X86_64_"):
            rtype = parts[2]
            if rtype in ("R_X86_64_NONE", "R_X86_64_RELATIVE"):
                continue
            if len(parts) < 5 or parts[4] in ("+", "-"):
                true_symless += 1
                if len(examples) < 10:
                    examples.append(ln.strip())
    rc = p.wait()
    if rc != 0:
        err = p.stderr.read() if p.stderr else ""
        raise SystemExit(f"readelf -rW failed on {vmlinux_o}: {err[:400]}")
    return true_symless, examples


def verify_sha_unchanged(sha_map: dict[str, str], base_dir: Path, label: str) -> None:
    changed = []
    for obj_rel, expected in sha_map.items():
        p = Path(obj_rel) if os.path.isabs(obj_rel) else (base_dir / obj_rel)
        if not p.exists() or sha256_file(p) != expected:
            changed.append(obj_rel)
    if changed:
        raise SystemExit(f"ERROR: {len(changed)} GPU objects modified during {label}: {changed[:5]}")


def phase_prepare(work: Path, jobs: int, clean: bool) -> None:
    print("==> Phase prepare: Resolving Nix kernel source, configfile, and ringo-c-files.patch...")
    if clean and work.exists():
        print(f"    Cleaning {work}...")
        shutil.rmtree(work, ignore_errors=True)
    work.mkdir(parents=True, exist_ok=True)

    paths = nix_build_store_paths(
        [
            "packages.x86_64-linux.linux-ringo.src",
            "packages.x86_64-linux.linux-ringo.configfile",
            "packages.x86_64-linux.linux-ringo.passthru.ringoCFilesPatch",
        ]
    )
    src_tar = paths["packages.x86_64-linux.linux-ringo.src"]
    cfg_file = paths["packages.x86_64-linux.linux-ringo.configfile"]
    cfiles_patch = paths["packages.x86_64-linux.linux-ringo.passthru.ringoCFilesPatch"]

    kdir = work / "kbuild"
    shutil.rmtree(kdir, ignore_errors=True)
    kdir.mkdir(parents=True, exist_ok=True)

    print(f"    Unpacking {src_tar.name} into {kdir}...")
    subprocess.run(["tar", "-xf", str(src_tar), "--strip-components=1", "-C", str(kdir)], check=True)

    all_patches = [cfiles_patch] + sorted(PATCHES_DIR.glob("*.patch"))
    print(f"    Applying {len(all_patches)} patch(es)...")
    for p in all_patches:
        with open(p, "rb") as pf:
            subprocess.run(["patch", "-p1", "-s"], cwd=kdir, stdin=pf, check=True)

    shutil.copyfile(cfg_file, kdir / ".config")
    # Save normalized Kbuild config alongside work artifacts
    shutil.copyfile(cfg_file, work / "nix_configfile.config")

    kargs = kbuild_base_args() + [f"CC={req_bin('gcc')}"]
    print(f"    Running olddefconfig prepare modules_prepare tools/objtool (-j{jobs})...")
    subprocess.run(
        [req_bin("make"), f"-j{jobs}", *kargs, "olddefconfig", "prepare", "modules_prepare", "tools/objtool"],
        cwd=kdir,
        check=True,
    )

    cfg_txt = (kdir / ".config").read_text(encoding="utf-8", errors="ignore")
    if "CONFIG_RUST=y" in cfg_txt:
        raise SystemExit("ERROR: CONFIG_RUST=y is unexpectedly enabled in .config!")
    ver, _, moddir_ver = load_source_meta()
    kernel_release = subprocess.check_output(
        [req_bin("make"), "-s", *kargs, "kernelrelease"], cwd=kdir, text=True
    ).strip()
    if kernel_release != moddir_ver:
        raise SystemExit(f"ERROR: kernelrelease {kernel_release!r} != expected {moddir_ver!r} (version={ver})")
    print(f"    Prepare complete: kernelrelease={kernel_release}, CONFIG_RUST=n verified")


def _run_builtin_gpu(
    work: Path,
    srctree: Path,
    objtree: Path,
    real_cc: str,
    base_make_flags: list[str],
    gpucc_exe: Path,
    client_exe: Path,
    jobs: int,
    only_failed: bool = False,
    extra_targets: list[str] | None = None,
) -> None:
    if not (objtree / ".config").exists():
        raise SystemExit(f"Missing {objtree / '.config'}; run prepare/configure first")

    stub_o = ensure_empty_stub_o(work)
    stub_cc = write_capture_stub_script(work)
    manifest = work / "builtin_manifest.jsonl"
    builtin_tus_json = work / "builtin_c_tus.json"
    report_path = work / "builtin_report.json"

    env = os.environ.copy()
    env["GPUCC_REAL_CC"] = real_cc
    env["GPUCC_EMPTY_STUB_O"] = str(stub_o)
    env["GPUCC_MANIFEST_PATH"] = str(manifest)
    env["GPUCC_CAPTURE_BASE"] = str(objtree)
    if srctree.resolve() != objtree.resolve():
        env["GPUCC_SRCTREE"] = str(srctree.resolve())

    if not only_failed:
        if manifest.exists():
            manifest.unlink()
        kargs_cap = [*base_make_flags, f"CC={stub_cc}"]
        kargs_real = [*base_make_flags, f"CC={real_cc}"]
        print(f"==> Phase builtin (capture): Capturing built-in C TUs via vmlinux_a (-j{jobs})...")
        t0 = time.perf_counter()
        subprocess.run([req_bin("make"), f"-j{jobs}", *kargs_cap, "vmlinux_a"], cwd=srctree, env=env, check=True)
        subprocess.run(
            [req_bin("make"), f"-j{jobs}", *kargs_real, "arch/x86/kernel/vmlinux.lds"], cwd=srctree, check=True
        )
        dt_cap = time.perf_counter() - t0

        ar_bin = req_bin("ar")
        members: list[tuple[str, str]] = []
        seen: set[str] = set()
        objtree_res = objtree.resolve()
        for arc_rel in ("vmlinux.a", "lib/lib.a", "arch/x86/lib/lib.a"):
            arc_p = objtree / arc_rel
            if not arc_p.exists():
                continue
            out = subprocess.check_output([ar_bin, "t", str(arc_p)], cwd=objtree, text=True)
            for m in out.splitlines():
                m = m.strip()
                if not m:
                    continue
                p_abs = Path(m).resolve() if m.startswith("/") else (objtree_res / m).resolve()
                rel = os.path.normpath(str(p_abs.relative_to(objtree_res)))
                if rel not in seen:
                    seen.add(rel)
                    members.append((arc_rel, rel))

        manifest_map: dict[str, dict] = {}
        if manifest.exists():
            for ln in manifest.read_text(encoding="utf-8").splitlines():
                if not ln.strip():
                    continue
                r = json.loads(ln)
                manifest_map[r["obj"]] = r

        c_tus: list[dict] = []
        non_c: list[dict] = []
        rust_objs = [o for _, o in members if o.startswith("rust/") or o.endswith("_rs.o")]
        if rust_objs:
            raise SystemExit(f"ERROR: Found unexpected Rust/RS object(s) in vmlinux archives: {rust_objs}")

        for arc_rel, obj_rel in members:
            if obj_rel in manifest_map:
                r = manifest_map[obj_rel]
                c_tus.append({
                    "arc": arc_rel,
                    "obj": obj_rel,
                    "src": r["src"],
                    "src_rel": r.get("src_rel") or r["src"],
                    "args": r["args"],
                })
            else:
                non_c.append({"arc": arc_rel, "obj": obj_rel})

        builtin_tus_json.write_text(json.dumps(c_tus, indent=2), encoding="utf-8")
        (work / "builtin_non_c.json").write_text(json.dumps(non_c, indent=2), encoding="utf-8")
        print(
            f"    Captured in {dt_cap:.2f}s: archive members={len(members)}, "
            f"built-in C={len(c_tus)}, asm/special={len(non_c)}, rust=0"
        )
    else:
        if not builtin_tus_json.exists():
            raise SystemExit(f"Missing {builtin_tus_json}; cannot --only-failed")
        c_tus = json.loads(builtin_tus_json.read_text(encoding="utf-8"))

    compiled_map = compile_tus_on_gpu(
        phase_name="builtin",
        tus=c_tus,
        work=work,
        kdir=objtree,
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        comp_subdir="builtin_objs",
        report_path=report_path,
        only_failed=only_failed,
        srctree=srctree,
    )

    sha_map = install_and_objtool(objtree, objtree, compiled_map, is_module=False)
    (work / "builtin_objs_sha256.json").write_text(json.dumps(sha_map, indent=2), encoding="utf-8")

    # Link bzImage + vmlinux with GPUCC_LINK_MODE=1
    for rel in ("built-in-fixup.a", "vmlinux.a", "vmlinux.o", "vmlinux.unstripped", "vmlinux", "arch/x86/boot/bzImage"):
        p = objtree / rel
        if p.exists():
            p.unlink()

    link_env = dict(env)
    link_env["GPUCC_LINK_MODE"] = "1"
    kargs_link = [*base_make_flags, f"CC={stub_cc}"]
    link_targets = ["bzImage", *(extra_targets or [])]
    print(f"==> Phase builtin (link): Linking {len(sha_map)} GPU C objects + asm into LZ4 bzImage ({link_targets})...")
    t_link = time.perf_counter()
    subprocess.run([req_bin("make"), f"-j{jobs}", *kargs_link, *link_targets], cwd=srctree, env=link_env, check=True)
    dt_link = time.perf_counter() - t_link

    bz = objtree / "arch/x86/boot/bzImage"
    vm = objtree / "vmlinux"
    vmo = objtree / "vmlinux.o"
    if not bz.exists() or not vm.exists():
        raise SystemExit("ERROR: bzImage or vmlinux was not created!")

    verify_sha_unchanged(sha_map, objtree, "builtin link")
    true_symless, ex_symless = check_vmlinux_o_relocs(vmo) if vmo.exists() else (0, [])
    if true_symless > 0:
        raise SystemExit(f"ERROR: vmlinux.o has {true_symless} symless relocation(s): {ex_symless[:5]}")

    link_rep = {
        "link_wall_s": round(dt_link, 3),
        "gpu_objs_verified": len(sha_map),
        "gpu_objs_overwritten": 0,
        "true_symless": true_symless,
        "vmlinux_bytes": vm.stat().st_size,
        "bzimage_bytes": bz.stat().st_size,
    }
    (work / "builtin_link_report.json").write_text(json.dumps(link_rep, indent=2), encoding="utf-8")
    print(
        f"==> Builtin complete in {dt_link:.2f}s: vmlinux={vm.stat().st_size:,} B, "
        f"bzImage={bz.stat().st_size:,} B, {len(sha_map)}/{len(sha_map)} GPU .o SHA256 untouched"
    )


def phase_builtin(
    work: Path,
    gpucc_exe: Path,
    client_exe: Path,
    jobs: int,
    only_failed: bool,
) -> None:
    kdir = work / "kbuild"
    _run_builtin_gpu(
        work=work,
        srctree=kdir,
        objtree=kdir,
        real_cc=req_bin("gcc"),
        base_make_flags=kbuild_base_args(),
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        jobs=jobs,
        only_failed=only_failed,
    )


def _capture_modules_gpu(
    work: Path,
    srctree: Path,
    objtree: Path,
    real_cc: str,
    base_make_flags: list[str],
    jobs: int,
) -> list[dict]:
    if not (objtree / ".config").exists():
        raise SystemExit(f"Missing {objtree / '.config'}; run prepare/configure first")

    stub_o = ensure_empty_stub_o(work)
    stub_cc = write_capture_stub_script(work)
    manifest = work / "mod_manifest.jsonl"
    if manifest.exists():
        manifest.unlink()

    env = os.environ.copy()
    env["GPUCC_REAL_CC"] = real_cc
    env["GPUCC_EMPTY_STUB_O"] = str(stub_o)
    env["GPUCC_MANIFEST_PATH"] = str(manifest)
    env["GPUCC_CAPTURE_BASE"] = str(objtree)
    if srctree.resolve() != objtree.resolve():
        env["GPUCC_SRCTREE"] = str(srctree.resolve())

    kargs_cap = [*base_make_flags, f"CC={stub_cc}", "KBUILD_MODULES=1", "KBUILD_BUILTIN="]
    print(f"==> Phase modules-capture: Capturing all loadable module C TUs (-j{jobs})...")
    t0 = time.perf_counter()
    subprocess.run([req_bin("make"), f"-j{jobs}", *kargs_cap, "modules.order"], cwd=srctree, env=env, check=True)
    dt = time.perf_counter() - t0

    seen_obj: dict[str, dict] = {}
    if manifest.exists():
        for ln in manifest.read_text(encoding="utf-8").splitlines():
            if not ln.strip():
                continue
            r = json.loads(ln)
            seen_obj[r["obj"]] = r
    mod_tus = [seen_obj[k] for k in sorted(seen_obj.keys())]

    rust_mod_tus = [
        r["src"]
        for r in mod_tus
        if (r.get("src_rel") or r["src"]).endswith(".rs")
        or (r.get("src_rel") or r["src"]).startswith("rust/")
    ]
    if rust_mod_tus:
        raise SystemExit(f"ERROR: Found unexpected Rust module TU(s): {rust_mod_tus}")

    mod_order_lines = [
        ln.strip()
        for ln in (objtree / "modules.order").read_text(encoding="utf-8").splitlines()
        if ln.strip()
    ]
    (work / "module_c_tus.json").write_text(json.dumps(mod_tus, indent=2), encoding="utf-8")
    print(
        f"    Captured {len(mod_tus)} module leaf C TUs across {len(mod_order_lines)} modules.order entries in {dt:.2f}s"
    )
    return mod_tus


def phase_modules_capture(work: Path, jobs: int) -> None:
    kdir = work / "kbuild"
    _capture_modules_gpu(
        work=work,
        srctree=kdir,
        objtree=kdir,
        real_cc=req_bin("gcc"),
        base_make_flags=kbuild_base_args(),
        jobs=jobs,
    )


def _compile_modules_gpu(
    work: Path,
    srctree: Path,
    objtree: Path,
    gpucc_exe: Path,
    client_exe: Path,
    only_failed: bool = False,
) -> dict[str, str]:
    mod_tus_path = work / "module_c_tus.json"
    if not mod_tus_path.exists():
        raise SystemExit(f"Missing {mod_tus_path}; run --phase modules-capture first")
    mod_tus = json.loads(mod_tus_path.read_text(encoding="utf-8"))

    compiled_map = compile_tus_on_gpu(
        phase_name="modules-gpu",
        tus=mod_tus,
        work=work,
        kdir=objtree,
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        comp_subdir="module_objs",
        report_path=work / "modules_gpu_report.json",
        only_failed=only_failed,
        srctree=srctree,
    )

    sha_map = install_and_objtool(objtree, objtree, compiled_map, is_module=True)
    (work / "module_leaf_sha256.json").write_text(json.dumps(sha_map, indent=2), encoding="utf-8")
    print(f"==> modules-gpu complete: installed & objtool-verified {len(sha_map)} module leaf .o files")
    return sha_map


def phase_modules_gpu(
    work: Path,
    gpucc_exe: Path,
    client_exe: Path,
    only_failed: bool,
) -> None:
    kdir = work / "kbuild"
    _compile_modules_gpu(
        work=work,
        srctree=kdir,
        objtree=kdir,
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        only_failed=only_failed,
    )


def check_host_lsmod_coverage(kdir: Path, built_kos: list[str]) -> dict:
    builtin_txt = (kdir / "modules.builtin").read_text(encoding="utf-8", errors="ignore") if (kdir / "modules.builtin").exists() else ""
    builtin_names = {
        Path(ln.strip()).stem.replace("-", "_")
        for ln in builtin_txt.splitlines()
        if ln.strip()
    }
    ko_names = {Path(p).stem.replace("-", "_") for p in built_kos}
    loaded: list[str] = []
    if Path("/proc/modules").exists():
        for ln in Path("/proc/modules").read_text(encoding="utf-8", errors="ignore").splitlines():
            parts = ln.split()
            if parts:
                loaded.append(parts[0].replace("-", "_"))

    covered = []
    missing_out_of_tree = []
    for m in sorted(set(loaded)):
        if m in ko_names or m in builtin_names:
            covered.append(m)
        else:
            missing_out_of_tree.append(m)
    return {
        "host_loaded_count": len(loaded),
        "in_tree_covered": len(covered),
        "not_in_tree_or_disabled": missing_out_of_tree,
    }


def _link_modules_gpu(
    work: Path,
    srctree: Path,
    objtree: Path,
    real_cc: str,
    base_make_flags: list[str],
    gpucc_exe: Path,
    client_exe: Path,
    jobs: int,
    only_failed: bool = False,
    check_lsmod: bool = True,
) -> None:
    leaf_sha_path = work / "module_leaf_sha256.json"
    if not leaf_sha_path.exists():
        raise SystemExit(f"Missing {leaf_sha_path}; run --phase modules-gpu first")
    if not (objtree / "vmlinux.o").exists():
        raise SystemExit("Missing vmlinux.o; run --phase builtin before --phase modules-link")

    leaf_sha = json.loads(leaf_sha_path.read_text(encoding="utf-8"))
    verify_sha_unchanged(leaf_sha, objtree, "pre-modules-link check")

    mod_order = [
        ln.strip()
        for ln in (objtree / "modules.order").read_text(encoding="utf-8").splitlines()
        if ln.strip()
    ]

    # Remove composite module .o files (not leaf C TUs) so ld relinks them from GPU leaf .o
    removed_comp = 0
    for m_obj in mod_order:
        if m_obj not in leaf_sha:
            p = objtree / m_obj
            if p.exists():
                p.unlink()
                removed_comp += 1
    print(f"==> Phase modules-link: Relinking {removed_comp} composite module .o(s) and running modpost...")

    stub_o = ensure_empty_stub_o(work)
    stub_cc = write_capture_stub_script(work)
    env_link = os.environ.copy()
    env_link["GPUCC_REAL_CC"] = real_cc
    env_link["GPUCC_EMPTY_STUB_O"] = str(stub_o)
    env_link["GPUCC_MANIFEST_PATH"] = str(work / "modfinal_manifest.jsonl")
    env_link["GPUCC_CAPTURE_BASE"] = str(objtree)
    if srctree.resolve() != objtree.resolve():
        env_link["GPUCC_SRCTREE"] = str(srctree.resolve())
    env_link["GPUCC_LINK_MODE"] = "1"

    kargs_mod = [*base_make_flags, f"CC={stub_cc}", "KBUILD_MODULES=1", "KBUILD_BUILTIN="]
    t0 = time.perf_counter()
    subprocess.run(
        [req_bin("make"), f"-j{jobs}", *kargs_mod, "KBUILD_MODPOST_NOFINAL=1", "modules"],
        cwd=srctree,
        env=env_link,
        check=True,
    )
    dt_modpost = time.perf_counter() - t0
    verify_sha_unchanged(leaf_sha, objtree, "composite relink + modpost")

    # Capture *.mod.c and scripts/module-common.c
    modfinal_manifest = work / "modfinal_manifest.jsonl"
    modfinal_json = work / "modfinal_c_tus.json"
    modfinal_report = work / "modfinal_gpu_report.json"

    if not only_failed:
        if modfinal_manifest.exists():
            modfinal_manifest.unlink()
        env_cap = dict(env_link)
        del env_cap["GPUCC_LINK_MODE"]
        env_cap["GPUCC_CAPTURE_MODFINAL"] = "1"
        print("    Capturing *.mod.c and scripts/module-common.c via Kbuild modules...")
        subprocess.run(
            [req_bin("make"), f"-j{jobs}", *kargs_mod, "modules"],
            cwd=srctree,
            env=env_cap,
            check=True,
        )
        seen_mf: dict[str, dict] = {}
        if modfinal_manifest.exists():
            for ln in modfinal_manifest.read_text(encoding="utf-8").splitlines():
                if not ln.strip():
                    continue
                r = json.loads(ln)
                seen_mf[r["obj"]] = r
        modfinal_tus = [seen_mf[k] for k in sorted(seen_mf.keys())]
        modfinal_json.write_text(json.dumps(modfinal_tus, indent=2), encoding="utf-8")
        print(f"    Captured {len(modfinal_tus)} *.mod.c / module-common.c TUs")
    else:
        if not modfinal_json.exists():
            raise SystemExit(f"Missing {modfinal_json}; cannot --only-failed")
        modfinal_tus = json.loads(modfinal_json.read_text(encoding="utf-8"))

    compiled_mf = compile_tus_on_gpu(
        phase_name="modules-modfinal",
        tus=modfinal_tus,
        work=work,
        kdir=objtree,
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        comp_subdir="modfinal_objs",
        report_path=modfinal_report,
        only_failed=only_failed,
        srctree=srctree,
    )
    # Remove any *.mod.o / .ko produced during modfinal capture before installing GPU .mod.o + linking final .ko
    for m_obj in mod_order:
        ko_p = objtree / (m_obj[:-2] + ".ko")
        if ko_p.exists():
            ko_p.unlink()

    mf_sha = install_and_objtool(objtree, objtree, compiled_mf, is_module=True)
    all_mod_sha = {**leaf_sha, **mf_sha}
    (work / "module_all_sha256.json").write_text(json.dumps(all_mod_sha, indent=2), encoding="utf-8")

    print(f"    Linking all {len(mod_order)} final .ko modules (GPUCC_LINK_MODE=1)...")
    t_ko = time.perf_counter()
    subprocess.run(
        [req_bin("make"), f"-j{jobs}", *kargs_mod, "modules"],
        cwd=srctree,
        env=env_link,
        check=True,
    )
    dt_ko = time.perf_counter() - t_ko

    verify_sha_unchanged(all_mod_sha, objtree, "final .ko link")

    built_kos: list[str] = []
    missing_kos: list[str] = []
    for m_obj in mod_order:
        ko_rel = m_obj[:-2] + ".ko"
        if (objtree / ko_rel).exists():
            built_kos.append(ko_rel)
        else:
            missing_kos.append(ko_rel)
    if missing_kos:
        raise SystemExit(f"ERROR: Missing {len(missing_kos)} .ko file(s): {missing_kos[:10]}")

    cov = check_host_lsmod_coverage(objtree, built_kos) if check_lsmod else {}
    rep = {
        "modules_order_count": len(mod_order),
        "built_ko_count": len(built_kos),
        "leaf_gpu_objs": len(leaf_sha),
        "modfinal_gpu_objs": len(mf_sha),
        "gpu_objs_overwritten": 0,
        "modpost_wall_s": round(dt_modpost, 3),
        "final_ko_link_wall_s": round(dt_ko, 3),
        "host_lsmod_coverage": cov,
    }
    (work / "modules_link_report.json").write_text(json.dumps(rep, indent=2), encoding="utf-8")
    cov_msg = (
        f", host in-tree lsmod covered={cov['in_tree_covered']}/{cov['host_loaded_count']}"
        if cov
        else ""
    )
    print(
        f"==> modules-link complete: {len(built_kos)}/{len(mod_order)} .ko built cleanly "
        f"(modpost={dt_modpost:.2f}s, link={dt_ko:.2f}s, all {len(all_mod_sha)} GPU .o untouched{cov_msg})"
    )


def phase_modules_link(
    work: Path,
    gpucc_exe: Path,
    client_exe: Path,
    jobs: int,
    only_failed: bool,
) -> None:
    kdir = work / "kbuild"
    _link_modules_gpu(
        work=work,
        srctree=kdir,
        objtree=kdir,
        real_cc=req_bin("gcc"),
        base_make_flags=kbuild_base_args(),
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        jobs=jobs,
        only_failed=only_failed,
        check_lsmod=True,
    )


def _build_extmod_gpu(
    work: Path,
    kdir: Path,
    extmod_dir: Path,
    real_cc: str,
    base_make_flags: list[str],
    gpucc_exe: Path,
    client_exe: Path,
    jobs: int,
    only_failed: bool = False,
    expected_rel: str | None = None,
) -> None:
    work.mkdir(parents=True, exist_ok=True)
    srctree = (kdir.parent / "source") if (kdir.parent / "source").is_dir() else kdir

    stub_o = ensure_empty_stub_o(work)
    stub_cc = write_capture_stub_script(work)
    manifest = work / "extmod_manifest.jsonl"

    env = os.environ.copy()
    env["GPUCC_REAL_CC"] = real_cc
    env["GPUCC_EMPTY_STUB_O"] = str(stub_o)
    env["GPUCC_MANIFEST_PATH"] = str(manifest)
    env["GPUCC_CAPTURE_BASE"] = str(extmod_dir)
    env["GPUCC_SRCTREE"] = str(srctree.resolve())

    has_m_flag = any(f.startswith("M=") for f in base_make_flags)
    kargs_ext = ["-C", str(kdir)] + ([] if has_m_flag else [f"M={extmod_dir}"]) + [*base_make_flags, f"CC={stub_cc}"]

    def resolve_ext_srcs(items: list[dict]) -> list[dict]:
        for it in items:
            sp = Path(it["src"])
            if not sp.is_absolute():
                for base in (extmod_dir, kdir, srctree):
                    cand = (base / sp).resolve()
                    if cand.exists():
                        it["src"] = str(cand)
                        break
        return items

    print(f"==> Phase extmod: Capturing external module C TUs in {extmod_dir}...")
    ext_json = work / "extmod_tus.json"
    if not only_failed:
        if manifest.exists():
            manifest.unlink()
        subprocess.run(
            [req_bin("make"), f"-j{jobs}", *kargs_ext, "modules.order"],
            cwd=kdir,
            env=env,
            check=True,
        )
        ext_tus = [json.loads(ln) for ln in manifest.read_text(encoding="utf-8").splitlines() if ln.strip()]
        ext_map = {r["obj"]: r for r in ext_tus}
        ext_tus = resolve_ext_srcs([ext_map[k] for k in sorted(ext_map)])
        ext_json.write_text(json.dumps(ext_tus, indent=2), encoding="utf-8")
    else:
        ext_tus = resolve_ext_srcs(json.loads(ext_json.read_text(encoding="utf-8")))

    compiled_leaf = compile_tus_on_gpu(
        phase_name="extmod-leaf",
        tus=ext_tus,
        work=work,
        kdir=kdir,
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        comp_subdir="extmod_leaf_objs",
        report_path=work / "extmod_leaf_report.json",
        only_failed=only_failed,
        srctree=srctree,
    )
    leaf_sha = install_and_objtool(kdir, extmod_dir, compiled_leaf, is_module=True)

    # Remove composite module .o if any, then modpost on real GPU objects
    if (extmod_dir / "modules.order").exists():
        for ln in (extmod_dir / "modules.order").read_text(encoding="utf-8").splitlines():
            m_obj = ln.strip()
            if m_obj:
                rel_o = _rel_from_bases(m_obj, [extmod_dir])
                if rel_o not in leaf_sha and (extmod_dir / rel_o).exists():
                    (extmod_dir / rel_o).unlink()

    env_link = dict(env)
    env_link["GPUCC_LINK_MODE"] = "1"
    for p in extmod_dir.rglob("*.ko"):
        p.unlink()
    for p in extmod_dir.rglob("*.mod.*"):
        p.unlink()
    subprocess.run(
        [req_bin("make"), f"-j{jobs}", *kargs_ext, "KBUILD_MODPOST_NOFINAL=1", "modules"],
        cwd=kdir,
        env=env_link,
        check=True,
    )

    mod_manifest = work / "extmod_modfinal_manifest.jsonl"
    if mod_manifest.exists():
        mod_manifest.unlink()
    env_mf = dict(env)
    env_mf["GPUCC_MANIFEST_PATH"] = str(mod_manifest)
    env_mf["GPUCC_CAPTURE_MODFINAL"] = "1"
    subprocess.run(
        [req_bin("make"), f"-j{jobs}", *kargs_ext, "modules"],
        cwd=kdir,
        env=env_mf,
        check=True,
    )
    mf_tus = [json.loads(ln) for ln in mod_manifest.read_text(encoding="utf-8").splitlines() if ln.strip()]
    mf_map = {r["obj"]: r for r in mf_tus}
    mf_tus = resolve_ext_srcs([mf_map[k] for k in sorted(mf_map)])

    compiled_mf = compile_tus_on_gpu(
        phase_name="extmod-modfinal",
        tus=mf_tus,
        work=work,
        kdir=kdir,
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        comp_subdir="extmod_mf_objs",
        report_path=work / "extmod_mf_report.json",
        only_failed=False,
        srctree=srctree,
    )
    for p in extmod_dir.rglob("*.ko"):
        p.unlink()
    mf_sha = install_and_objtool(kdir, extmod_dir, compiled_mf, is_module=True)
    all_ext_sha = {**leaf_sha, **mf_sha}

    subprocess.run(
        [req_bin("make"), f"-j{jobs}", *kargs_ext, "modules"],
        cwd=kdir,
        env=env_link,
        check=True,
    )
    verify_sha_unchanged(all_ext_sha, extmod_dir, "extmod final link")

    ko_files = sorted(extmod_dir.rglob("*.ko"))
    if not ko_files:
        raise SystemExit(f"ERROR: No .ko files were built in {extmod_dir}!")

    if expected_rel is None:
        kr_file = kdir / "include/config/kernel.release"
        if kr_file.is_file():
            expected_rel = kr_file.read_text(encoding="utf-8").strip()
        elif os.environ.get("KERNELRELEASE"):
            expected_rel = os.environ["KERNELRELEASE"].strip()

    modinfo_bin = resolve_kmod_bin("modinfo")
    for ko_path in ko_files:
        modinfo = subprocess.check_output([modinfo_bin, str(ko_path)], text=True)
        if expected_rel and expected_rel not in modinfo:
            raise SystemExit(f"ERROR: {ko_path} modinfo missing expected {expected_rel}:\n{modinfo}")

    rep = {
        "ko_paths": [str(p) for p in ko_files],
        "ko_bytes": sum(p.stat().st_size for p in ko_files),
        "vermagic": expected_rel,
        "vermagic_ok": True,
        "gpu_objs": len(all_ext_sha),
    }
    (work / "extmod_report.json").write_text(json.dumps(rep, indent=2), encoding="utf-8")
    print(f"==> extmod complete: {[p.name for p in ko_files]} ({rep['ko_bytes']:,} B), vermagic={expected_rel} OK")


def phase_v4l2loopback(
    work: Path,
    gpucc_exe: Path,
    client_exe: Path,
    jobs: int,
    only_failed: bool,
) -> None:
    kdir = work / "kbuild"
    if not (kdir / "Module.symvers").exists():
        raise SystemExit(f"Missing {kdir / 'Module.symvers'}; run --phase modules-link first")

    paths = nix_build_store_paths(["packages.x86_64-linux.linux-ringo.passthru.linuxPackages.v4l2loopback.src"])
    v4l_src = paths["packages.x86_64-linux.linux-ringo.passthru.linuxPackages.v4l2loopback.src"]
    v4l_dir = work / "v4l2loopback"

    if not only_failed:
        shutil.rmtree(v4l_dir, ignore_errors=True)
        shutil.copytree(v4l_src, v4l_dir)
        subprocess.run(["chmod", "-R", "u+w", str(v4l_dir)], check=True)

    _, _, expected_rel = load_source_meta()
    _build_extmod_gpu(
        work=work,
        kdir=kdir,
        extmod_dir=v4l_dir,
        real_cc=req_bin("gcc"),
        base_make_flags=kbuild_base_args(),
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        jobs=jobs,
        only_failed=only_failed,
        expected_rel=expected_rel,
    )
    ko_path = v4l_dir / "v4l2loopback.ko"
    if not ko_path.exists():
        raise SystemExit("ERROR: v4l2loopback.ko was not built!")
    ext_rep = json.loads((work / "extmod_report.json").read_text(encoding="utf-8"))
    rep = {
        "ko_path": str(ko_path),
        "ko_bytes": ko_path.stat().st_size,
        "vermagic_ok": True,
        "gpu_objs": ext_rep["gpu_objs"],
    }
    (work / "v4l2_report.json").write_text(json.dumps(rep, indent=2), encoding="utf-8")


def phase_stage(work: Path, jobs: int) -> None:
    kdir = work / "kbuild"
    stage = work / "stage"
    shutil.rmtree(stage, ignore_errors=True)
    stage.mkdir(parents=True, exist_ok=True)

    _, _, moddir_ver = load_source_meta()
    print(f"==> Phase stage: Installing kernel artifacts & modules for {moddir_ver} into {stage}...")
    shutil.copyfile(kdir / "arch/x86/boot/bzImage", stage / "bzImage")
    shutil.copyfile(kdir / "vmlinux", stage / "vmlinux")
    shutil.copyfile(kdir / ".config", stage / ".config")
    shutil.copyfile(kdir / "System.map", stage / "System.map")
    shutil.copyfile(kdir / "Module.symvers", stage / "Module.symvers")

    env_inst = os.environ.copy()
    env_inst["GPUCC_REAL_CC"] = req_bin("gcc")
    env_inst["GPUCC_LINK_MODE"] = "1"
    env_inst["GPUCC_EMPTY_STUB_O"] = str(ensure_empty_stub_o(work))
    env_inst["GPUCC_MANIFEST_PATH"] = str(work / "stage_manifest.jsonl")
    env_inst["GPUCC_CAPTURE_BASE"] = str(kdir)
    stub_cc = write_capture_stub_script(work)

    cfg_stage_txt = (kdir / ".config").read_text(encoding="utf-8", errors="ignore")
    kargs = kbuild_base_args() + [f"CC={stub_cc}"]
    if 'CONFIG_MODULE_SIG_KEY=""' in cfg_stage_txt:
        kargs.append("CONFIG_MODULE_SIG_ALL=")
    subprocess.run(
        [
            req_bin("make"),
            f"-j{jobs}",
            *kargs,
            f"INSTALL_MOD_PATH={stage}",
            "modules_install",
        ],
        cwd=kdir,
        env=env_inst,
        check=True,
    )

    v4l_ko = work / "v4l2loopback" / "v4l2loopback.ko"
    extra_dir = stage / "lib" / "modules" / moddir_ver / "extra"
    extra_dir.mkdir(parents=True, exist_ok=True)
    if v4l_ko.exists():
        zstd_bin = shutil.which("zstd")
        cfg_txt = (stage / ".config").read_text(encoding="utf-8", errors="ignore")
        if "CONFIG_MODULE_COMPRESS_ZSTD=y" in cfg_txt and zstd_bin:
            subprocess.run(
                [zstd_bin, "-f", "-q", str(v4l_ko), "-o", str(extra_dir / "v4l2loopback.ko.zst")],
                check=True,
            )
        else:
            shutil.copyfile(v4l_ko, extra_dir / "v4l2loopback.ko")

    subprocess.run(
        [resolve_kmod_bin("depmod"), "-b", str(stage), moddir_ver],
        check=True,
    )

    ko_files = list((stage / "lib" / "modules" / moddir_ver).rglob("*.ko*"))
    summary = {
        "kernel_release": moddir_ver,
        "bzImage": str(stage / "bzImage"),
        "bzimage_bytes": (stage / "bzImage").stat().st_size,
        "vmlinux_bytes": (stage / "vmlinux").stat().st_size,
        "staged_modules": len(ko_files),
        "cpu_delegated_prefixes": list(REAL_HW_CPU_CC_PREFIXES) + list(HOTPATH_CPU_CC_PREFIXES),
        "cpu_delegated_files": sorted(HOTPATH_CPU_CC_EXACT_FILES),
        "builtin": json.loads((work / "builtin_report.json").read_text(encoding="utf-8")) if (work / "builtin_report.json").exists() else {},
        "builtin_link": json.loads((work / "builtin_link_report.json").read_text(encoding="utf-8")) if (work / "builtin_link_report.json").exists() else {},
        "modules_gpu": json.loads((work / "modules_gpu_report.json").read_text(encoding="utf-8")) if (work / "modules_gpu_report.json").exists() else {},
        "modules_link": json.loads((work / "modules_link_report.json").read_text(encoding="utf-8")) if (work / "modules_link_report.json").exists() else {},
        "v4l2loopback": json.loads((work / "v4l2_report.json").read_text(encoding="utf-8")) if (work / "v4l2_report.json").exists() else {},
    }
    (work / "build_report.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
    print(f"==> Stage complete: {stage / 'bzImage'} + {len(ko_files)} modules staged; summary={work / 'build_report.json'}")


def _copy_elf_runtime(bin_path: Path, rootfs: Path) -> None:
    readelf_bin = req_bin("readelf")
    so_paths: set[str] = set()
    interp_out = subprocess.check_output([readelf_bin, "-p", ".interp", str(bin_path)], text=True)
    for m in re.finditer(r"(/[^\s]+\.so[^\s]*)", interp_out):
        so_paths.add(m.group(1))
    ldd_out = subprocess.check_output(["ldd", str(bin_path)], text=True)
    for m in re.finditer(r"(/[^\s]+\.so[^\s]*)", ldd_out):
        so_paths.add(m.group(1))

    for sp_str in sorted(so_paths):
        sp = Path(sp_str)
        if not sp.exists():
            continue
        exact_dst = rootfs / sp_str.lstrip("/")
        exact_dst.parent.mkdir(parents=True, exist_ok=True)
        if not exact_dst.exists():
            shutil.copy2(sp, exact_dst, follow_symlinks=True)
        lib_dst = rootfs / "lib" / sp.name
        if not lib_dst.exists():
            shutil.copy2(sp, lib_dst, follow_symlinks=True)
        if sp.name.startswith("ld-linux"):
            ld64_dst = rootfs / "lib64" / sp.name
            if not ld64_dst.exists():
                shutil.copy2(sp, ld64_dst, follow_symlinks=True)


def _stage_initramfs_modules(stage: Path, rootfs: Path, moddir_ver: str) -> list[str]:
    src_mod_root = stage / "lib" / "modules" / moddir_ver
    dst_mod_root = rootfs / "lib" / "modules" / moddir_ver
    dst_mod_root.mkdir(parents=True, exist_ok=True)

    dep_file = src_mod_root / "modules.dep"
    deps: dict[str, list[str]] = {}
    name_to_rel: dict[str, str] = {}
    for ln in dep_file.read_text(encoding="utf-8").splitlines():
        if ":" not in ln:
            continue
        mod_rel, reqs_str = ln.split(":", 1)
        mod_rel = mod_rel.strip()
        reqs = [r.strip() for r in reqs_str.split() if r.strip()]
        deps[mod_rel] = reqs
        stem = Path(mod_rel).name.split(".ko")[0].replace("-", "_")
        name_to_rel[stem] = mod_rel

    wanted_names = ["zram", "v4l2loopback", "sch_cake", "loop", "btrfs", "virtio_gpu"]
    needed_rels: set[str] = set()
    queue = [name_to_rel[n] for n in wanted_names if n in name_to_rel]
    while queue:
        cur = queue.pop()
        if cur in needed_rels:
            continue
        needed_rels.add(cur)
        for dep in deps.get(cur, []):
            if dep not in needed_rels:
                queue.append(dep)

    for rel in sorted(needed_rels):
        src_p = src_mod_root / rel
        dst_p = dst_mod_root / rel
        dst_p.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src_p, dst_p)

    for meta in ("modules.order", "modules.builtin", "modules.builtin.modinfo"):
        mp = src_mod_root / meta
        if mp.exists():
            shutil.copy2(mp, dst_mod_root / meta)

    subprocess.run([resolve_kmod_bin("depmod"), "-b", str(rootfs), moddir_ver], check=True)
    return sorted(needed_rels)


def _build_qemu_initramfs(work: Path, stage: Path, moddir_ver: str) -> Path:
    bb_env = os.environ.get("RINGO_BUSYBOX_BIN")
    bb = Path(bb_env) if (bb_env and Path(bb_env).exists()) else Path(req_bin("busybox"))
    kmod = Path(resolve_kmod_bin("kmod"))

    rootfs = work / "initramfs_root"
    shutil.rmtree(rootfs, ignore_errors=True)
    for d in ("bin", "sbin", "lib", "lib64", "proc", "sys", "sys/fs/cgroup", "dev", "tmp", "mnt", "etc", "run"):
        (rootfs / d).mkdir(parents=True, exist_ok=True)

    dst_bb = rootfs / "bin" / "busybox"
    shutil.copy2(bb, dst_bb, follow_symlinks=True)
    dst_bb.chmod(0o755)
    _copy_elf_runtime(bb, rootfs)

    applets = subprocess.check_output([str(bb), "--list"], text=True).splitlines()
    for ap in applets:
        ap = ap.strip()
        if not ap or ap == "busybox":
            continue
        p_bin = rootfs / "bin" / ap
        if not p_bin.exists():
            os.symlink("busybox", p_bin)
        p_sbin = rootfs / "sbin" / ap
        if not p_sbin.exists():
            os.symlink("../bin/busybox", p_sbin)

    # Override modprobe/insmod/rmmod/lsmod/depmod with real kmod (supports zstd .ko.zst)
    dst_kmod = rootfs / "bin" / "kmod"
    shutil.copy2(kmod, dst_kmod, follow_symlinks=True)
    dst_kmod.chmod(0o755)
    _copy_elf_runtime(kmod, rootfs)
    for kname in ("modprobe", "insmod", "rmmod", "lsmod", "depmod"):
        kp = rootfs / "sbin" / kname
        if kp.exists() or kp.is_symlink():
            kp.unlink()
        os.symlink("../bin/kmod", kp)

    staged_initrd_mods = _stage_initramfs_modules(stage, rootfs, moddir_ver)
    print(f"    Initramfs staged {len(staged_initrd_mods)} compressed module(s) + kmod + BusyBox")

    init_script = """#!/bin/busybox sh
export PATH=/sbin:/bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
[ -c /dev/console ] && exec </dev/console >/dev/console 2>&1
mount -t tmpfs tmpfs /tmp

if mount -t cgroup2 none /sys/fs/cgroup 2>/dev/null; then
    if [ -e /sys/fs/cgroup/cgroup.controllers ] && grep -q ' cgroup2 ' /proc/mounts; then
        echo "TEST:CGROUP2=PASS"
    else
        echo "TEST:CGROUP2=FAIL"
    fi
else
    echo "TEST:CGROUP2=FAIL"
fi

echo "TEST:UNAME_R=$(uname -r)"
echo "TEST:UNAME_M=$(uname -m)"
echo "TEST:NPROC=$(nproc)"
[ -e /dev/ntsync ] && echo "TEST:NTSYNC=yes" || echo "TEST:NTSYNC=no"
if [ -r /proc/sys/kernel/sched_bore ]; then
    echo "TEST:SCHED_BORE=$(cat /proc/sys/kernel/sched_bore)"
else
    echo "TEST:SCHED_BORE=missing"
fi
RINGO_CNT=$(ls -1 /proc/sys/kernel/ringo_* 2>/dev/null | wc -l)
echo "TEST:RINGO_SYSCTLS=$RINGO_CNT"

PROC_OK=0
for pf in /proc/bore /proc/ringo_gpu /proc/ringo_ntsync /proc/ringo_zram /proc/ringo_power /proc/ringo_io /proc/ringo_net; do
    if [ -r "$pf" ] && head -n 1 "$pf" >/dev/null 2>&1; then
        PROC_OK=$((PROC_OK + 1))
    else
        echo "TEST:PROC_MISSING=$pf"
    fi
done
echo "TEST:PROC_VIEWS=$PROC_OK"

for i in 1 2 3 4 5; do
    [ -b /dev/nvme0n1 ] && break
    sleep 1
done

ELEV=$(cat /sys/block/nvme0n1/queue/scheduler 2>/dev/null || true)
echo "TEST:NVME_SCHED=$ELEV"
case "$ELEV" in
    *\\[bore-io\\]*) echo "TEST:BORE_IO=PASS" ;;
    *)
        echo "bore-io" > /sys/block/nvme0n1/queue/scheduler 2>/dev/null || true
        ELEV2=$(cat /sys/block/nvme0n1/queue/scheduler 2>/dev/null || true)
        case "$ELEV2" in
            *\\[bore-io\\]*) echo "TEST:BORE_IO=PASS" ;;
            *) echo "TEST:BORE_IO=FAIL($ELEV2)" ;;
        esac
        ;;
esac

if [ -r /sys/devices/system/cpu/cpuidle/available_governors ]; then
    GOVS=$(cat /sys/devices/system/cpu/cpuidle/available_governors 2>/dev/null || true)
    echo "TEST:CPUIDLE_GOVS=$GOVS"
    case " $GOVS " in
        *" ringo_teo "*) echo "TEST:RINGO_TEO=PASS" ;;
        *) echo "TEST:RINGO_TEO=FAIL" ;;
    esac
else
    echo "TEST:RINGO_TEO=SKIP_NO_CPUIDLE"
fi

if modprobe zram && [ -e /dev/zram0 ]; then
    echo 16777216 > /sys/block/zram0/disksize 2>/dev/null || true
    printf "ringo-zram-ok" | dd of=/dev/zram0 bs=512 count=1 conv=sync 2>/dev/null || true
    echo "TEST:ZRAM_LIVE=PASS"
else
    echo "TEST:ZRAM_LIVE=FAIL"
fi

if modprobe v4l2loopback && [ -e /dev/video0 ]; then
    echo "TEST:V4L2_LIVE=PASS"
else
    echo "TEST:V4L2_LIVE=FAIL"
fi

if modprobe sch_cake && lsmod | grep -q sch_cake; then
    echo "TEST:SCH_CAKE_LIVE=PASS"
else
    echo "TEST:SCH_CAKE_LIVE=FAIL"
fi

if ip link set lo up && ping -c 2 -W 2 127.0.0.1 >/dev/null 2>&1; then
    echo "TEST:LOOPBACK=PASS"
else
    echo "TEST:LOOPBACK=FAIL"
fi

awk 'BEGIN{s="0123456789abcde\\n"; for(i=0;i<65536;i++) printf "%s", s}' > /tmp/t.bin
sync
TMP_SHA=$(sha256sum /tmp/t.bin | awk '{print $1}')
[ -n "$TMP_SHA" ] && [ "$(wc -c < /tmp/t.bin)" = "1048576" ] && echo "TEST:TMPFS=PASS" || echo "TEST:TMPFS=FAIL"

EXT4_RES=FAIL
if [ -b /dev/nvme0n1 ] && mount -t ext4 /dev/nvme0n1 /mnt; then
    (seq 1 2000; echo "ringo-v4-gpucc-ext4-verify") > /mnt/check.dat
    EXPECTED_SHA=$(sha256sum /mnt/check.dat | awk '{print $1}')
    sync
    echo 3 > /proc/sys/vm/drop_caches 2>/dev/null || true
    READ_SHA=$(sha256sum /mnt/check.dat | awk '{print $1}')
    umount /mnt
    [ -n "$READ_SHA" ] && [ "$READ_SHA" = "$EXPECTED_SHA" ] && EXT4_RES=PASS
fi
echo "TEST:EXT4=$EXT4_RES"

WORK_HASH=$( (seq 1 5000 | awk '{s+=$1*$1} END{print s}'; seq 1 2000 | gzip -n -c | gunzip -c | sha256sum) | sha256sum | awk '{print $1}' )
echo "TEST:WORKLOAD_HASH=$WORK_HASH"

ERR_CNT=$(dmesg | grep -v 'kernel not compiled with MITIGATION_SRSO' | grep -E -c 'Kernel panic|Oops:|BUG:|WARNING:|Call Trace:|UBSAN:|KASAN:|segfault' || true)
echo "TEST:DMESG_ERRORS=$ERR_CNT"
echo "TEST:RINGO_TEST_COMPLETE=OK"
sleep 1
poweroff -f
"""
    init_p = rootfs / "init"
    init_p.write_text(init_script, encoding="utf-8")
    init_p.chmod(0o755)

    initrd_path = work / "initramfs.cpio.gz"
    p_find = subprocess.Popen(["find", ".", "-print0"], cwd=rootfs, stdout=subprocess.PIPE)
    p_cpio = subprocess.Popen(
        ["cpio", "--null", "-o", "-H", "newc", "--quiet"],
        cwd=rootfs,
        stdin=p_find.stdout,
        stdout=subprocess.PIPE,
    )
    assert p_find.stdout is not None and p_cpio.stdout is not None
    p_find.stdout.close()
    with open(initrd_path, "wb") as f_out:
        p_gzip = subprocess.Popen(["gzip", "-6"], stdin=p_cpio.stdout, stdout=f_out)
        p_cpio.stdout.close()
        rc_gzip = p_gzip.wait()
    rc_cpio = p_cpio.wait()
    rc_find = p_find.wait()
    if rc_find != 0 or rc_cpio != 0 or rc_gzip != 0:
        raise SystemExit(f"Failed creating initramfs: find={rc_find} cpio={rc_cpio} gzip={rc_gzip}")
    shutil.rmtree(rootfs, ignore_errors=True)
    return initrd_path


def phase_qemu(work: Path) -> None:
    stage = work / "stage"
    bz = stage / "bzImage"
    if not bz.exists():
        raise SystemExit(f"Missing {bz}; run --phase stage first")

    qemu_bin = req_bin("qemu-system-x86_64")
    mkfs_ext4 = req_bin("mkfs.ext4")
    _, _, moddir_ver = load_source_meta()

    print(f"==> Phase qemu: Booting GPU-compiled {moddir_ver} inside QEMU/KVM...")
    initrd_path = _build_qemu_initramfs(work, stage, moddir_ver)

    nvme_img = work / "nvme.img"
    if nvme_img.exists():
        nvme_img.unlink()
    with open(nvme_img, "wb") as f:
        f.truncate(64 * 1024 * 1024)
    subprocess.run([mkfs_ext4, "-q", "-F", str(nvme_img)], check=True)

    log_path = work / "qemu_boot.log"
    cmd = [
        qemu_bin,
        "-enable-kvm",
        "-cpu",
        "host",
        "-smp",
        "4",
        "-m",
        "2048M",
        "-nographic",
        "-no-reboot",
        "-kernel",
        str(bz),
        "-initrd",
        str(initrd_path),
        "-append",
        "console=ttyS0 8250.nr_uarts=1 panic=1 rdinit=/init quiet loglevel=4",
        "-drive",
        f"file={nvme_img},if=none,id=nv0,format=raw",
        "-device",
        "nvme,serial=ringogpucc01,drive=nv0",
    ]
    t0 = time.perf_counter()
    r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=180)
    dt = time.perf_counter() - t0
    log_path.write_text(r.stdout, encoding="utf-8")

    markers: dict[str, str] = {}
    for ln in r.stdout.splitlines():
        if ln.startswith("TEST:") and "=" in ln:
            k, v = ln[5:].split("=", 1)
            markers[k] = v.strip()

    fatal_lines = [
        ln
        for ln in r.stdout.splitlines()
        if FATAL_LOG_RE.search(ln) and BENIGN_SRSO_SUBSTR not in ln and "TEST:" not in ln
    ]

    checks = {
        "uname_r": markers.get("UNAME_R") == moddir_ver,
        "ntsync": markers.get("NTSYNC") == "yes",
        "sched_bore": markers.get("SCHED_BORE") == "1",
        "ringo_sysctls_22": markers.get("RINGO_SYSCTLS") == "22",
        "proc_views_7": markers.get("PROC_VIEWS") == "7",
        "bore_io": markers.get("BORE_IO") == "PASS",
        "ringo_teo_not_failed": markers.get("RINGO_TEO") != "FAIL",
        "zram_live": markers.get("ZRAM_LIVE") == "PASS",
        "v4l2_live": markers.get("V4L2_LIVE") == "PASS",
        "sch_cake_live": markers.get("SCH_CAKE_LIVE") == "PASS",
        "cgroup2": markers.get("CGROUP2") == "PASS",
        "loopback": markers.get("LOOPBACK") == "PASS",
        "tmpfs": markers.get("TMPFS") == "PASS",
        "ext4": markers.get("EXT4") == "PASS",
        "dmesg_errors_0": markers.get("DMESG_ERRORS") == "0",
        "fatal_lines_0": len(fatal_lines) == 0,
        "test_complete": markers.get("RINGO_TEST_COMPLETE") == "OK",
        "qemu_rc_0": r.returncode == 0,
    }
    all_passed = all(checks.values())
    qrep = {
        "all_passed": all_passed,
        "wall_s": round(dt, 3),
        "qemu_rc": r.returncode,
        "checks": checks,
        "markers": markers,
        "fatal_lines": fatal_lines[:10],
        "log_path": str(log_path),
    }
    (work / "qemu_report.json").write_text(json.dumps(qrep, indent=2), encoding="utf-8")

    # Clean temporary nvme disk image after verification
    if nvme_img.exists():
        nvme_img.unlink()

    if not all_passed:
        failed_keys = [k for k, ok in checks.items() if not ok]
        raise SystemExit(
            f"ERROR: QEMU verification failed checks {failed_keys}! Inspect {log_path} and {work / 'qemu_report.json'}"
        )
    print(
        f"==> QEMU verification PASSED in {dt:.2f}s! "
        f"uname={markers.get('UNAME_R')}, RINGO_SYSCTLS={markers.get('RINGO_SYSCTLS')}, "
        f"PROC_VIEWS={markers.get('PROC_VIEWS')}, bore-io=PASS, zram=PASS, v4l2loopback=PASS, "
        f"sch_cake=PASS, DMESG_ERRORS=0"
    )


def _strip_busybox_from_path() -> None:
    if not os.environ.get("RINGO_BUSYBOX_BIN"):
        bb = shutil.which("busybox")
        if bb:
            os.environ["RINGO_BUSYBOX_BIN"] = bb
    parts = [p for p in os.environ.get("PATH", "").split(":") if p]
    filtered = [p for p in parts if "-busybox-" not in p]
    if filtered:
        os.environ["PATH"] = ":".join(filtered)


def extract_make_cc_and_as(make_flags: list[str]) -> tuple[str, list[str]]:
    real_cc: str | None = None
    ld_bin: str | None = None
    cleaned: list[str] = []
    for flag in make_flags:
        if flag.startswith("CC="):
            real_cc = flag[3:]
            continue
        if flag.startswith("LD="):
            ld_bin = flag[3:]
        cleaned.append(flag)
    if ld_bin and not os.environ.get("GPUCC_AS"):
        sibling_as = Path(ld_bin).parent / "as"
        if sibling_as.is_file() and os.access(sibling_as, os.X_OK):
            os.environ["GPUCC_AS"] = str(sibling_as)
    return real_cc or req_bin("gcc"), cleaned


def check_rocm_gpu_access() -> None:
    issues: list[str] = []
    kfd = Path("/dev/kfd")
    if not kfd.exists():
        issues.append("/dev/kfd does not exist")
    elif not os.access(kfd, os.R_OK | os.W_OK):
        issues.append("/dev/kfd is not read/writable")

    dri = Path("/dev/dri")
    if not dri.is_dir():
        issues.append("/dev/dri directory does not exist")
    else:
        nodes = sorted(dri.glob("renderD*"))
        if not nodes:
            issues.append("/dev/dri has no renderD* nodes")
        elif not any(os.access(n, os.R_OK | os.W_OK) for n in nodes):
            issues.append(f"none of {[str(n) for n in nodes]} is read/writable")

    kfd_sys = Path("/sys/class/kfd/kfd/topology/nodes")
    if not kfd_sys.is_dir():
        issues.append("/sys/class/kfd/kfd/topology/nodes is missing")

    if issues:
        raise SystemExit(
            "ERROR: ROCm GPU access is unavailable inside the Nix build sandbox:\n"
            + "\n".join(f"  - {item}" for item in issues)
            + "\nEnsure `nix.settings.extra-system-features = [ \"rocm-gpu\" ];` is active "
              "and `nix-daemon` has been restarted (or for initial bootstrap run RNIX "
              "`nixos-rebuild switch --store local --option extra-system-features rocm-gpu`)."
        )


def run_nix_kbuild(argv: list[str]) -> int:
    if "--" in argv:
        idx = argv.index("--")
        cli_args, make_flags = argv[:idx], argv[idx + 1 :]
    else:
        cli_args, make_flags = argv, []

    ap = argparse.ArgumentParser(description="Ringo Nix Kbuild gpucc driver")
    ap.add_argument("--srctree", required=True)
    ap.add_argument("--objtree", required=True)
    ap.add_argument("--work-dir", required=True)
    ap.add_argument("--gpucc-dir", required=True)
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 4)
    args = ap.parse_args(cli_args)

    check_rocm_gpu_access()

    srctree = Path(args.srctree).resolve()
    objtree = Path(args.objtree).resolve()
    work = Path(args.work_dir).resolve()
    work.mkdir(parents=True, exist_ok=True)
    gpucc_exe, client_exe = resolve_gpucc_bins(args.gpucc_dir)
    real_cc, base_make_flags = extract_make_cc_and_as(make_flags)
    jobs = max(1, args.jobs)

    print(
        f"Ringo Nix Kbuild gpucc: srctree={srctree}, objtree={objtree}, "
        f"work={work}, gpucc={gpucc_exe}, jobs={jobs}",
        flush=True,
    )

    kargs_real = [*base_make_flags, f"CC={real_cc}"]
    print(f"==> Phase prepare (Nix Kbuild): prepare modules_prepare tools/objtool (-j{jobs})...", flush=True)
    subprocess.run(
        [req_bin("make"), f"-j{jobs}", *kargs_real, "prepare", "modules_prepare", "tools/objtool"],
        cwd=srctree,
        check=True,
    )
    cfg_txt = (objtree / ".config").read_text(encoding="utf-8", errors="ignore")
    if "CONFIG_RUST=y" in cfg_txt:
        raise SystemExit("ERROR: CONFIG_RUST=y is unexpectedly enabled in .config!")

    _run_builtin_gpu(
        work=work,
        srctree=srctree,
        objtree=objtree,
        real_cc=real_cc,
        base_make_flags=base_make_flags,
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        jobs=jobs,
        extra_targets=["scripts_gdb"],
    )
    _capture_modules_gpu(
        work=work,
        srctree=srctree,
        objtree=objtree,
        real_cc=real_cc,
        base_make_flags=base_make_flags,
        jobs=jobs,
    )
    _compile_modules_gpu(
        work=work,
        srctree=srctree,
        objtree=objtree,
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
    )
    _link_modules_gpu(
        work=work,
        srctree=srctree,
        objtree=objtree,
        real_cc=real_cc,
        base_make_flags=base_make_flags,
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        jobs=jobs,
        check_lsmod=False,
    )
    return 0


def run_nix_extmod(argv: list[str]) -> int:
    if "--" in argv:
        idx = argv.index("--")
        cli_args, make_flags = argv[:idx], argv[idx + 1 :]
    else:
        cli_args, make_flags = argv, []

    ap = argparse.ArgumentParser(description="Ringo Nix out-of-tree module gpucc driver")
    ap.add_argument("--kdir", required=True)
    ap.add_argument("--extmod-dir", required=True)
    ap.add_argument("--work-dir", required=True)
    ap.add_argument("--gpucc-dir", required=True)
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 4)
    args = ap.parse_args(cli_args)

    check_rocm_gpu_access()

    kdir = Path(args.kdir).resolve()
    extmod_dir = Path(args.extmod_dir).resolve()
    work = Path(args.work_dir).resolve()
    work.mkdir(parents=True, exist_ok=True)
    gpucc_exe, client_exe = resolve_gpucc_bins(args.gpucc_dir)
    real_cc, base_make_flags = extract_make_cc_and_as(make_flags)
    jobs = max(1, args.jobs)

    print(
        f"Ringo Nix extmod gpucc: kdir={kdir}, extmod={extmod_dir}, "
        f"work={work}, gpucc={gpucc_exe}, jobs={jobs}",
        flush=True,
    )
    _build_extmod_gpu(
        work=work,
        kdir=kdir,
        extmod_dir=extmod_dir,
        real_cc=real_cc,
        base_make_flags=base_make_flags,
        gpucc_exe=gpucc_exe,
        client_exe=client_exe,
        jobs=jobs,
    )
    return 0


def main() -> int:
    if len(sys.argv) >= 2 and sys.argv[1] == "--capture-cc":
        if os.environ.get("GPUCC_NIX_MODE") != "1":
            _strip_busybox_from_path()
        handle_capture_cc_mode()
        return 0

    if len(sys.argv) >= 2 and sys.argv[1] == "--nix-kbuild":
        os.environ["GPUCC_NIX_MODE"] = "1"
        return run_nix_kbuild(sys.argv[2:])

    if len(sys.argv) >= 2 and sys.argv[1] == "--nix-extmod":
        os.environ["GPUCC_NIX_MODE"] = "1"
        return run_nix_extmod(sys.argv[2:])

    ensure_kernel_dev_env()
    _strip_busybox_from_path()

    ap = argparse.ArgumentParser(description="Ringo 7.4v4-gpucc unified GPU kernel builder")
    ap.add_argument(
        "--phase",
        choices=[*ALL_PHASES, "all"],
        default="all",
        help="Build phase to run (default: all)",
    )
    ap.add_argument("--clean", action="store_true", help="Remove existing gpucc work directory before running")
    ap.add_argument("--only-failed", action="store_true", help="Retry only previously failed TUs from report JSON")
    ap.add_argument("--gpucc-dir", help="Path containing `gpucc` and `gpucc-client` binaries")
    ap.add_argument("--work-dir", help="Work/output directory (default: $XDG_CACHE_HOME/ringo/kernel-gpucc)")
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 8, help="Kbuild/link parallel jobs")
    args = ap.parse_args()

    work = Path(args.work_dir).expanduser().resolve() if args.work_dir else default_work_dir()
    gpucc_exe, client_exe = resolve_gpucc_bins(args.gpucc_dir)

    phases = list(ALL_PHASES) if args.phase == "all" else [args.phase]
    print(f"Ringo 7.4v4-gpucc builder: work={work}, gpucc={gpucc_exe}, phases={phases}")

    for ph in phases:
        if ph == "prepare":
            phase_prepare(work, jobs=args.jobs, clean=args.clean)
        elif ph == "builtin":
            phase_builtin(work, gpucc_exe, client_exe, jobs=args.jobs, only_failed=args.only_failed)
        elif ph == "modules-capture":
            phase_modules_capture(work, jobs=args.jobs)
        elif ph == "modules-gpu":
            phase_modules_gpu(work, gpucc_exe, client_exe, only_failed=args.only_failed)
        elif ph == "modules-link":
            phase_modules_link(work, gpucc_exe, client_exe, jobs=args.jobs, only_failed=args.only_failed)
        elif ph == "v4l2loopback":
            phase_v4l2loopback(work, gpucc_exe, client_exe, jobs=args.jobs, only_failed=args.only_failed)
        elif ph == "stage":
            phase_stage(work, jobs=args.jobs)
        elif ph == "qemu":
            phase_qemu(work)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
