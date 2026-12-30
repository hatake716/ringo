# Antigravity Desktop (`antigravity-hub`) — 公式マニフェスト追従オーバーライド
{
  lib,
  stdenv,
  fetchurl,
  upstreamPkgs,
}:
let
  upstream = upstreamPkgs.antigravity-hub;
  source = (builtins.fromJSON (builtins.readFile ./sources.json)).antigravity-hub;
  shouldOverride =
    stdenv.hostPlatform.system == "x86_64-linux"
    && lib.versionOlder upstream.version source.version;
in
if shouldOverride then
  upstream.overrideAttrs (_finalAttrs: prevAttrs: {
    inherit (source) version;
    src = fetchurl {
      inherit (source) url hash;
    };
    postInstall = (prevAttrs.postInstall or "") + ''
      if [ ! -e "$out/share/antigravity/antigravity" ] && [ -e "$out/share/antigravity/antigravity-app" ]; then
        ln -s antigravity-app "$out/share/antigravity/antigravity"
      fi
    '';
    passthru = prevAttrs.passthru // {
      inherit (source) buildId;
    };
  })
else
  upstream
