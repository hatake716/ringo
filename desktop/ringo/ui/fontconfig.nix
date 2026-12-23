# desktop/macos/fontconfig.nix — macOS 風の文字レンダリング設定。
#
# ホスト (fonts.fontconfig.localConf) と Flatpak の私有 fontconfig の両方が
# 同じ macosFontconfigRules を使う。片方だけ変えないこと。
{ pkgs }:

let
  # stem darkening の設定値。ホストの environment.sessionVariables と、
  # applySettings が Flatpak へ配る overrides の両方がこの 1 つを参照する。
  # config 経由で読むと applySettings → systemPackages → config の循環に
  # なるため、ここで束縛して両者に配る。
  freetypeProperties =
    "cff:no-stem-darkening=0 autofitter:no-stem-darkening=0 "
    + "type1:no-stem-darkening=0 t1cid:no-stem-darkening=0";

  # Keep the host and Flatpak font stacks on the same macOS-like UI family
  # order. Flatpak's runtime applies user rules at a different point in its
  # Fontconfig pipeline, so cover both the normalized and CSS family names.
  macosFontconfigRules = ''
    <!-- macOS 相当のレンダリング。ホスト側の fonts.fontconfig.* と同じ値を
         Flatpak の私有 fontconfig にも届ける。/etc/fonts に書いた設定は
         サンドボックス内には入らないため、ここに書かないとホストのアプリと
         Flatpak のアプリで文字の太さが食い違う。片方だけ変えないこと。

         hintslight を選ぶ理由は fonts.fontconfig.hinting のコメントを参照
         (stem darkening が autofitter 経由でしか効かないため)。 -->
    <match target="pattern">
      <edit name="antialias"  mode="assign"><bool>true</bool></edit>
      <edit name="hinting"    mode="assign"><bool>true</bool></edit>
      <edit name="hintstyle"  mode="assign"><const>hintslight</const></edit>
      <edit name="rgba"       mode="assign"><const>none</const></edit>
      <edit name="lcdfilter"  mode="assign"><const>lcdnone</const></edit>
    </match>

    <!-- Fontconfig normalizes CSS sans-serif and system-ui to "sans" and
         "system". Keep Geist for Latin runs while ensuring Japanese glyphs
         reach IBM Plex Sans JP before Noto. -->
    <match target="pattern">
      <test name="lang" compare="contains">
        <string>ja</string>
      </test>
      <test qual="any" name="family" compare="eq">
        <string>sans</string>
      </test>
      <edit name="family" mode="prepend" binding="strong">
        <string>Geist</string>
        <string>IBM Plex Sans JP</string>
      </edit>
    </match>
    <match target="pattern">
      <test name="lang" compare="contains">
        <string>ja</string>
      </test>
      <test qual="any" name="family" compare="eq">
        <string>sans-serif</string>
      </test>
      <edit name="family" mode="prepend" binding="strong">
        <string>Geist</string>
        <string>IBM Plex Sans JP</string>
      </edit>
    </match>
    <match target="pattern">
      <test name="lang" compare="contains">
        <string>ja</string>
      </test>
      <test qual="any" name="family" compare="eq">
        <string>system</string>
      </test>
      <edit name="family" mode="prepend" binding="strong">
        <string>Geist</string>
        <string>IBM Plex Sans JP</string>
      </edit>
    </match>
    <match target="pattern">
      <test name="lang" compare="contains">
        <string>ja</string>
      </test>
      <test qual="any" name="family" compare="eq">
        <string>serif</string>
      </test>
      <edit name="family" mode="prepend" binding="strong">
        <string>Noto Serif CJK JP</string>
      </edit>
    </match>

    <!-- GTK and GNOME request Geist explicitly rather than a generic alias. -->
    <alias binding="same">
      <family>Geist</family>
      <prefer>
        <family>Geist</family>
        <family>IBM Plex Sans JP</family>
        <family>Noto Sans CJK JP</family>
      </prefer>
    </alias>
  '';

  flatpakFontconfigTemplate = pkgs.writeText "nixos-macos-flatpak-fontconfig.conf" ''
    <?xml version="1.0"?>
    <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
    <fontconfig>
      <!-- The bindfs bridge exposes real font files here; the per-app cache
           path is filled by apply-macos-desktop inside each private home. -->
      <dir>/run/host/fonts</dir>
      <cachedir>@FLATPAK_FONT_CACHE@</cachedir>
      ${macosFontconfigRules}
    </fontconfig>
  '';

  # Some Flatpaks, including LibreOffice, explicitly mount the host user's
  # Fontconfig directory read-only and thereby hide their private copy. Keep a
  # matching host-user file for those applications; their runtime still needs
  # the explicit /run/host/fonts directory.
  flatpakSharedFontconfig = pkgs.writeText "nixos-macos-flatpak-shared-fontconfig.conf" ''
    <?xml version="1.0"?>
    <!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
    <fontconfig>
      <dir>/run/host/fonts</dir>
      ${macosFontconfigRules}
    </fontconfig>
  '';
in
{
  inherit freetypeProperties macosFontconfigRules;
  inherit flatpakFontconfigTemplate flatpakSharedFontconfig;
}
