# steam-dual-gpu: ASRock がホストにあるときは ASRock で描画し、ASUS で FG。
# Windows VM が ASRock を使っている間は ASUS 単体で描画する。
#
# Steam 起動オプション: steam-dual-gpu %command%
{
  lib,
  rustPlatform,
  localPackages,
  gamemode,
  runCommandLocal,
  vulkan-loader,
  file,
}:

let
  # pressure-vessel imports LD_PRELOAD libraries into the game's runtime, but
  # libgamemodeauto opens the GameMode client with dlopen after that import.
  # Name both by SONAME so the runtime selects the correct ELF class for each.
  steamGamemoderun = runCommandLocal "steam-dual-gpu-gamemoderun" { } ''
    substitute ${lib.getExe gamemode} "$out" \
      --replace-fail 'GAMEMODEAUTO_NAME="libgamemodeauto.so.0"' \
                     'GAMEMODEAUTO_NAME="libgamemodeauto.so.0:libgamemode.so.0"'
    chmod +x "$out"
  '';
in
rustPlatform.buildRustPackage {
  pname = "steam-dual-gpu";
  version = "3.1.0";

  src = lib.cleanSourceWith {
    src = ../apps/steam-dual-gpu-rs;
    filter = path: type:
      let
        base = builtins.baseNameOf path;
      in
      base != "target" && lib.cleanSourceFilter path type;
  };

  cargoLock = {
    lockFile = ../apps/steam-dual-gpu-rs/Cargo.lock;
  };

  env = {
    CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";
    STEAM_DUAL_GPU_LAYER_DIR = "${localPackages.lsfg-vk-dual-gpu}/share/lsfg-vk-dual-gpu/implicit_layer.d";
    STEAM_DUAL_GPU_CLI = "${localPackages.lsfg-vk-dual-gpu}/bin/lsfg-vk-cli";
    STEAM_DUAL_GPU_GAMEMODERUN = "${steamGamemoderun}";
    STEAM_DUAL_GPU_VULKAN_LIB_DIR = "${lib.getLib vulkan-loader}/lib";
  };

  doCheck = true;

  nativeInstallCheckInputs = [ file ];
  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/steam-dual-gpu"
    file "$out/bin/steam-dual-gpu" | grep -q "ELF 64-bit"
    "$out/bin/steam-dual-gpu" --help > /dev/null
    runHook postInstallCheck
  '';

  meta = {
    description = "ホストで使える Radeon に応じて Steam の描画とフレーム生成を割り当てるラッパー";
    license = lib.licenses.mit;
    platforms = [ "x86_64-linux" ];
    mainProgram = "steam-dual-gpu";
  };
}
