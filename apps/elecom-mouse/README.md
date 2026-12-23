# ELECOM マウス設定

ELECOM IST PLUS を NixOS / Linux から設定する、非公式の GTK4 / libadwaita アプリです。ELECOM Bridge E の設定用 HID インターフェースと直接通信します。Windows、Wine、入力イベントの横取り、常駐デーモンは不要です。

## 対象と機能

- 対象: IST PLUS（機器 ID `056e:01c7`）、ファームウェア `1.2.0`、ELECOM Bridge E（USB ID `056e:10ff`）経由。
- 本体に保存される 3 プロファイルの読み込み、編集、切り替え。
- DPI: 100–950 は 50 刻み、1000–4000 は 100 刻み。これは実機が返す対応範囲です。
- 左・右・ホイールクリック・戻る・進むの 5 ボタンを変更。マウス操作、コピー／貼り付けなどの定型ショートカット、音量・再生操作を選択できます。
- 電池残量とファームウェアの表示。
- 変更前のバックアップと、書き込み後の読み戻し。

適用した設定は本体で動作するため、アプリを終了しても有効です。編集中のプロファイルを選んだだけでは本体の動作プロファイルを切り替えません。「適用」で保存・切り替えを行います。

Bluetooth への直接接続、他の ELECOM 機種、レシーバーへのペアリング、ファームウェア更新、自由なマクロ編集、アプリごとの自動切り替えは対象外です。Windows 版マウスアシスタント全体の移植ではありません。別機種へ通信仕様を推測適用しません。

## 起動と NixOS への導入

```sh
nix build --no-link --print-out-paths --no-update-lock-file /etc/nixos#elecom-mouse-rs
nix run --no-update-lock-file /etc/nixos#elecom-mouse-rs
```

このリポジトリでは `modules/packages.nix` でアプリ、`modules/hardware.nix` で udev ルールを宣言しています。通常の NixOS システム反映後、アプリ一覧の「ELECOM マウス設定」から起動できます。反映にはリポジトリの承認手順を使用してください。

```sh
sudo nixos-rebuild switch --flake /etc/nixos#nixos --no-update-lock-file
```

アクセス権の変更は接続し直したデバイスに適用されます。アプリが権限不足を表示した場合は、ルールの反映後にレシーバーを抜き差ししてください。GUI を root で実行しないでください。マウスの電源が入り、接続先がこのレシーバーになっている必要があります。

## CLI

GUI と同じバックエンドを使う `elecom-mouse-cli` を同梱します。具体的なオプションは `--help` を参照してください。

```sh
elecom-mouse-cli list
elecom-mouse-cli status
elecom-mouse-cli status --profile 2
```

複数の対応機器がある場合は、`list` のデバイストークンを `--device` に渡します。デバイストークンは設定用 hidraw パスとペアリング相手を識別します。hidraw の番号だけを固定設定にしないでください。

## 設定の保護

読み込み時には本体設定を変更しません。ただし本体 API の仕様により、一時的な通信セッションの取得・解放を行います。

ボタンの未知の割り当ては保持し、変更のない設定を書き直さない設計です。左クリックをすべて消す設定は拒否します。編集開始後にレシーバーや対象マウスを取り替えた場合は、一覧を更新して再度読み込んでください。

書き込み前の状態は `$XDG_STATE_HOME/elecom-mouse/backups/`（通常 `~/.local/state/elecom-mouse/backups/`）に保存します。書き込みが途中で失敗した場合は復元を試み、復元にも失敗した場合はエラーとして伝えます。無線の切断中には復元できないため、接続を戻してから再読込して確認してください。

## 解析の根拠

解析元は利用者が提供した `ELECOM_MA_Setup_6.4.1.exe` です。

| ファイル | SHA-256 |
| --- | --- |
| インストーラー | `dbb8b63781dd26f0a39fd534cae779736d82d6c88eb310e5de8535c371f84680` |
| x64 `DeviceControl.dll` | `066c29416c9b12b1e6da29f49e9e2bc42d454e45e64d4d1ce88f846a3880485b` |
| x64 `TDeviceService.dll` | `d884c0b07edd53aa1596994173d35c5111295ce7a9a687db7e79f943f836dde3` |

インストーラーを実行せず、Advanced Installer のファイル表と先頭 512 バイトの XOR エンコードを解釈して、内蔵 7z アーカイブを展開しました。機種定義、.NET のコマンド呼び出し、ネイティブ DLL のパケット生成、画面側の機能 ID と実行方式を照合しています。配布物のソース、DLL、製品画像をこのアプリに組み込んでいません。

### 確認した通信形式

- Bridge E の設定インターフェース: Usage Page `0xffef`、Report ID `6`、Feature Report 64 バイト。キーボード・通常のマウス入力インターフェースは開きません。
- レシーバー照会: `06 04 length_le16 command payload…`。`0x16` が登録数、`0x17` が登録機器情報。
- マウス宛て: `06 05 3c 00 address_type MAC[6] EAHP[53]`。
- EAHP: エラー領域、読み書き種別、予約領域、16 ビットのコマンド、引数、検査値。読み取り `0x80`、書き込み `0x40`。
- 検査値はこのライブラリ固有の計算です。一般的な CRC-16 関数への置き換えはできません。
- 物理ボタン番号とプロファイル番号は通信上は 0 起点、画面ではプロファイル 1–3。

| コマンド | 用途 |
| --- | --- |
| `0x0001` | 一時セッション |
| `0x0103` / `0x0105` | 機種・ファームウェア / 電池 |
| `0x1001` | 利用可能な機能 ID |
| `0x1101` / `0x1901` | ボタン割り当て取得 / 書き込み |
| `0x2103` | 対応 DPI 範囲 |
| `0x2801` | 動作プロファイル |
| `0x2a03` / `0x2a04` | DPI 選択 / プロファイルの DPI 値 |

`0x2a03` 読み取りの先頭フィールドは実機でプロファイル番号を返しました。DPI インデックスとして再利用せず、次の 16 ビット値から実際の DPI を読みます。ボタンのデフォルト割り当てとカスタム割り当ては別々に保存されており、カスタム機能 ID `0` はデフォルトを使う指定です。

同一コマンドの前回応答や無線の一時的な無応答に注意が必要です。成功通知だけでは保存成功とみなさず、独立した読み戻しで確認します。

参考: [IST PLUS 製品仕様](https://www.elecom.co.jp/products/M-IT10MRSBK.html)、[公式マウスアシスタントの説明](https://www.elecom.co.jp/support/manual_web/products/type_01/mouseassistant_6/)、[Linux hidraw API](https://www.kernel.org/doc/html/latest/hid/hidraw.html)。

## 開発時の検証

```sh
./update.sh packages validate
nix build --no-link --no-update-lock-file .#elecom-mouse-rs
```

テストでは実機へ書き込みません。実機での変更検証では事前に全プロファイルを読み取り、検証後に元の状態との一致を確認してください。
