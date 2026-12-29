# 独自パッケージ更新エンジンの並列 Rust 実装 (apps/package-update-rs)。
# unwrapped と薄いラッパーに分離し、rnix 更新時の Rust 再コンパイルを遮断する。
{
  pkgs,
  lib,
  stdenvNoCC,
  gtkWorkspaces,
  ...
}:

let
  unwrapped = gtkWorkspaces.mkAppsGtkPackage {
    pname = "package-update-rs-unwrapped";
    version = "0.1.0";
    memberDir = "package-update-rs";
    memberPackage = "package-update-rs";
    fileset = [
      (lib.fileset.difference
        ../apps/package-update-rs
        (lib.fileset.maybeMissing ../apps/package-update-rs/target)
      )
    ];
    doInstallCheck = false;
  };
in
stdenvNoCC.mkDerivation {
  pname = "package-update-rs";
  version = "0.1.0";
  dontUnpack = true;
  dontConfigure = true;
  dontBuild = true;

  nativeBuildInputs = [ pkgs.makeWrapper ];

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/bin"
    makeWrapper "${unwrapped}/bin/package-update" "$out/bin/package-update" \
      --suffix PATH : ${lib.makeBinPath [ pkgs.git pkgs.gnutar pkgs.gzip pkgs.localPackages.rnix ]}
    runHook postInstall
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/package-update"
    if ${pkgs.glibc.bin}/bin/ldd "${unwrapped}/bin/package-update" | grep -qiE 'libgtk-4|libpython|libQt6'; then
      echo "package-update must not link libgtk-4, libpython, or libQt6" >&2
      exit 1
    fi
    "$out/bin/package-update" --help >/dev/null
    runHook postInstallCheck
  '';

  passthru = {
    inherit unwrapped;
    cargoDepsArtifacts = unwrapped.cargoDepsArtifacts or null;
    tests = unwrapped.tests or { };
  };

  meta = {
    description = "Parallel Rust engine for inspecting and updating NixOS custom package source locks";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "package-update";
  };
}
