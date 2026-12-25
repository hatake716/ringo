# lib/install-config.nix — インストールメディアで生成される ringo-install.json の読み込みと既定値。
#
# - ringo-install.json が存在しない場合 (既定値):
#   既定の ringo (または defaultUserName) / Asia/Tokyo / ja_JP.UTF-8 / jp106 / UEFI の設定を使用する。
# - ringo-install.json が存在する場合 (Ringo インストールメディアから導入した PC):
#   ターミナルインストーラーで選択した言語・キーボード・タイムゾーン・地域・ユーザー・
#   管理者・ブート方式を宣言的に反映する。

{ lib, configPath ? ../ringo-install.json, defaultUserName ? "ringo" }:

let
  hasConfig = configPath != null && builtins.pathExists configPath;
  raw =
    if hasConfig then
      builtins.fromJSON (builtins.readFile configPath)
    else
      { };

  getStr = key: default:
    if builtins.hasAttr key raw && builtins.isString raw.${key} && raw.${key} != "" then
      raw.${key}
    else
      default;

  getBool = key: default:
    if builtins.hasAttr key raw && builtins.isBool raw.${key} then
      raw.${key}
    else
      default;

  getNullableStr = key: default:
    if builtins.hasAttr key raw then
      if raw.${key} == null then null
      else if builtins.isString raw.${key} && raw.${key} != "" then raw.${key}
      else null
    else
      default;

  language = getStr "language" "ja";
  keyboardLayout = getStr "keyboardLayout" "jp";
  region = getStr "region" "JP";

  defaultLocale =
    if language == "en" then "en_US.UTF-8"
    else "ja_JP.UTF-8";

  defaultRegionLocale =
    if region == "JP" then "ja_JP.UTF-8"
    else if region == "US" then "en_US.UTF-8"
    else if region == "GB" then "en_GB.UTF-8"
    else if region == "CA" then "en_CA.UTF-8"
    else if region == "AU" then "en_AU.UTF-8"
    else if region == "DE" then "de_DE.UTF-8"
    else if region == "FR" then "fr_FR.UTF-8"
    else if region == "SG" then "en_SG.UTF-8"
    else if region == "TW" then "zh_TW.UTF-8"
    else if region == "KR" then "ko_KR.UTF-8"
    else defaultLocale;

  regionLocale = getStr "regionLocale" defaultRegionLocale;

  defaultNtpServers =
    if region == "JP" then [ "ntp.nict.jp" ]
    else if region == "US" then [ "0.us.pool.ntp.org" "1.us.pool.ntp.org" "2.us.pool.ntp.org" ]
    else if region == "GB" then [ "0.uk.pool.ntp.org" "1.uk.pool.ntp.org" "2.uk.pool.ntp.org" ]
    else if region == "CA" then [ "0.ca.pool.ntp.org" "1.ca.pool.ntp.org" "2.ca.pool.ntp.org" ]
    else if region == "AU" then [ "0.au.pool.ntp.org" "1.au.pool.ntp.org" "2.au.pool.ntp.org" ]
    else if region == "DE" then [ "0.de.pool.ntp.org" "1.de.pool.ntp.org" "2.de.pool.ntp.org" ]
    else if region == "FR" then [ "0.fr.pool.ntp.org" "1.fr.pool.ntp.org" "2.fr.pool.ntp.org" ]
    else if region == "SG" then [ "0.sg.pool.ntp.org" "1.sg.pool.ntp.org" "2.sg.pool.ntp.org" ]
    else if region == "TW" then [ "0.tw.pool.ntp.org" "1.tw.pool.ntp.org" "2.tw.pool.ntp.org" ]
    else if region == "KR" then [ "0.kr.pool.ntp.org" "1.kr.pool.ntp.org" "2.kr.pool.ntp.org" ]
    else [ "0.nixos.pool.ntp.org" "1.nixos.pool.ntp.org" "2.nixos.pool.ntp.org" ];

  ntpServers =
    if builtins.hasAttr "ntpServers" raw && builtins.isList raw.ntpServers && raw.ntpServers != [ ] then
      raw.ntpServers
    else
      defaultNtpServers;

  userName = getStr "userName" defaultUserName;
  userIsAdmin = getBool "userIsAdmin" true;
  adminName = getNullableStr "adminName" null;
  separateAdminUser =
    (!userIsAdmin)
    && adminName != null
    && adminName != "root"
    && adminName != userName;

  xkbLayout = if keyboardLayout == "us" then "us" else "jp";
  xkbModel = if keyboardLayout == "us" then "pc105" else "jp106";
  consoleKeyMap = if keyboardLayout == "us" then "us" else "jp106";

  bootMode = getStr "bootMode" "uefi";
  grubDevice = getNullableStr "grubDevice" null;
  dualBoot = getBool "dualBoot" false;
  efiMountPoint = getStr "efiMountPoint" (if dualBoot then "/boot/efi" else "/boot");
in
{
  isInstalledHost = hasConfig;
  hostName = getStr "hostName" "ringo";
  inherit
    userName
    userIsAdmin
    adminName
    separateAdminUser
    language
    defaultLocale
    keyboardLayout
    xkbLayout
    xkbModel
    consoleKeyMap
    region
    regionLocale
    ntpServers
    bootMode
    grubDevice
    dualBoot
    efiMountPoint;
  timeZone = getStr "timeZone" "Asia/Tokyo";
  # インストールメディア導入機では全地域ロケールがオフラインで即時切替できるよう
  # ビルド済み標準 pkgs.glibcLocales ("all") を参照する。
  supportedLocales =
    if hasConfig then
      [ "all" ]
    else
      [
        "ja_JP.UTF-8/UTF-8"
        "en_US.UTF-8/UTF-8"
      ];
}
