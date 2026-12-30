# Antigravity CLI (`antigravity-cli`) — 公式リリースマニフェスト追従オーバーライド
{
  lib,
  stdenv,
  upstreamPkgs,
}:
let
  upstream = upstreamPkgs.antigravity-cli;
  source = (builtins.fromJSON (builtins.readFile ./sources.json)).antigravity-cli;
  shouldOverride =
    stdenv.hostPlatform.system == "x86_64-linux"
    && lib.versionOlder upstream.version source.version;
in
if shouldOverride then
  upstream.overrideAttrs (_finalAttrs: prevAttrs: {
    passthru = prevAttrs.passthru // {
      sources = prevAttrs.passthru.sources // {
        inherit (source) version;
        platforms = prevAttrs.passthru.sources.platforms // {
          "x86_64-linux" = (prevAttrs.passthru.sources.platforms."x86_64-linux" or { }) // {
            glibc = {
              inherit (source) url hash;
            };
          };
        };
      };
    };
  })
else
  upstream
