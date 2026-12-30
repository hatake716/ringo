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
    postFixup = (prevAttrs.postFixup or "") + ''
      desktop="$out/share/applications/antigravity-hub.desktop"
      if [ -f "$desktop" ]; then
        wm_class=""
        if [ -f "$out/share/antigravity/resources/app.asar" ]; then
          tmpdir="$(mktemp -d)"
          if (cd "$tmpdir" && asar extract-file "$out/share/antigravity/resources/app.asar" package.json >/dev/null 2>&1) && [ -f "$tmpdir/package.json" ]; then
            wm_class="$(grep -oE '"desktopName"[[:space:]]*:[[:space:]]*"[^"]+"' "$tmpdir/package.json" | head -n1 | sed -E 's/.*"([^"]+)"$/\1/' || true)"
            wm_class="''${wm_class%.desktop}"
          fi
          rm -rf "$tmpdir"
        fi
        case "$wm_class" in
          *[!A-Za-z0-9._-]*) wm_class="" ;;
        esac
        if [ -z "$wm_class" ] && [ -e "$out/share/antigravity/antigravity-app" ]; then
          wm_class="antigravity-app"
        fi
        if [ -n "$wm_class" ]; then
          chmod u+w "$desktop"
          if grep -q '^StartupWMClass=' "$desktop"; then
            sed -i -E "s|^StartupWMClass=.*|StartupWMClass=$wm_class|" "$desktop"
          else
            printf 'StartupWMClass=%s\n' "$wm_class" >> "$desktop"
          fi
          chmod 444 "$desktop"
        fi
      fi
    '';
    passthru = prevAttrs.passthru // {
      inherit (source) buildId;
    };
  })
else
  upstream
