{
  lib,
  fastCrane,
  callPackage,
  coreutils,
  libvirt,
  virt-viewer,
  virtiofsd,
  util-linux,
}:

let
  renderer = callPackage ../vms/googlebook-os/graphics/virglrenderer { };
  srcDir = ../apps/googlebook-vm-rs;
in
fastCrane.mkFastPackage {
  pname = "googlebook-vm-rs";
  version = "0.1.0";
  depsSrc = lib.cleanSourceWith {
    src = srcDir;
    name = "source";
    filter = path: type: builtins.baseNameOf path != "target" && lib.cleanSourceFilter path type;
  };
  src = lib.fileset.toSource {
    root = srcDir;
    fileset = lib.fileset.difference srcDir (lib.fileset.maybeMissing (srcDir + "/target"));
  };
  cargoLock = ../apps/googlebook-vm-rs/Cargo.lock;

  env = {
    GOOGLEBOOK_ENV = "${lib.getBin coreutils}/bin/env";
    GOOGLEBOOK_VIRSH = "${lib.getBin libvirt}/bin/virsh";
    GOOGLEBOOK_VIEWER = "${lib.getBin virt-viewer}/bin/virt-viewer";
    GOOGLEBOOK_VIRTIOFSD = "${lib.getBin virtiofsd}/bin/virtiofsd";
    GOOGLEBOOK_RENDERER = "${lib.getLib renderer}/lib/libvirglrenderer.so.1";
    GOOGLEBOOK_UTIL_LINUX = "${lib.getBin util-linux}/bin";
  };

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/open-googlebook-os"
    test -x "$out/bin/qemu-system-x86_64"
    "$out/bin/serve-backup" --print-capabilities > /dev/null
    runHook postInstallCheck
  '';

  meta = {
    description = "GooglebookOS session launcher, isolated QEMU emulator and guarded virtiofs share";
    mainProgram = "open-googlebook-os";
    platforms = [ "x86_64-linux" ];
  };
}
