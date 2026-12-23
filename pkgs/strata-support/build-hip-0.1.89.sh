#!/usr/bin/env bash
# Build the local gfx1101 HIP 0.1.89 engines and CPU vision encoder from Strata 0.2.37.
set -euo pipefail

if [[ -z "${ROCM_PATH:-}" ]]; then
  exec strata-runtime bash "$0" "$@"
fi

source_dir=${1:-"$HOME/src/Strata-0.2.37"}
script_dir="$(cd "$(dirname "$0")" && pwd)"
resident_patch="$script_dir/resident-mlock-0.1.62.patch"
build_dir="$source_dir/build-gfx1101"
vision_dir="$source_dir/build-vision"
runtime_dir="$source_dir/terminal/engine"

if [[ "$(git -C "$source_dir" rev-parse HEAD)" != "7c98495a367b22cd968bb46f0a474058dbaf377b" ]]; then
  echo "Expected the 0.2.37 / Control 0.1.89 checkout at $source_dir" >&2
  exit 1
fi
if ! git -C "$source_dir" apply --reverse --check "$resident_patch" 2>/dev/null; then
  git -C "$source_dir" apply "$resident_patch"
fi

cmake -S "$source_dir/engine" -B "$build_dir" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DSTRATA_ENABLE_HIP=ON -DSTRATA_ENABLE_CUDA=OFF \
  -DSTRATA_BUILD_TESTS=OFF -DSTRATA_PORTABLE=OFF \
  -DCMAKE_HIP_ARCHITECTURES=gfx1101 \
  -DCMAKE_HIP_COMPILER="$ROCM_PATH/llvm/bin/clang++" \
  -DCMAKE_HIP_COMPILER_ROCM_ROOT="$ROCM_PATH" \
  -DCMAKE_PREFIX_PATH="$ROCM_PATH" \
  "-DCMAKE_HIP_FLAGS=--rocm-path=$ROCM_PATH --rocm-device-lib-path=$ROCM_PATH/amdgcn/bitcode"
cmake --build "$build_dir" --parallel "${CMAKE_BUILD_PARALLEL_LEVEL:-8}" --target strata strata-device

cmake -S "$source_dir/terminal/tools/vision" -B "$vision_dir" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release -DSTRATA_PORTABLE=OFF \
  -DSTRATA_VISION_CUDA=OFF -DSTRATA_VISION_HIP=OFF
cmake --build "$vision_dir" --parallel 2 --target strata-vision

install -d "$runtime_dir"
stage_dir=$(mktemp -d "$runtime_dir/.build-XXXXXX")
trap 'rm -rf -- "$stage_dir"' EXIT
install -m755 "$build_dir/strata" "$build_dir/strata-device" \
  "$vision_dir/bin/strata-vision" "$stage_dir/"
engine_version=$("$stage_dir/strata" --version)
if [[ "$engine_version" != "strata 0.1.89" ]]; then
  echo "Expected strata 0.1.89, built $engine_version" >&2
  exit 1
fi

python3 - "$source_dir/terminal" "$source_dir" "$stage_dir" <<'PY'
import json
import os
import sys
from pathlib import Path

terminal = Path(sys.argv[1]).resolve()
sys.path.insert(0, str(terminal))
import setup

if setup.engine_src().resolve() != Path(sys.argv[2]).resolve() / "engine":
    raise SystemExit(f"Unexpected engine_src: {setup.engine_src()}")
if setup.source_version() != "0.1.89":
    raise SystemExit(f"Expected source_version 0.1.89, got {setup.source_version()}")
metadata = {
    "source": "local-hip",
    "backend": "hip",
    "version": "0.1.89",
    "archs": ["gfx1101"],
    "vision": "cpu",
    "lib_dirs": [str(Path(os.environ["ROCM_PATH"]) / "lib")],
    "src": setup.source_hash(setup.ENGINE_SOURCES),
    "vision_src": setup.source_hash(setup.VISION_SOURCES),
}
(Path(sys.argv[3]) / "BUILD.json").write_text(json.dumps(metadata, indent=2) + "\n")
PY

for file in strata strata-device strata-vision BUILD.json; do
  mv -fT "$stage_dir/$file" "$runtime_dir/$file"
done
printf '%s installed in %s\n' "$engine_version" "$runtime_dir"
