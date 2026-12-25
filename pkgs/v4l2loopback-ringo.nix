{
  lib,
  symlinkJoin,
  linuxPackagesFor,
  localPackages,
  ...
}:

let
  kernelPkgs =
    localPackages.linux-ringo.passthru.linuxPackages
      or (linuxPackagesFor localPackages.linux-ringo);
  pkg = kernelPkgs.v4l2loopback;
in
symlinkJoin {
  name = "v4l2loopback-ringo-${pkg.version}";
  paths = [ pkg ];
  postBuild = ''
    module_dir="$out/lib/modules/${kernelPkgs.kernel.modDirVersion}"
    test -d "$module_dir"
    rm -f "$module_dir"/modules.*
    test -f "$module_dir/updates/v4l2loopback.ko.zst" || test -f "$module_dir/updates/v4l2loopback.ko.xz"
    test -f "$module_dir/updates/v4l2loopback.ko.cer"
  '';

  meta = (pkg.meta or { }) // {
    description = "v4l2loopback kernel module for linux-ringo (depmod-clean)";
    license = pkg.meta.license or lib.licenses.gpl2Only;
    platforms = [ "x86_64-linux" ];
  };
}
