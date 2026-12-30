###############################################################################
# Claude Desktop (Linux beta) — Anthropic 公式 .deb を NixOS 向けに再パッケージ
#
# 公式サポートは Debian / Ubuntu のみ (https://code.claude.com/docs/en/desktop-linux)
# のため、apt リポジトリで配布されている公式ビルドをそのまま取得し、
# autoPatchelf 相当の処理で Nix store 上のライブラリへ解決させている。
#
# 更新: ./update.sh packages update claude-desktop (sources.json を更新)。
###############################################################################
{
  lib,
  stdenv,
  fetchurl,
  autoPatchelfHook,
  dpkg,
  makeShellWrapper,
  wrapGAppsHook3,

  alsa-lib,
  at-spi2-atk,
  at-spi2-core,
  atk,
  cairo,
  cups,
  curl,
  dbus,
  expat,
  fontconfig,
  freetype,
  gdk-pixbuf,
  glib,
  gtk3,
  libGL,
  libappindicator-gtk3,
  libcap_ng,
  libdrm,
  libgbm,
  libnotify,
  libpulseaudio,
  libseccomp,
  libsecret,
  libuuid,
  libxcb,
  libxkbcommon,
  nspr,
  nss,
  pango,
  pipewire,
  systemd,
  wayland,

  libx11,
  libxcomposite,
  libxcursor,
  libxdamage,
  libxext,
  libxfixes,
  libxi,
  libxkbfile,
  libxrandr,
  libxrender,
  libxscrnsaver,
  libxshmfence,
  libxtst,

  # 実行時に PATH から探されるもの
  xdg-utils,
  qemu_kvm,
  # 2.26454 の公式 .deb が追加したサンドボックス用の推奨依存。
  # 同梱 Code は PATH から bwrap とネットワークプロキシ用 socat を探す。
  bubblewrap,
  socat,
  # 2.37337 の SSH 接続用 (Recommends: openssh-client; app.asar が ssh/ssh-keygen/ssh-add を PATH 探索)
  openssh,

  # $BROWSER シムの sh 側の空コマンド (installPhase 参照)
  coreutils,
}:

let
  source = (builtins.fromJSON (builtins.readFile ./sources.json)).claude-desktop;
in
stdenv.mkDerivation (finalAttrs: {
  pname = "claude-desktop";
  inherit (source) version;

  src = fetchurl {
    inherit (source) url hash;
  };

  nativeBuildInputs = [
    autoPatchelfHook
    dpkg
    # NIXOS_OZONE_WL / WAYLAND_DISPLAY を --add-flags 内でシェル展開するため、
    # バイナリラッパ (makeCWrapper) ではなくシェルラッパを使う。
    # wrapGAppsHook3 は makeBinaryWrapper を伝播するので上書きしないと
    # そちらが勝ってしまい、"${NIXOS_OZONE_WL:+...}" が未展開のまま
    # Electron の引数として渡される。
    makeShellWrapper
    (wrapGAppsHook3.override { makeWrapper = makeShellWrapper; })
  ];

  buildInputs = [
    alsa-lib
    at-spi2-atk
    at-spi2-core
    atk
    cairo
    cups
    curl
    dbus
    expat
    fontconfig
    freetype
    gdk-pixbuf
    glib
    gtk3
    libappindicator-gtk3
    libcap_ng # 同梱 virtiofsd (Cowork VM) が必要とする
    libdrm
    libgbm
    libnotify
    libpulseaudio
    libseccomp # 同上
    libsecret
    libuuid
    libxcb
    libxkbcommon
    nspr
    nss
    pango
    pipewire
    stdenv.cc.cc.lib
    systemd
    wayland

    libx11
    libxcomposite
    libxcursor
    libxdamage
    libxext
    libxfixes
    libxi
    libxkbfile
    libxrandr
    libxrender
    libxscrnsaver
    libxshmfence
    libxtst
  ];

  runtimeDependencies = map lib.getLib [
    alsa-lib
    cups
    curl
    libGL
    libappindicator-gtk3
    libdrm
    libgbm
    libnotify
    libpulseaudio
    libsecret
    pipewire
    systemd
    wayland
  ];

  appendRunpaths = [ "${lib.getLib libGL}/lib" ];

  dontUnpack = true;
  dontBuild = true;
  dontStrip = true;
  dontWrapGApps = true; # ラッパーは自前で作り、gappsWrapperArgs だけ借りる
  strictDeps = true;

  installPhase = ''
    runHook preInstall

    # .deb に setuid バイナリ (chrome-sandbox) が含まれるため dpkg -x は使えない
    dpkg --fsys-tarfile $src | tar --extract
    rm -rf usr/share/lintian usr/share/doc

    mkdir -p $out
    mv usr/* $out

    chmod -R g-w $out

    # Nix store 上では setuid を付けられないので SUID sandbox ヘルパは使えない。
    # 削除して Electron を namespace sandbox にフォールバックさせる
    # (NixOS は非特権 user namespace が有効なので sandbox は維持される)。
    rm -f $out/lib/claude-desktop/chrome-sandbox

    # Code セッションの $BROWSER 用シム (sh/JS ポリグロット。2.2553.13 には無く
    # 2.9939.4 で存在を確認)。4.29.0 では同梱されなくなったため、存在する場合
    # だけ置換する。
    # 各行の先頭 `//usr/bin/true;` は sh では空コマンド、JS では行コメントになる
    # 仕掛けだが、NixOS には /usr/bin/true が無く、sh で走るたびに
    # "No such file or directory" を stderr に出す (処理は `;` で続く)。
    # 先頭の // を保ったまま store の true に向ける。アプリはこのファイルを
    # 読んで sha256 を名前に付けた複製を使うだけで、中身の照合はしていない。
    if [ -f $out/lib/claude-desktop/resources/claude-browser-shim.js ]; then
      substituteInPlace $out/lib/claude-desktop/resources/claude-browser-shim.js \
        --replace-fail "//usr/bin/true;" "/${coreutils}/bin/true;"
    fi

    # /usr/bin/claude-desktop の壊れた symlink を除去し、postFixup でラップする。
    # (.desktop の Exec=claude-desktop は modules/packages.nix の共通ラッパー経由で解決させる)
    rm -f $out/bin/claude-desktop

    runHook postInstall
  '';

  preFixup = ''
    addAutoPatchelfSearchPath "$out/lib/claude-desktop"
  '';

  postFixup = ''
    makeShellWrapper $out/lib/claude-desktop/claude-desktop $out/bin/claude-desktop \
      "''${gappsWrapperArgs[@]}" \
      --prefix XDG_DATA_DIRS : "$GSETTINGS_SCHEMAS_PATH" \
      --suffix PATH : ${lib.makeBinPath [ xdg-utils qemu_kvm bubblewrap socat openssh ]} \
      --add-flags "\''${NIXOS_OZONE_WL:+\''${WAYLAND_DISPLAY:+--ozone-platform-hint=auto --enable-features=WaylandWindowDecorations}}"
  '';

  meta = {
    description = "Desktop application for Claude.ai (official Linux beta build)";
    homepage = "https://claude.ai";
    downloadPage = "https://code.claude.com/docs/en/desktop-linux";
    sourceProvenance = with lib.sourceTypes; [ binaryNativeCode ];
    license = lib.licenses.unfree;
    platforms = [ "x86_64-linux" ];
    mainProgram = "claude-desktop";
  };
})
