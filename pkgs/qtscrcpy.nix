###############################################################################
# QtScrcpy — 上流の安定版と、その QtScrcpyCore が要求するサーバーを組にする。
#
# nixpkgs の 3.3.3 は scrcpy-server を pkgs.scrcpy から流用し、serverVersion
# まで書き換えるため、4.x のビデオヘッダーを誤読して表示できなかった。
# 4.2.1 は QtScrcpyCore 9e388b8 が宣言する scrcpy-server 4.1 と組にする。
# アプリの版とサーバーの版は一致しない。更新時は、上流タグが固定する
# QtScrcpyCore の include/QtScrcpyCoreDef.h と src/device/server/server.h を
# 読み、両方の serverVersion と一致する公式サーバーを取得すること。
#
# 4.2.1 の設定とキーマップはユーザー領域へ保存される。既定値だけを store に
# 入れ、QTSCRCPY_DEFAULT_* で渡すので、保存先を読み取り専用にしない。
###############################################################################
{
  lib,
  qtscrcpy,
  fetchurl,
  fetchFromGitHub,
  android-tools,
}:

let
  version = "4.2.1";
  serverVersion = "4.1";

  # QtScrcpy v4.2.1 の gitlink と同じコミット。SSH の submodule URL を使わず
  # 二つの公式ソースを取得して組み合わせる。
  core = fetchFromGitHub {
    owner = "barry-ran";
    repo = "QtScrcpyCore";
    rev = "9e388b8aa48e4e1c2cfdef408ef00c4c6b45c921";
    hash = "sha256-l4dXccvazn0EfSzKSME0DXBbrVo9plTOH32XFE4Bvsc=";
  };

  scrcpyServer = fetchurl {
    url = "https://github.com/Genymobile/scrcpy/releases/download/v${serverVersion}/scrcpy-server-v${serverVersion}";
    hash = "sha256-3qy5ke0lCXFRYP/ceQfke0Fg6zDRVmIX6QR/1biFDK4=";
  };
in
qtscrcpy.overrideAttrs (old: {
  inherit version;

  src = fetchFromGitHub {
    owner = "barry-ran";
    repo = "QtScrcpy";
    tag = "v${version}";
    hash = "sha256-yiBrFP+PJAgF7jM2Ir7qjm3OkwZenmwMAW52pxxaujs=";
  };

  postUnpack = ''
    cp -r --no-preserve=mode ${core}/. "$sourceRoot/QtScrcpy/QtScrcpyCore/"
  '';

  patches = [ ./patches/qtscrcpy-system-dependencies.patch ]
    # FFmpeg 7 で消えた avcodec_close は avcodec_free_context が兼ねる。
    ++ builtins.filter
      (patch: baseNameOf patch == "remove_deprecated_avcodec_free_context.patch")
      old.patches;

  postPatch = ''
    # upstream のプロトコル宣言を書き換えない。変更されていたらここで止める。
    for header in QtScrcpy/QtScrcpyCore/include/QtScrcpyCoreDef.h \
                  QtScrcpy/QtScrcpyCore/src/device/server/server.h; do
      grep -Fq 'serverVersion = "${serverVersion}"' "$header"
    done
    substituteInPlace QtScrcpy/audio/audiooutput.cpp \
      --replace-fail 'sndcpy.sh' "$out/share/qtscrcpy/sndcpy.sh"
    substituteInPlace QtScrcpy/sndcpy/sndcpy.sh \
      --replace-fail 'ADB=./adb' "ADB=${lib.getExe' android-tools "adb"}" \
      --replace-fail 'SNDCPY_APK=sndcpy.apk' "SNDCPY_APK=$out/share/qtscrcpy/sndcpy.apk"
  '';

  postInstall = ''
    cp -r ../config ../keymap "$out/share/qtscrcpy/"
  '';

  preFixup = ''
    qtWrapperArgs+=(
      --set QTSCRCPY_ADB_PATH ${lib.getExe' android-tools "adb"}
      --set QTSCRCPY_SERVER_PATH ${scrcpyServer}
      --set QTSCRCPY_DEFAULT_CONFIG_PATH "$out/share/qtscrcpy/config"
      --set QTSCRCPY_DEFAULT_KEYMAP_PATH "$out/share/qtscrcpy/keymap"
    )
  '';
})
