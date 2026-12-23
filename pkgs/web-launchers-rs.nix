# Category 2A Web アプリランチャー群の共通 Rust ワークスペース (desktop/ringo/apps/web-launchers-rs)。
#
# 個別パッケージ (google-calendar-rs, google-maps-rs, google-photos-rs, kindle-rs, youtube-desktop-rs)
# がこの出力のバイナリをラップして配布する。
{
  lib,
  rustPlatform,
  ...
}:

rustPlatform.buildRustPackage {
  pname = "web-launchers-rs";
  version = "0.1.0";
  src = lib.cleanSourceWith {
    src = ../desktop/ringo/apps/web-launchers-rs;
    filter = path: type:
      let
        base = builtins.baseNameOf path;
      in
      base != "target" && lib.cleanSourceFilter path type;
  };

  cargoLock = {
    lockFile = ../desktop/ringo/apps/web-launchers-rs/Cargo.lock;
  };

  env.CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0";

  doCheck = true;

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    for bin in \
      google-calendar-bin \
      google-maps-bin \
      google-photos-bin \
      kindle-bin \
      youtube-desktop-bin \
      youtube-prepare-extension-bin
    do
      test -x "$out/bin/$bin"
      "$out/bin/$bin" --help > /dev/null
    done
    runHook postInstallCheck
  '';

  meta = {
    description = "Rust Web-app Chromium launchers and YouTube extension builder";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
  };
}
