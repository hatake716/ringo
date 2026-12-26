# YouTube

Version 1.0.16

Ringo OS / NixOS 向けの専用アプリ。公式YouTube Web UIを、URLバーや戻るボタンがないChromium専用ウィンドウで表示します。HomeやShortsなどネイティブなナビゲーションを維持しつつ、Ringo の外観（ライト/ダーク・Liquid Glass・動的 Matugen / 手動 / 固定アクセントカラー・フォント）にリアルタイムで調和します。

## Ringo 外観同期 (`youtube-theme-host`)

起動時にプロファイルの `NativeMessagingHosts/org.ringo.youtube_theme.json` へネイティブメッセージングホスト（`youtube-theme-host`）を登録し、システム設定の外観・アクセントカラー（Matugen マルチカラー / 手動パレット / 固定 9 色）・Liquid Glass 濃度を YouTube 側の拡張 UI・設定画面・Gemini 接続カードへ同期します。`youtube-ambilight` 有効時は動画周辺の発光と背景制御を優先し、拡張パネルのみ Ringo Liquid Glass で描画します。

## 起動と操作

アプリグリッドまたは `youtube-desktop` コマンドで起動します。`Alt+Left` はブラウザナビゲーションコマンドです。

## Gemini要約

自動要約設定が有効な場合、通常動画を開くと右ペインでGemini要約が自動的に開始されます。既存の有効なキャッシュ済み要約は再利用されます。ライブ配信ではネイティブなチャットが維持され、要約による置き換えは行いません。

要約は「概要」「主な要点」「結論」の節に分けて表示します。主な要点は時刻の列と「見出し＋説明」の2段で並び、結論は枠で囲みます。`[mm:ss]` の時刻はチップになり、押すと再生中の動画のその位置へ移動します（広告の再生中は移動しません）。Geminiが繰り返す動画URLと動画カードは表示しません。

Geminiの応答は、最小化した一時ウィンドウでは構造が `display:none` のまま残ります。そのため本文の抽出は見た目（計算スタイル）を使わず、`hidden`・`aria-hidden`・動画カードなどの明示的な印だけで本文かどうかを判断します。

古いテキスト形式の要約（改行を持たない）は、対応するGeminiの会話から動画URLと回答本文が一致する場合に、再送信せずに元の構造を復元します。本文の一致は改行や空白の差を無視して判定します。復元できない場合は、節の見出し・時刻・動画カードを手がかりに平文から並べ直して表示します。

ユーザーは同一の専用ブラウザプロファイル内でYouTubeとGeminiに手動でサインインします。Gemini Webアカウントを使用し、Gemini API Keyは使用しません。自動Gemini要約は、同一プロファイル内に一時的な最小化されたGeminiポップアップウィンドウを開いて実行し、使用後に閉じます。明示的な「Geminiに接続」は、通常のマニュアルサインインのために同じプロファイルを開く手動操作です。

## ランキング

初期設定は日本地域です。地域・カテゴリを選択可能です。

音楽カテゴリは選択地域のDaily Chartで、動画のDay-over-Day View Percentage順にソートされたMusic Videosのみを使用します。ゲームカテゴリのDeltaはGlobal Cumulative ViewCountを使用し、2サンプル間隔が5分以上かつ正確なカウントがある場合のみ計算されます。初回観測では速度は計算されません。Data API KeyはGlobal Countsを持つMost Popular Candidatesを有効化しますが、実際のRegional View Growthではありません。このクライアントはすべての動画のRegional Growthをカバーできません。

## 音声

公式の日本語音声/吹き替えトラックが存在する場合のみ選択します。音声翻訳生成や原音の置き換えは行いません。設定はトグル可能で、手動でのYouTube音声選択もサポートします。

## Ambient Light

Upstream 2.38.17をバンドルし、JS/CSSは変更していません。MIT LICENSEを含みます。設定永続化のためアプリ固有のstable manifest.keyを追加しています。公開キーは認証情報ではありません。

## プロファイル

デフォルトは `~/.local/share/nixos-youtube-desktop/profile` です。`XDG_DATA_HOME` は絶対パスのみサポートし、相対パスは無視されフォールバックします。ログイン/キャッシュは保持され、ディレクトリはprivate 0700です。Git/Nix storeに認証情報はありません。

Client ID: `khlcddhgakjekeiknonhjibaipkikdjg`
Ambient ID: `mpdonjckjipgidcfclphmecpfcikjpeh`

自動要約用のGemini補助ウィンドウは、`macos-desktop` 拡張の
`lib/youtube-gemini-helper.js` が表示前に一度だけ最小化します。固定Client IDに由来する
窓のクラス名と、YouTube専用プロセスの起動引数・プロファイルが両方一致するときだけ
処理します。Chromiumが起動引数を1本の文字列に書き換えた場合は、実行ファイルと
専用プロファイルのロックのホスト名・PIDも照合します。主窓、設定画面、手動の
「Geminiに接続」は対象外です。識別できない窓や
すでに表示された窓には触らず、手動で復帰した窓も再最小化しません。Client IDを
変更する場合は、上記モジュールのクラス名定数も更新してください。
このShell拡張の更新は、`nixos-rebuild switch` 後にログアウト・再ログインすると
反映されます。

## 開発ファイル

リリースバージョンの更新（manifest、package、launcherの同時インクリメント、READMEおよびテストとの整合性）と、ビルド指紋付きワーカーエントリファイルの更新の両方が更新に必要です。Nixパスの再ビルドや指紋のみの変更では同一バージョンのホットリプレースはサポートされません。同一バージョンの更新はサポートされていません。適切な再起動後、実行中のワーカーとパッケージ化されたバイトを比較して検証してください。指紋のみでは更新を保証しません。

`desktop/ringo/apps/web-launchers-rs/src/bin/youtube_desktop.rs`, `desktop/ringo/apps/web-launchers-rs/src/bin/youtube_theme_host.rs`, `extension/`, `pkgs/youtube-desktop-rs.nix`, `desktop/ringo/modules/apps.nix`

## 検証

```bash
nix build --no-link --no-update-lock-file /etc/nixos#youtube-desktop-rs
node --test apps/youtube-desktop/tests/*.test.js
nix flake check --no-build --no-update-lock-file
```

## デプロイ

ChromiumのURLアプリは、Waylandでは `--class` と異なる
`chrome-www.youtube.com__-Default` というapp IDを使います。
デスクトップエントリの `StartupWMClass` をこの値に合わせ、タイルアシスタントの
候補でもYouTubeのアイコンを表示します。X11では既存の
`--class=org.nixos.YouTubeDesktop` がデスクトップファイル名に一致します。

```bash
sudo nixos-rebuild switch --flake /etc/nixos#nixos --no-update-lock-file
```

ビルド、スイッチ、実際のログイン済みGemini応答は別々の検証ステップです。Ambientソースはバージョン/ハッシュでピン留めし再現性を確保します。このREADMEは挙動とコマンドを記述し、テストが既にパスしたことを主張しません。

## 参考リンク

- [Gemini YouTube統合](https://support.google.com/gemini/answer/16622858?hl=ja)
- [YouTubeの音声言語](https://support.google.com/youtube/answer/13339776?hl=ja)
- [Ambient Light for YouTube](https://github.com/WesselKroos/youtube-ambilight)
