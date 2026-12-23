#!/usr/bin/env bash
# Build the local gfx1101 HIP Qwen4 0.1.89 main engine from Strata 0.2.37:
#   - q4-lite/strata (main engine compiled with -DSTRATA_GEOMETRY=q4_lite)
# Upstream retired standalone strata-q4-lite in 0.2.34; all Qwen4 tiers run on q4-lite/strata.
set -euo pipefail

if [[ -z "${ROCM_PATH:-}" ]]; then
  exec strata-runtime bash "$0" "$@"
fi

source_dir=${1:-"$HOME/src/Strata-0.2.37"}
script_dir="$(cd "$(dirname "$0")" && pwd)"
resident_patch="$script_dir/resident-mlock-0.1.62.patch"
main_build_dir="$source_dir/build-main-q4-lite-gfx1101"
engine_dir="$source_dir/terminal/engine"
main_engine_dir="$engine_dir/q4-lite"

if [[ "$(git -C "$source_dir" rev-parse HEAD)" != "7c98495a367b22cd968bb46f0a474058dbaf377b" ]]; then
  echo "Expected the 0.2.37 / Control 0.1.89 checkout at $source_dir" >&2
  exit 1
fi
if ! git -C "$source_dir" apply --reverse --check "$resident_patch" 2>/dev/null; then
  git -C "$source_dir" apply "$resident_patch"
fi

cmake -S "$source_dir/engine" -B "$main_build_dir" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DSTRATA_ENABLE_HIP=ON -DSTRATA_ENABLE_CUDA=OFF \
  -DSTRATA_BUILD_TESTS=OFF -DSTRATA_PORTABLE=OFF \
  -DSTRATA_GEOMETRY=q4_lite \
  -DCMAKE_HIP_ARCHITECTURES=gfx1101 \
  -DCMAKE_HIP_COMPILER="$ROCM_PATH/llvm/bin/clang++" \
  -DCMAKE_HIP_COMPILER_ROCM_ROOT="$ROCM_PATH" \
  -DCMAKE_PREFIX_PATH="$ROCM_PATH" \
  "-DCMAKE_HIP_FLAGS=--rocm-path=$ROCM_PATH --rocm-device-lib-path=$ROCM_PATH/amdgcn/bitcode"
cmake --build "$main_build_dir" --parallel "${CMAKE_BUILD_PARALLEL_LEVEL:-8}" --target strata

install -d "$main_engine_dir"
stage=$(mktemp -d "$engine_dir/.q4-lite-XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
install -m755 "$main_build_dir/strata" "$stage/strata"
main_version=$("$stage/strata" --version)
main_geometry=$("$stage/strata" --geometry)
if [[ "$main_version" != "strata 0.1.89" || "$main_geometry" != "q4_lite" ]]; then
  echo "Unexpected Qwen4 main engine version/geometry: $main_version ($main_geometry)" >&2
  exit 1
fi
mv -fT "$stage/strata" "$main_engine_dir/strata"
printf '%s (%s) installed in %s\n' "$main_version" "$main_geometry" "$main_engine_dir"
