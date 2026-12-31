{
  lib,
  symlinkJoin,
  linuxPackagesFor,
  localPackages,
  ...
}:

let
  mkWrapped = kPkgs:
    let
      pkg = kPkgs.v4l2loopback;
    in
    symlinkJoin {
      name = "v4l2loopback-ringo-${pkg.version}";
      paths = [ pkg ];
      postBuild = ''
        module_dir="$out/lib/modules/${kPkgs.kernel.modDirVersion}"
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
    };

  kernelPkgs =
    localPackages.linux-ringo.passthru.linuxPackages
      or (linuxPackagesFor localPackages.linux-ringo);
  cpuKernelPkgs =
    localPackages.linux-ringo.passthru.cpu.passthru.linuxPackages
      or kernelPkgs;
  useGpucc = localPackages.linux-ringo.passthru.useGpucc or false;
  wrapped = mkWrapped kernelPkgs;
in
wrapped // {
  passthru = (wrapped.passthru or { }) // {
    inherit useGpucc;
    cpu = mkWrapped cpuKernelPkgs;
  };
}
