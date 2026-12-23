# Google フォト専用ウィンドウ

このアプリは Google フォト公式Web版を、専用Chromiumウィンドウで開きます。
カスタムサイドバー、カスタムテーマ、読み込みオーバーレイは削除しました。
公式Webページをそのまま表示します。

## 起動

`写真` または `google-photos` を起動してください。

## プロファイル

ログイン状態は既存のプロファイルを引き続き使用します。
プロファイルは `XDG_DATA_HOME` が絶対パスなら `$XDG_DATA_HOME/nixos-google-photos/profile`、相対パスまたは未設定なら `~/.local/share/nixos-google-photos/profile` に保存されます。

## 旧拡張機能

旧UI拡張機能フォルダは、可能であれば `extension.disabled` へ名前変更され、既存バックアップは保持されます。
専用Chromiumインスタンスでは `--disable-extensions` が常に指定され、旧拡張機能は無効化されます。

## ビルド

```sh
cd /etc/nixos
./update.sh packages build google-photos-rs
```

## システムへの反映

`configuration.nix` → `desktop/default.nix` → `desktop/apps.nix` の順に読み込み、システムパッケージとして導入します。個別ビルドの成功と、実行中のシステムへの反映は別です。

```sh
sudo nixos-rebuild switch --flake /etc/nixos#nixos --no-update-lock-file
```

## テスト

```sh
nix build --no-link --no-update-lock-file /etc/nixos#google-photos-rs
```

作者: Strata

設計レビュー: Codex
