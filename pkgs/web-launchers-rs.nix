# Category 2A Web アプリランチャー群の共通 Rust ワークスペース (desktop/ringo/apps/web-launchers-rs)。
#
# 個別パッケージ (google-calendar-rs, google-maps-rs, google-photos-rs, kindle-rs, youtube-desktop-rs)
# がこの出力のバイナリをラップして配布する。
{
  lib,
  fastCrane,
  ...
}:

let
  srcDir = ../desktop/ringo/apps/web-launchers-rs;
in
fastCrane.mkFastPackage {
  pname = "web-launchers-rs";
  version = "0.1.0";
  depsSrc = lib.cleanSourceWith {
    src = srcDir;
    name = "source";
    filter = path: type:
      builtins.baseNameOf path != "target" && lib.cleanSourceFilter path type;
  };
  src = lib.fileset.toSource {
    root = srcDir;
    fileset = lib.fileset.difference srcDir (lib.fileset.maybeMissing (srcDir + "/target"));
  };

  cargoLock = ../desktop/ringo/apps/web-launchers-rs/Cargo.lock;
  cargoExtraArgs = "--locked --workspace";
  cargoTestExtraArgs = "--locked --workspace";

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    for bin in \
      google-calendar-bin \
      google-maps-bin \
      google-photos-bin \
      kindle-bin \
      youtube-desktop-bin \
      youtube-prepare-extension-bin \
      youtube-theme-host-bin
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
