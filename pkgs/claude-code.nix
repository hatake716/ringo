# Claude Code CLI (`claude-code`) — 公式リリースマニフェスト追従オーバーライド
{
  lib,
  stdenv,
  upstreamPkgs,
}:
let
  upstream = upstreamPkgs.claude-code;
  source = (builtins.fromJSON (builtins.readFile ./sources.json)).claude-code;
  shouldOverride =
    stdenv.hostPlatform.system == "x86_64-linux"
    && lib.versionOlder upstream.version source.version;
in
if shouldOverride then
  upstream.override {
    manifest = {
      inherit (source) version;
      platforms."linux-x64" = {
        binary = "claude.zst";
        inherit (source) checksum;
      };
    };
  }
else
  upstream
