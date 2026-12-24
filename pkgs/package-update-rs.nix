# 独自パッケージ更新エンジンの並列 Rust 実装 (apps/package-update-rs)。
{
  pkgs,
  lib,
  rustPlatform,
  ...
}:

rustPlatform.buildRustPackage {
  pname = "package-update-rs";
  version = "0.1.0";

  src = lib.cleanSourceWith {
    src = ../apps/package-update-rs;
    filter = path: type:
      let
        base = builtins.baseNameOf path;
      in
      base != "target" && lib.cleanSourceFilter path type;
  };

  cargoLock = {
    lockFile = ../apps/package-update-rs/Cargo.lock;
  };

  nativeBuildInputs = [ pkgs.makeWrapper ];

  env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

  postInstall = ''
    wrapProgram "$out/bin/package-update" \
      --suffix PATH : ${lib.makeBinPath [ pkgs.git pkgs.gnutar pkgs.gzip pkgs.nix ]}
  '';

  doCheck = true;
  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/package-update"
    if ${pkgs.glibc.bin}/bin/ldd "$out/bin/.package-update-wrapped" | grep -qiE 'libgtk-4|libpython|libQt6'; then
      echo "package-update must not link libgtk-4, libpython, or libQt6" >&2
      exit 1
    fi
    "$out/bin/package-update" --help >/dev/null
    runHook postInstallCheck
  '';

  meta = {
    description = "Parallel Rust engine for inspecting and updating NixOS custom package source locks";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "package-update";
  };
}
