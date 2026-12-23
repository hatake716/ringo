# Kindle

Chromium アプリモードで Web 版 Kindle の日本版（read.amazon.co.jp）を起動するランチャー。
amazon.co.jp のアカウントでそのままサインインでき、UI と Accept-Language は日本語に固定される。
ログイン状態と本棚は `~/.local/share/kindle` に保存される。
ウィンドウ内メニュー（`Ctrl+P`）から Chromium 標準の印刷・PDF 書き出しを使える。

## 使い方

- インストール: `./update.sh packages install kindle`
- アンインストール: `./update.sh packages uninstall kindle`
- アンインストール時も `~/.local/share/kindle` は自動削除しない。
- GNOME の検索から「Kindle」と入力するか、`kindle` コマンドで起動する。

## 本を読む画面

- 本はライブラリと同じウィンドウで開く。タブ列やアドレスバーなどブラウザの UI は出ない。
- ライブラリへは読書画面の「戻る」か `Alt+←` で戻る。
- ウィンドウの枠も消して読みたいときは `F11`（もう一度押すと戻る）。
- ストアなど read.amazon.co.jp の外（www.amazon.co.jp など）へのリンクは、
  これまでどおり同じプロファイルの通常の Chromium ウィンドウで開く（サインインは引き継がれる）。
- 更新後は、起動中の Kindle をいったん閉じてから開き直すと反映される。

### 仕組み

Web 版 Kindle のライブラリは、日本のマンガライブラリが有効なとき本を
`window.open(url, "_blank", "noopener,noreferrer")` で新しいタブに開く。
`--app` のウィンドウはタブを持てないため、Chromium はタブ列とアドレスバーの付いた
通常のウィンドウを別に作ってしまう。

ランチャーは同梱の拡張機能（`extension/`）を `--load-extension` で読み込む。
拡張機能は read.amazon.co.jp のページ本体より先に `window.open` を差し替え、
同じオリジンのページを新しいウィンドウで開く呼び出し（と `target="_blank"` のリンク）だけを
同じウィンドウでの移動に置き換える。権限は持たない。
サイト自身も同じタブで開く経路を持っており、読書画面の「戻る」は
`history.back()` かライブラリへの移動なので、そのままライブラリへ戻れる。

## 開発

- `nix build --no-link /etc/nixos#kindle-rs`（ランチャー）
- `node --test tests/same-window.test.js`（拡張機能の判定）
- `pkgs/kindle-rs.nix` のビルドで拡張機能の判定も検証します。
