# 一時データの並列集計と一括削除 (cleanup-temp の Rust 版: apps/cleanup-temp-rs)。
{
  lib,
  gtkWorkspaces,
  git,
  ...
}:

gtkWorkspaces.mkAppsGtkPackage {
  pname = "cleanup-temp-rs";
  version = "1.0.0";
  memberDir = "cleanup-temp-rs";
  memberPackage = "cleanup-temp-rs";
  fileset = [
    (lib.fileset.difference
      ../apps/cleanup-temp-rs
      (lib.fileset.maybeMissing ../apps/cleanup-temp-rs/target)
    )
  ];

  nativeCheckInputs = [
    git
  ];

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/cleanup-temp"
    "$out/bin/cleanup-temp" --help > /dev/null
    "$out/bin/cleanup-temp" --list | grep -q nix-garbage
    runHook postInstallCheck
  '';

  meta = {
    description = "Report and clean unused temporary data in parallel (Rust)";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "cleanup-temp";
  };
}
