# lsfg-vk-dual-gpu: Lossless Scaling Frame Generation (最新上流 + デュアルGPU対応パッチ)。
#
# ソース: https://git.lsfg-vk.dev/lsfg-vk.git (master + ./patches/lsfg-vk-dual-gpu.patch)
# レイヤーとCLIのみビルド (UI不要)。manifest は非標準サブディレクトリへ隔離し、
# systemPackages に入れても常時ロードされないようにする。
{ lib
, stdenv
, llvmPackages
, fetchgit
, cmake
, ninja
, vulkan-headers
, vulkan-loader
, patchelf
}:

stdenv.mkDerivation (finalAttrs: {
  pname = "lsfg-vk-dual-gpu";
  version = "2.0.0-unstable-2026-12-11";

  src = fetchgit {
    url = "https://git.lsfg-vk.dev/lsfg-vk.git";
    rev = "8619b495322e65c421e223c17b5393d069a1dae0";
    hash = "sha256-tigYzcegg+trgDEeOCXqDsIlyAC1Y6C+bh/+GDBO1HY=";
  };

  patches = [
    ./patches/lsfg-vk-dual-gpu.patch
  ];

  nativeBuildInputs = [
    cmake
    ninja
    patchelf
  ];

  buildInputs = [
    vulkan-headers
  ];

  # GCC 15 で失敗しうるので Clang を使う。
  CC = lib.getExe' llvmPackages.clang "clang";
  CXX = lib.getExe' llvmPackages.clang "clang++";

  cmakeFlags = [
    (lib.cmakeBool "LSFGVK_BUILD_UI" false)
    (lib.cmakeBool "LSFGVK_BUILD_CLI" true)
    (lib.cmakeBool "LSFGVK_BUILD_LAYER" true)
    (lib.cmakeBool "LSFGVK_INSTALL_LIBRARIES" false)
    (lib.cmakeBool "LSFGVK_MANAGED" true)
    # マニフェストの library_path に絶対パスを焼き込む。
    (lib.cmakeFeature "LSFGVK_LAYER_LIBRARY_PATH" "${placeholder "out"}/lib/liblsfg-vk-layer.so")
  ];

  # CMAKE_SKIP_RPATH / dlopen 向けに libvulkan.so.1 と libc++/libstdc++ の検索パスを明示追加する。
  postFixup = ''
    # Vulkan レイヤー (.so)
    patchelf --add-rpath "${lib.makeLibraryPath [ vulkan-loader llvmPackages.stdenv.cc.cc ]}" \
      "$out/lib/liblsfg-vk-layer.so"

    # CLI バイナリ
    patchelf --add-rpath "${lib.makeLibraryPath [ vulkan-loader llvmPackages.stdenv.cc.cc ]}" \
      "$out/bin/lsfg-vk-cli"
  '';

  # manifest を非標準ディレクトリへ隔離する。
  # share/vulkan/implicit_layer.d に置くと VK_LAYER_PATH を使わないアプリにも
  # 常時ロードされる。wrapper が VK_ADD_IMPLICIT_LAYER_PATH で明示的に指す。
  postInstall = ''
    mkdir -p "$out/share/lsfg-vk-dual-gpu/implicit_layer.d"
    mv "$out/share/vulkan/implicit_layer.d/VkLayer_LSFGVK_frame_generation.json" \
       "$out/share/lsfg-vk-dual-gpu/implicit_layer.d/VkLayer_LSFGVK_dual_gpu.json"
    rmdir "$out/share/vulkan/implicit_layer.d" 2>/dev/null || true
    rmdir "$out/share/vulkan" 2>/dev/null || true
  '';

  meta = {
    description = "Lossless Scaling Frame Generation — dual-GPU patched build (layer + CLI)";
    homepage = "https://lsfg-vk.dev/";
    license = lib.licenses.cc-by-nc-nd-40;
    platforms = [ "x86_64-linux" ];
    mainProgram = "lsfg-vk-cli";
  };
})
