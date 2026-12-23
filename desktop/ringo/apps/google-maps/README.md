# Google マップ専用ウィンドウ

このアプリは Google マップ公式Web版を、専用Chromiumウィンドウで開きます。
公式Webページをそのまま表示します。

## 起動

`地図` または `google-maps` を起動してください。

## プロファイル

ログイン状態は既存のプロファイルを引き続き使用します。
プロファイルは `XDG_DATA_HOME` が絶対パスなら `$XDG_DATA_HOME/nixos-google-maps/profile`、相対パスまたは未設定なら `~/.local/share/nixos-google-maps/profile` に保存されます。

専用Chromiumインスタンスでは `--disable-extensions` が常に指定されます。

## ビルド

```sh
cd /etc/nixos
./update.sh packages build google-maps-rs
```

## システムへの反映

`configuration.nix` → `desktop/default.nix` → `desktop/apps.nix` の順に読み込み、システムパッケージとして導入します。個別ビルドの成功と、実行中のシステムへの反映は別です。

```sh
sudo nixos-rebuild switch --flake /etc/nixos#nixos --no-update-lock-file
```

## テスト

```sh
nix build --no-link --no-update-lock-file /etc/nixos#google-maps-rs
```

作者: Strata
