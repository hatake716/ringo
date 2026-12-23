# desktop/ringo/ui/assets.nix — Frozen upstream artwork & themes, rebranded as Ringo-*.
#
# Large binary artwork repositories remain pinned by fixed SRI hash.
# Installed paths are rebranded cleanly to Ringo-Base-{Light,Dark},
# Ringo-Icons-{Light,Dark,Base,Base-Light,Base-Dark,Normalized},
# Ringo-Cursor-{Light,Dark}, Ringo wallpapers, and Ringo sound theme.
{ pkgs }:
let
  frozen = builtins.fromJSON (builtins.readFile ./frozen-assets.json);
  fetchFrozen = key:
    let spec = frozen.${key}; in
    pkgs.fetchFromGitHub {
      inherit (spec) owner repo rev hash;
    };
  gtk = fetchFrozen "gtk";
  icons = fetchFrozen "icons";
  art = fetchFrozen "art";
  sound = fetchFrozen "sound";
in {
  themes = pkgs.runCommand "ringo-base-themes" {
    nativeBuildInputs = [ pkgs.glib.dev pkgs.xz ];
  } ''
    mkdir -p "$out/share/themes"
    cd "$out/share/themes"
    for mode in Dark Light; do
      tar xf ${gtk}/release/MacTahoe-$mode.tar.xz \
        MacTahoe-$mode/{gtk-2.0,gtk-3.0,gtk-4.0,gnome-shell,metacity-1,index.theme}
      mv "MacTahoe-$mode" "Ringo-Base-$mode"
      for ver in 3 4; do
        (
          cd "Ringo-Base-$mode/gtk-$ver.0"
          {
            echo '<gresources><gresource prefix="/org/gnome/theme">'
            find -L . -type f -printf '%P\n' | sort | while read -r file; do
              echo "<file>$file</file>"
            done
            echo '</gresource></gresources>'
          } > "$TMPDIR/gtk.xml"
          glib-compile-resources "$TMPDIR/gtk.xml" --target="$TMPDIR/gtk.gresource"
          rm -r -- ./*
          mv "$TMPDIR/gtk.gresource" .
          echo '@import url("resource:///org/gnome/theme/gtk.css");' > gtk.css
          echo '@import url("resource:///org/gnome/theme/gtk-dark.css");' > gtk-dark.css
        )
      done
    done
    install -Dm644 ${gtk}/COPYING "$out/share/licenses/Ringo-Base/COPYING"
  '';

  artwork = pkgs.runCommand "ringo-desktop-artwork" {
    nativeBuildInputs = [ pkgs.gtk3 ];
  } ''
    dest="$out/share/icons"
    mkdir -p "$dest"
    cp -r ${icons} icon-source
    chmod -R u+w icon-source
    bash icon-source/install.sh -n Ringo-Icons-Base -d "$dest" -t blue -b

    # Rewrite relative symlink targets before removing the original placeholder dirs
    # so Ringo-Icons-Base-{Light,Dark} keep resolving into Ringo-Icons-Base.
    for old_sub in "$dest/Ringo-Icons-Base-blue-light" "$dest/Ringo-Icons-Base-blue-dark"; do
      find "$old_sub" -type l | while IFS= read -r l; do
        target="$(readlink "$l")"
        case "$target" in
          ../Ringo-Icons-Base-blue/*)
            ln -sfn "../Ringo-Icons-Base/''${target#../Ringo-Icons-Base-blue/}" "$l"
            ;;
          ../Ringo-Icons-Base-light/*)
            ln -sfn "../Ringo-Icons-Base-Light/''${target#../Ringo-Icons-Base-light/}" "$l"
            ;;
          ../Ringo-Icons-Base-dark/*)
            ln -sfn "../Ringo-Icons-Base-Dark/''${target#../Ringo-Icons-Base-dark/}" "$l"
            ;;
          ../../Ringo-Icons-Base-blue/*)
            ln -sfn "../../Ringo-Icons-Base/''${target#../../Ringo-Icons-Base-blue/}" "$l"
            ;;
        esac
      done
    done
    # Copy any real files from placeholder dirs (light/dark/base) into the renamed targets
    # after removing empty leftovers, preferring install.sh's blue variants.
    rm -rf "$dest/Ringo-Icons-Base-tmp"
    cp -a "$dest/Ringo-Icons-Base-blue" "$dest/Ringo-Icons-Base-tmp"
    if [ -d "$dest/Ringo-Icons-Base" ]; then cp -an "$dest/Ringo-Icons-Base/." "$dest/Ringo-Icons-Base-tmp/"; fi
    rm -rf "$dest/Ringo-Icons-Base" "$dest/Ringo-Icons-Base-blue"
    mv "$dest/Ringo-Icons-Base-tmp" "$dest/Ringo-Icons-Base"

    for pair in "blue-light:Light:light" "blue-dark:Dark:dark"; do
      src_blue="Ringo-Icons-Base-''${pair%%:*}"
      rest="''${pair#*:}"
      dst_cap="Ringo-Icons-Base-''${rest%%:*}"
      src_low="Ringo-Icons-Base-''${rest#*:}"
      cp -a "$dest/$src_blue" "$dest/$dst_cap-tmp"
      if [ -d "$dest/$src_low" ]; then cp -an "$dest/$src_low/." "$dest/$dst_cap-tmp/"; fi
      rm -rf "$dest/$src_low" "$dest/$src_blue" "$dest/$dst_cap"
      mv "$dest/$dst_cap-tmp" "$dest/$dst_cap"
    done

    cp -r ${icons}/cursors/dist/. "$dest/Ringo-Cursor-Light/"
    cp -r ${icons}/cursors/dist-dark/. "$dest/Ringo-Cursor-Dark/"
    for t in Ringo-Icons-Base Ringo-Icons-Base-Light Ringo-Icons-Base-Dark; do
      apps_dir="$dest/$t/apps/scalable"
      if [ ! -L "$dest/$t/apps" ] && [ -d "$apps_dir" ] && [ ! -L "$apps_dir" ]; then
        test -s "$apps_dir/org.mozilla.Thunderbird.svg"
        test -s "$apps_dir/preferences-desktop-keyboard.svg"
        test -s "$apps_dir/terminal.svg"
        ln -sf org.mozilla.Thunderbird.svg "$apps_dir/org.mozilla.thunderbird.svg"
        ln -sf preferences-desktop-keyboard.svg "$apps_dir/input-keyboard.svg"
        ln -sf terminal.svg "$apps_dir/org.ringo.Terminal.svg"
      fi
      substituteInPlace "$dest/$t/index.theme" \
        --replace-fail 'Inherits=hicolor,breeze' 'Inherits=Ringo-Icons-Normalized,hicolor,breeze'
      gtk-update-icon-cache --force --ignore-theme-index "$dest/$t"
    done
    for mode in Light Dark; do
      test -s "$dest/Ringo-Icons-Base-$mode/apps/scalable/org.gnome.Nautilus.svg"
      test -s "$dest/Ringo-Icons-Base-$mode/apps/scalable/org.mozilla.thunderbird.svg"
      test -s "$dest/Ringo-Icons-Base-$mode/apps/scalable/input-keyboard.svg"
      test -s "$dest/Ringo-Icons-Base-$mode/apps/scalable/org.ringo.Terminal.svg"
    done
    test -s "$dest/Ringo-Cursor-Dark/cursors/left_ptr"

    # Ringo-Icons-{Light,Dark} wrapper themes uniting Base + Normalized + WhiteSur fallback
    for mode in Light Dark; do
      ws_parent="WhiteSur"
      if [ "$mode" = "Dark" ]; then ws_parent="WhiteSur-dark"; fi
      mkdir -p "$dest/Ringo-Icons-$mode"
      cat > "$dest/Ringo-Icons-$mode/index.theme" <<THEME
[Icon Theme]
Name=Ringo-Icons-$mode
Comment=Ringo $mode icon theme
Inherits=Ringo-Icons-Normalized,Ringo-Icons-Base-$mode,$ws_parent,hicolor
THEME
      gtk-update-icon-cache --force --ignore-theme-index "$dest/Ringo-Icons-$mode"
    done

    norm="$dest/Ringo-Icons-Normalized"
    mkdir -p "$norm/apps/256"
    cat > "$norm/index.theme" <<'THEME'
[Icon Theme]
Name=Ringo-Icons-Normalized
Comment=Normalized application icons sized to Ringo 87.5% squircle standard
Inherits=hicolor
Directories=apps/256

[apps/256]
Size=256
Context=Applications
Type=Scalable
MinSize=16
MaxSize=512
THEME
    gtk-update-icon-cache --force --ignore-theme-index "$norm"

    bg="$out/share/backgrounds"
    props="$out/share/gnome-background-properties"
    mkdir -p "$bg/Ringo" "$props" "$out/share/sounds/ringo"
    cp ${gtk}/wallpaper/MacTahoe-day.jpeg "$bg/Ringo/Ringo-day.jpeg"
    cp ${gtk}/wallpaper/MacTahoe-night.jpeg "$bg/Ringo/Ringo-night.jpeg"
    sed -e 's|@BACKGROUNDDIR@|'"$bg"'|g' \
        -e 's|MacTahoe/MacTahoe-|Ringo/Ringo-|g' \
        -e 's|<name>MacTahoe</name>|<name>Ringo</name>|g' \
        ${gtk}/wallpaper/MacTahoe.xml > "$props/ringo.xml"
    cp ${art}/pulsar-os-tahoe.png "$bg/ringo-tahoe.png"
    cat > "$props/ringo-tahoe.xml" <<XML
<?xml version="1.0"?>
<!DOCTYPE wallpapers SYSTEM "gnome-wp-list.dtd">
<wallpapers><wallpaper deleted="false"><name>Ringo Tahoe</name>
<filename>$bg/ringo-tahoe.png</filename><options>zoom</options>
</wallpaper></wallpapers>
XML
    cp -r ${sound}/theme/bigsur/. "$out/share/sounds/ringo/"
    if [ -f "$out/share/sounds/ringo/index.theme" ]; then
      sed -i 's/^Name=.*/Name=Ringo/' "$out/share/sounds/ringo/index.theme"
    fi
    test -s "$out/share/sounds/ringo/stereo/desktop-login.oga"
  '';

  wallpapers = pkgs.runCommand "ringo-default-wallpapers" { } ''
    LC_ALL=C
    shopt -s nullglob

    bg="$out/share/backgrounds/ringo-wallpapers"
    props="$out/share/gnome-background-properties"
    mkdir -p "$bg" "$props"

    {
      echo '<?xml version="1.0"?>'
      echo '<!DOCTYPE wallpapers SYSTEM "gnome-wp-list.dtd">'
      echo '<wallpapers>'
    } > "$props/ringo-wallpapers.xml"

    found=0
    for src in ${../wallpapers}/*; do
      [ -f "$src" ] || continue
      base="$(basename "$src")"
      case "''${base,,}" in
        *.png|*.jpg|*.jpeg|*.webp|*.jxl|*.svg|*.gif|*.bmp|*.tif|*.tiff) ;;
        *) continue ;;
      esac
      cp "$src" "$bg/$base"
      test -s "$bg/$base"

      stem="''${base%.*}"
      stem="$(printf '%s' "$stem" | sed -E 's/-[0-9]+$//; s/-[0-9]+x[0-9]+$//; s/[-_]+/ /g')"
      name="$(printf '%s' "$stem" | awk '{for(i=1;i<=NF;i++) $i=toupper(substr($i,1,1)) substr($i,2); print}')"
      esc_name="$(printf '%s' "$name" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g')"
      esc_path="$(printf '%s' "$bg/$base" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g')"

      cat >> "$props/ringo-wallpapers.xml" <<XML
  <wallpaper deleted="false">
    <name>$esc_name</name>
    <filename>$esc_path</filename>
    <options>zoom</options>
  </wallpaper>
XML
      found=$((found + 1))
    done

    echo '</wallpapers>' >> "$props/ringo-wallpapers.xml"

    if [ "$found" -eq 0 ]; then
      echo "ringo-default-wallpapers: no wallpaper images found in desktop/ringo/wallpapers" >&2
      exit 1
    fi
  '';
}
