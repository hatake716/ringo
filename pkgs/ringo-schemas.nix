# Lightweight GSettings schemas for Ringo without pulling in gnome-shell, mutter, or gjs.
# Provides:
#   - Minimal org.gnome.shell, org.gnome.mutter, and org.gnome.settings-daemon compatibility schemas
#   - All Ringo desktop/UI schemas (single authoritative copy of desktop schema)
#   - Compatibility directories under share/gnome-shell/extensions/{desktop,liquid-glass}@ringo.local
#     expected by Ringo Rust apps (RINGO_DESKTOP_SCHEMA_DIR & pulsar_glass_settings).
{
  lib,
  stdenvNoCC,
  glib,
}:
let
  extDir = ../desktop/ringo/extensions;
  coreSchemasDir = ../desktop/ringo/core/schemas;
in
stdenvNoCC.mkDerivation {
  pname = "ringo-schemas";
  version = "1.0.0";
  dontUnpack = true;
  dontConfigure = true;
  dontBuild = true;

  nativeBuildInputs = [ (lib.getDev glib) ];

  installPhase = ''
    runHook preInstall

    schema_dir="$out/share/gsettings-schemas/$name/glib-2.0/schemas"
    mkdir -p "$schema_dir"

    # Minimal compatibility schemas replacing pkgs.gnome-shell, pkgs.mutter, and pkgs.gnome-settings-daemon schemas
    install -m 0644 ${coreSchemasDir}/org.gnome.shell.compat.gschema.xml "$schema_dir/"
    install -m 0644 ${coreSchemasDir}/org.gnome.mutter.compat.gschema.xml "$schema_dir/"
    install -m 0644 ${coreSchemasDir}/org.gnome.settings-daemon.compat.gschema.xml "$schema_dir/"

    # Authoritative Ringo schemas (skip stale duplicate desktop schema under ringo-dock-rs)
    install -m 0644 ${extDir}/ringo-desktop/schemas/org.ringo.shell.extensions.desktop.gschema.xml "$schema_dir/"
    install -m 0644 ${extDir}/ringo-desktop/schemas/org.ringo.shell.extensions.desktop.widgets.gschema.xml "$schema_dir/"
    install -m 0644 ${extDir}/ringo-dock-rs/assets/schemas/org.ringo.shell.extensions.dock.gschema.xml "$schema_dir/"
    install -m 0644 ${extDir}/ringo-liquid-glass-rs/assets/schemas/org.ringo.shell.extensions.liquid-glass.gschema.xml "$schema_dir/"
    install -m 0644 ${extDir}/ringo-global-menu-rs/assets/schemas/org.ringo.shell.extensions.global-menu.gschema.xml "$schema_dir/"
    install -m 0644 ${extDir}/ringo-desktop-icons-rs/assets/schemas/org.ringo.shell.extensions.desktop-icons.gschema.xml "$schema_dir/"
    install -m 0644 ${extDir}/ringo-control-center/schemas/org.ringo.shell.extensions.control-center.layout.gschema.xml "$schema_dir/"
    install -m 0644 ${extDir}/ringo-fullscreen-space/schemas/org.ringo.shell.extensions.fullscreen-space.gschema.xml "$schema_dir/"
    install -m 0644 ${extDir}/ringo-panel-button/schemas/org.ringo.shell.extensions.panel-button.gschema.xml "$schema_dir/"
    install -m 0644 ${extDir}/ringo-workers-rs/assets/org.ringo.shell.extensions.circle-to-search.gschema.xml "$schema_dir/"

    # Non-colliding override filenames
    install -m 0644 ${extDir}/ringo-dock-rs/assets/schemas/05-ringo-base.gschema.override \
      "$schema_dir/05-ringo-dock-base.gschema.override"
    install -m 0644 ${extDir}/ringo-dock-rs/assets/schemas/10-ringo.gschema.override \
      "$schema_dir/10-ringo-dock.gschema.override"
    install -m 0644 ${extDir}/ringo-liquid-glass-rs/assets/schemas/05-ringo-base.gschema.override \
      "$schema_dir/05-ringo-lg-base.gschema.override"
    install -m 0644 ${extDir}/ringo-liquid-glass-rs/assets/schemas/10-ringo.gschema.override \
      "$schema_dir/10-ringo-lg.gschema.override"

    glib-compile-schemas --strict "$schema_dir"

    # Compatibility dir for RINGO_DESKTOP_SCHEMA_DIR
    desktop_dir="$out/share/gnome-shell/extensions/desktop@ringo.local/schemas"
    mkdir -p "$desktop_dir"
    install -m 0644 ${extDir}/ringo-desktop/schemas/org.ringo.shell.extensions.desktop.gschema.xml "$desktop_dir/"
    install -m 0644 ${extDir}/ringo-desktop/schemas/org.ringo.shell.extensions.desktop.widgets.gschema.xml "$desktop_dir/"
    glib-compile-schemas --strict "$desktop_dir"

    # Compatibility dir for system-settings::pulsar_glass_settings()
    lg_dir="$out/share/gnome-shell/extensions/liquid-glass@ringo.local"
    mkdir -p "$lg_dir/preferences" "$lg_dir/schemas"
    install -m 0644 ${extDir}/ringo-liquid-glass-rs/assets/metadata.json "$lg_dir/metadata.json"
    install -m 0644 ${extDir}/ringo-liquid-glass-rs/assets/preferences/tint-strength-keys "$lg_dir/preferences/tint-strength-keys"
    install -m 0644 ${extDir}/ringo-liquid-glass-rs/assets/schemas/org.ringo.shell.extensions.liquid-glass.gschema.xml "$lg_dir/schemas/"
    install -m 0644 ${extDir}/ringo-liquid-glass-rs/assets/schemas/05-ringo-base.gschema.override "$lg_dir/schemas/"
    install -m 0644 ${extDir}/ringo-liquid-glass-rs/assets/schemas/10-ringo.gschema.override "$lg_dir/schemas/"
    glib-compile-schemas --strict "$lg_dir/schemas"

    # Sanity checks
    test -f "$schema_dir/org.gnome.settings-daemon.compat.gschema.xml"
    test -f "$schema_dir/gschemas.compiled"
    test -f "$desktop_dir/gschemas.compiled"
    test -f "$lg_dir/schemas/gschemas.compiled"
    for key in appearance-auto dock-magnification-scale tiling-window-mode manual-accent-palette app-icon-style widget-style; do
      grep -q "<key name=\"$key\"" "$desktop_dir/org.ringo.shell.extensions.desktop.gschema.xml"
    done

    runHook postInstall
  '';

  meta = {
    description = "Standalone GSettings schemas for Ringo desktop (gnome-shell/mutter-free)";
    platforms = lib.platforms.linux;
  };
}
