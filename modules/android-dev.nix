# modules/android-dev.nix — Android アプリのビルド環境 (SDK / NDK / JDK / Gradle)。
#
# Android SDK は nixpkgs の androidenv でバージョンを固定して組む。
# sdkmanager での後追いインストールは不要 (というより /nix/store は読み取り
# 専用なので出来ない)。バージョンを変えたいときはこのファイルの数値を書き換えて
# nixos-rebuild する。
#
# 一般的な Linux の android-studio と違い、SDK は ~/Android/Sdk ではなく
# /nix/store の下に来る。プロジェクト側からは下の ANDROID_HOME を見せる。

{ config, lib, pkgs, ... }:

let
  sp = config.ringo.spMode;
  adCfg = sp.settings.androidDev;
  # Android SDK 一式。ここに並ぶバージョンがそのまま実体になる。
  androidComposition = pkgs.androidenv.composeAndroidPackages {
    platformVersions = [ adCfg.platformVersion ];
    buildToolsVersions = [ adCfg.buildToolsVersion ];
    ndkVersions = [ adCfg.ndkVersion ];
    # NDK のビルドが使う CMake。トップレベルの pkgs.cmake (4.x) とは別物で、
    # externalNativeBuild が要求するのはこちら。
    cmakeVersions = [ adCfg.cmakeVersion ];
    includeNDK = true;
    # ソースとエミュレーター用イメージは重いので既定では入れない。
    includeSources = false;
    includeSystemImages = false;
    includeEmulator = false;
  };

  androidSdk = androidComposition.androidsdk;
  androidSdkRoot = "${androidSdk}/libexec/android-sdk";
in
lib.mkIf sp.features.androidDev {
  # Android SDK は Android SDK License 下の再頒布不可バイナリを含むため、
  # 明示的な承諾がないと評価エラーになる。
  nixpkgs.config.android_sdk.accept_license = true;

  environment.systemPackages = [
    androidSdk

    # ---- 公式の android CLI (プロジェクト生成・SDK 管理・エミュレータ・デバイス操作) ----
    # 公式インストーラーは ~/.local/bin とシェル rc を直接いじるので、nixpkgs の
    # 固定パッケージとしてシステム PATH に載せる。既存の ~/.android の設定・バンドルを共有する。
    pkgs.android-cli

    # ---- JVM 側 ----
    # Android Gradle Plugin が要求する JDK。java コマンドの実体もこれになる。
    pkgs.jdk17
    # nixpkgs の既定 (pkgs.gradle) は 8 系。9 系を明示して入れる。
    # プロジェクトに gradlew があるならそちらが優先されるので、これは
    # wrapper の無いプロジェクトや gradle init 用の保険。
    pkgs.gradle_9

    # ---- ネイティブビルド (NDK / externalNativeBuild) ----
    # gcc は modules/packages.nix が既に提供しているためここでは重複させない。
    pkgs.cmake
    pkgs.ninja
    pkgs.bison
    pkgs.flex

    # ---- ビルドスクリプトが呼ぶ道具 ----
    # git は modules/packages.nix が既に提供しているためここでは重複させない。
    pkgs.python3
    pkgs.bash
    pkgs.unzip
    pkgs.zip
  ];

  # Gradle と CMake が SDK を見つけるための場所。ANDROID_HOME は非推奨だが
  # 古いビルドスクリプトが今も見るので両方置く。
  environment.variables = {
    ANDROID_HOME = androidSdkRoot;
    ANDROID_SDK_ROOT = androidSdkRoot;
    ANDROID_NDK_ROOT = "${androidSdkRoot}/ndk-bundle";
    JAVA_HOME = "${pkgs.jdk17}";
  };

  # aapt2 は SDK 内の同梱バイナリを実行しようとして NixOS では失敗する。
  # Gradle に「Nix が組んだ aapt2 を使え」と伝えて回避する。
  environment.variables.GRADLE_OPTS =
    "-Dorg.gradle.project.android.aapt2FromMavenOverride=${androidSdkRoot}/build-tools/${adCfg.buildToolsVersion}/aapt2";

  # adb の udev ルールは systemd 258 以降が自動で面倒を見るため、
  # programs.adb.enable は不要 (指定するとビルドが止まる)。
  # adb 本体 (android-tools) は modules/packages.nix 側で既に入っている。
}
