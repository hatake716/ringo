#!/usr/bin/env bash
# Build the local gfx1101 HIP Meta Muse-Glimmer 1.5 30B engine (strata-glimmer 0.1.99) from Strata 0.2.47.
set -euo pipefail

if [[ -z "${ROCM_PATH:-}" ]]; then
  exec strata-runtime bash "$0" "$@"
fi

source_dir=${1:-"$HOME/src/Strata-0.2.47"}
build_dir="$source_dir/build-glimmer-gfx1101"
engine_dir="$source_dir/terminal/engine"
glimmer_engine_dir="$engine_dir/glimmer"

if [[ "$(git -C "$source_dir" rev-parse HEAD)" != "03bfd7fa6b43cb5cde8f060b01ffb526eda0d7b3" ]]; then
  echo "Expected the 0.2.47 / Control 0.1.99 checkout at $source_dir" >&2
  exit 1
fi

rm -rf "$build_dir"
cmake -S "$source_dir/engine/src/glimmer" -B "$build_dir" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DSTRATA_ENABLE_HIP=ON -DSTRATA_ENABLE_CUDA=OFF \
  -DSTRATA_BUILD_TESTS=OFF \
  -DCMAKE_CXX_COMPILER="$ROCM_PATH/llvm/bin/clang++" \
  -DCMAKE_HIP_ARCHITECTURES=gfx1101 \
  -DCMAKE_HIP_COMPILER="$ROCM_PATH/llvm/bin/clang++" \
  -DCMAKE_HIP_COMPILER_ROCM_ROOT="$ROCM_PATH" \
  -DCMAKE_PREFIX_PATH="$ROCM_PATH" \
  "-DCMAKE_HIP_FLAGS=--rocm-path=$ROCM_PATH --rocm-device-lib-path=$ROCM_PATH/amdgcn/bitcode"
cmake --build "$build_dir" --parallel "${CMAKE_BUILD_PARALLEL_LEVEL:-8}" --target strata-glimmer

install -d "$glimmer_engine_dir"
stage=$(mktemp -d "$engine_dir/.glimmer-XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
install -m755 "$build_dir/strata-glimmer" "$stage/strata-glimmer"
glimmer_version=$("$stage/strata-glimmer" --version)
if [[ "$glimmer_version" != "strata-glimmer 0.1.99 (muse-glimmer)" ]]; then
  echo "Unexpected Muse-Glimmer engine version: $glimmer_version" >&2
  exit 1
fi
mv -fT "$stage/strata-glimmer" "$glimmer_engine_dir/strata-glimmer"
printf '%s installed in %s\n' "$glimmer_version" "$glimmer_engine_dir"
