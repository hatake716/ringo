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
    gtk3 # GSETTINGS_SCHEMAS_PATH のため
    glib
  ];

  # Electron 同梱バイナリは自前で patchelf する
  dontUnpack = true;
  dontBuild = true;
  dontPatchELF = true;
  dontWrapGApps = true; # ラッパーは自前で作り、gappsWrapperArgs だけ借りる

  rpath =
    lib.makeLibraryPath [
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
      libGL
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
      stdenv.cc.cc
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
    ]
    + ":${lib.getLib stdenv.cc.cc}/lib64";

  installPhase = ''
    runHook preInstall

    # .deb に setuid バイナリ (chrome-sandbox) が含まれるため dpkg -x は使えない
    dpkg --fsys-tarfile $src | tar --extract
    rm -rf usr/share/lintian usr/share/doc

    mkdir -p $out
    mv usr/* $out

    chmod -R g-w $out

    # 同梱バイナリ (Electron 本体 / virtiofsd / cowork-linux-helper /
    # chrome-native-host / *.node) を Nix store のライブラリに向ける
    for file in $(find $out -type f \( -perm /0111 -o -name \*.so\* -o -name \*.node \) ); do
      patchelf --set-interpreter "$(cat $NIX_CC/nix-support/dynamic-linker)" "$file" 2>/dev/null || true
      patchelf --set-rpath "${finalAttrs.rpath}:$out/lib/claude-desktop" "$file" 2>/dev/null || true
    done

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

    # /usr/bin/claude-desktop の壊れた symlink を起動ラッパで置き換える
    #
    # Wayland では Chromium の本体プロセスが描画ノードを 1 本開いたままにし、
    # 子 (cowork-linux-helper・Claude Code) にも継がせる。指定が無いと画面に
    # つないでいない ASRock (renderD129) を選び、Windows 11 VM の起動前検査が
    # 「GPU を使用中」と拒否する。画面のある ASUS を PCI アドレスで選ぶ。
    rm -f $out/bin/claude-desktop
    makeWrapper $out/lib/claude-desktop/claude-desktop $out/bin/claude-desktop \
      "''${gappsWrapperArgs[@]}" \
      --run 'node=/dev/dri/by-path/pci-0000:06:00.0-render; if [ -c "$node" ]; then set -- "--render-node-override=$node" "$@"; fi' \
      --prefix XDG_DATA_DIRS : "$GSETTINGS_SCHEMAS_PATH" \
      --suffix PATH : ${lib.makeBinPath [ xdg-utils qemu_kvm bubblewrap socat openssh ]} \
      --add-flags "--enable-gpu-rasterization --enable-smooth-scrolling --ignore-gpu-blocklist" \
      --add-flags "\''${NIXOS_OZONE_WL:+\''${WAYLAND_DISPLAY:+--ozone-platform-hint=auto --enable-features=WaylandWindowDecorations --enable-wayland-ime=true}}"

    # .desktop の Exec を絶対パスへ (メインエントリと Desktop Action の両方)
    substituteInPlace $out/share/applications/com.anthropic.Claude.desktop \
      --replace-fail "Exec=claude-desktop" "Exec=$out/bin/claude-desktop"

    runHook postInstall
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
