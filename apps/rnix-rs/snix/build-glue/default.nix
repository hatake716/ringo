{ depot, pkgs, ... }:

depot.snix.crates.workspaceMembers.snix-build-glue.build.override {
  runTests = true;
  testPreRun = ''
    export SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt
  '';
}
