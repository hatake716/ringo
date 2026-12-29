# Native ROCm build/runtime environment for the upstream Strata installer.
# Keep the large mutable model files and Python venv in the user's Strata tree.
{ pkgs, lib, localPackages ? pkgs.localPackages, withHipblasLt ? true, ... }:

let
  rocm = pkgs.rocmPackages;
  rocmRoot = pkgs.symlinkJoin {
    name = "strata-rocm-${rocm.clr.version}";
    paths = [
      rocm.clr
      rocm.rocm-device-libs
      rocm.rocm-core
      rocm.rocm-runtime
      rocm.rocm-comgr
      rocm.hipblas
      rocm.hipblas-common
      rocm.rocblas
      rocm.rocsolver
      rocm.rocsparse
    ] ++ lib.optional withHipblasLt rocm.hipblaslt;
    postBuild = ''
      # setup.py requires a conventional ROCm prefix, including the compiler
      # under llvm and the device bitcode, before accepting a system install.
      test -x "$out/bin/hipcc"
      test -x "$out/llvm/bin/clang++"
      test -f "$out/lib/libhipblas.so"
      test -f "$out/lib/cmake/hip-lang/hip-lang-config.cmake"
      test -f "$out/include/hip/hip_runtime.h"
      test -d "$out/amdgcn/bitcode"
    '';
  };
  runtimeLibraries = lib.makeLibraryPath [
    rocmRoot
    pkgs.stdenv.cc.cc.lib
    pkgs.zlib
    pkgs.bzip2
    pkgs.xz
    pkgs.zstd
    pkgs.openssl
    pkgs.libffi
    pkgs.ncurses
    pkgs.readline
    pkgs.sqlite
  ];
  runtimePath = lib.makeBinPath (with pkgs; [
    bash
    coreutils
    findutils
    gnugrep
    gnused
    gcc
    cmake
    ninja
    git
    curl
    unzip
    uv
    python3
  ]);
in
pkgs.runCommand "strata-runtime" {
  nativeBuildInputs = [ pkgs.makeWrapper ];
  passthru = { inherit rocmRoot; };
  meta = {
    description = "Native NixOS ROCm environment for Strata on AMD Radeon";
    platforms = [ "x86_64-linux" ];
    mainProgram = "strata-runtime";
  };
} ''
  mkdir -p "$out/bin"
  makeWrapper ${localPackages.strata-rs.crates.strata-cli}/bin/strata-runtime "$out/bin/strata-runtime" \
    --set STRATA_ROCM_ROOT "${rocmRoot}" \
    --set STRATA_RUNTIME_LIBRARIES "${runtimeLibraries}" \
    --set STRATA_GCC_BIN "${pkgs.gcc}/bin/gcc" \
    --set STRATA_GXX_BIN "${pkgs.gcc}/bin/g++" \
    --set STRATA_CA_BUNDLE "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt" \
    --prefix PATH : "${runtimePath}"
''
