# ChatGPT (Codex) Desktop — 公式 APT (.deb) + primaryRuntime 追従オーバーライド
{
  lib,
  stdenv,
  codex,
  upstreamPkgs,
}:
let
  baseUpstream = upstreamPkgs.chatgpt;
  upstream =
    if stdenv.hostPlatform.system == "x86_64-linux"
      && lib.versionOlder upstreamPkgs.codex.version codex.version then
      baseUpstream.override { inherit codex; }
    else
      baseUpstream;
  source = (builtins.fromJSON (builtins.readFile ./sources.json)).chatgpt;
  upstreamPrVer = upstream.passthru.sources."x86_64-linux".primaryRuntime.version or "0";
  sourcePr = source.primaryRuntime or null;
  shouldOverride =
    stdenv.hostPlatform.system == "x86_64-linux"
    && (
      lib.versionOlder upstream.version source.version
      || (
        upstream.version == source.version
        && sourcePr != null
        && lib.versionOlder upstreamPrVer sourcePr.version
      )
    );
in
if shouldOverride then
  upstream.overrideAttrs (_finalAttrs: prevAttrs: {
    passthru = prevAttrs.passthru // {
      sources = prevAttrs.passthru.sources // {
        "x86_64-linux" = {
          inherit (source) version;
          src = {
            inherit (source) url hash;
          };
          primaryRuntime =
            if sourcePr != null then
              {
                inherit (sourcePr) version;
                src = {
                  inherit (sourcePr) url hash;
                };
              }
            else
              null;
        };
      };
    };
  })
else
  upstream
