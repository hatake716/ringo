# ASRock B550M Steel Legend / Polychrome RGB 解析記録

2026-11-15。ユーザー提供の Windows インストーラーを実行せずに展開し、同梱の設定 XML・PE 内の文字列を調査した。公開されている OpenRGB の USB 制御実装と照合し、対象 PC の HID 応答を採取した。

## 入力と再現方法

入力: `AsrPolychromeRGBSetup(v2.0.223).exe`（Inno Setup、ASRRGBLED v2.0.223、setup data 5.5.7）。

SHA-256: `fab99f692c3d012e190310800c050fbd106a297d3e639bb61f4299bdf6e52d68`。

`innoextract` で展開した。Windows のドライバー・インストーラー・ファームウェア更新プログラムは実行していない。ソースツリーおよび配布パッケージにはメーカーの EXE、DLL、画像、ファームウェアを含めない。

再確認するファイル:

- `app/Bin/AsrPolychromeRGB.exe`: SHA-256 `ef7ac8bfdea9dd34d7ac1b170bfcac57df0f1d466b73d11ff96052b355e23a5f`。
- `app/Themes/BW/theme_v1.xml`: SHA-256 `cafbd7af4aa5d9b3a24132036b7f1984b41fea97dc988b56d9a018116a37b146`。
- `app/Conf/AsrPolychromeRGB.xml`: SHA-256 `a4b34bb43b1d9118c8ed4d731471994c3c127cafa53347c78268ca17c10905da`。

## 添付データから分かったこと

EXE の ASCII 文字列に機種名 `B550M Steel Legend`（ファイルオフセット `0x6ce619`）と `HidMBChannelItemB550MSTL`（`0x6ce63c`）がある。テーマ XML の同名 Component は、この機種固有のチャンネル順を持つ。

| ID | Windows テーマが示す領域 | この PC の存在ビット |
|---:|---|---|
| 0 | RGB LED 1 / 12 V | 有効 |
| 1 | RGB LED 2 / 12 V | 有効 |
| 2 | ARGB 1 / 5 V | 有効 |
| 3 | ARGB 2 / 5 V | 有効 |
| 4 | PCB / 基板 | 無効 |
| 5 | I/O カバー | 有効 |
| 6 | PCH / チップセット | 有効 |
| 7 | オーディオ | 無効 |

**チャンネル 4 と 6 は汎用 OpenRGB の表示名と逆。** このアプリは添付データの機種固有名を使う。ヘッダーが有効でも、実際に LED ストリップが接続されているとは限らない。

EXE の `0x6e1de0` 付近には USB ID `0x26CE01A2` を指定し `00 10 00 00 01 ...` を渡す色設定コマンドの文字列があり、`0x6e1e48` 付近には `00 12 00` の保存コマンドがある。これは実機の USB ID および公開プロトコルと一致する。文字列の存在だけで全コマンドの動作を証明したものではなく、通信形式の根拠は公開実装と実機応答を併用している。

`ModeItemSel` のモード番号は 0=Off、1=Static、2=Breathing、3=Strobe、4=Cycling、5=Random、6=Music、7=Wave、8=Spring、9=Stack、10=Cram、11=Scan、12=Neon、13=Water、14=Rainbow、15=Rainbow2、16=GlowStream、17=LuminousTide。新しいモードの番号が全機種の USB コマンド値と同じとは断定できない。アプリは公開 USB 実装で裏付けられる 0〜14 のうち、音声処理が必要な 6 を除くモードだけを提供する。

## 公開実装との照合

[OpenRGB ASRockPolychromeUSBController](https://github.com/CalcProgrammer1/OpenRGB/tree/b7e34ee98f5acf1881de017174a0f380b052730c/Controllers/ASRockPolychromeUSBController) を参照した。確認した commit は `b7e34ee98f5acf1881de017174a0f380b052730c`、ライセンスは GPL-2.0-or-later。

hidraw の送信は 65 bytes。byte 0 は report ID 0、byte 1 がコマンド、byte 3 がチャンネルまたは設定番号。物理 HID の入出力レポートは 64 bytes。受信に送信側の report ID を追加しない。

| コマンド | 用途 | 読み書き |
|---|---|---|
| `0x14`, index 1 | 存在ビットマスク | 読み取り要求 |
| `0x14`, index 2 | チャンネルごとの LED 数 | 読み取り要求 |
| `0x14`, index 3 | R/G 順序ビットマスク | 読み取り要求 |
| `0x11`, index=zone | 現在の効果・色・速度 | 読み取り要求 |
| `0x10`, index=zone | 効果・色・速度を変更 | 通常の照明設定 |
| `0x12` | 電源断後も残す設定保存 | 明示的な保存操作 |

`0x10` の byte 4 は効果、5〜7 は色、8 は速度（255=遅い、0=速い）、9 は `0xff`。R/G 順序は取得したビットが 1 なら RGB、0 なら GRB。all-zone フラグを使わず、存在が確認できた領域に個別送信する。色の並びを変える `0x15`、LED 数の変更、ファームウェア更新、SMBus アクセスは実装対象外。

## 実機の読み取り結果

DMI: vendor `ASRock`、board `B550M Steel Legend`。USB `26ce:01a2`、product `LED Controller`。HID report descriptor:

```text
05010900a101150025ff190029ff954075088102190029ff9102c0
```

2026-11-15 の初回読み取り:

- 存在マスク: `0x6f` → チャンネル 0, 1, 2, 3, 5, 6。
- LED 数: `[1, 1, 80, 80, 5, 7, 8, 30]`。`0x1e`（30）は未対応を表す。存在マスクも併せて判定する。
- R/G 順序マスク: `0x1c`。この値は書き換えない。
- 応答長は 64 bytes。byte 0〜2 は `00 00 00`、byte 3 は要求した index。**コマンド値は echo されない。** 先頭 3 bytes は後述のとおり固定値ではない。
- 初回に読んだ 0〜5 は mode 0（消灯）、RGB 0、速度 0。無効な 4 の応答も採取されたが、アプリから無効領域を操作しない。

この照合は本基板の通常制御用であり、同じ VID/PID を持つ別の ASRock 製品をサポートする根拠ではない。

## 同期解除の追加解析と書き込み検証

初期状態では全領域同期フラグ（zone 応答の byte 10）が 1 だった。この状態から個別設定（送信 byte 10 = 0（hidraw の report ID を含む位置））へ移る最初の `0x10` は、同期解除だけを行い色設定を適用しない。2 回目の同じ `0x10` で mode・色・速度が反映された。

添付 `APROM_MB_210709_3F2E_6C.bin` （SHA-256 `56a9303be4b37861ae87ec10eb022ab846b9b2bdaa852667510f21b541793dba`）を ARM Thumb として静的に逆アセンブルすると、`0x2982`〜`0x29ac` に同期フラグの切り替えと早期 return の分岐がある。これは実機で走っているファームウェアの版を断定するものではないが、実際の応答と一致する。アプリは適用後に読み戻し、不一致の場合だけ同じ設定を 1 回再送し、再度照合する。通信エラーで無条件に再送したり、無限に再試行したりしない。

`0xa4` の初期化も調べたが、これでは上の挙動は解決しなかった。アプリはこのコマンドを使用しない。また、応答の byte 0〜2 は前の管理コマンドの値が残る領域で、`00 00 00`、`a6 00 00` などに変化する。成功マーカーまたは report ID として扱わない。送信の byte 0 は必ず 0 にして、新規パケットを組み立てる。write ACK の byte 3 にも直前の read の index が残るため、ACK の index は照合せず、設定を別途読み戻して確認する。

2026-11-15 の実機テストでは、I/O カバーを静的な低輝度色に変更し、mode・RGB・速度の読み戻し一致を確認した。その後元の設定へ戻し、存在する 6 領域すべての設定がテスト前と一致した。`0x12` の不揮発保存およびファームウェアの書き換えは実行していない。LED の見た目と電源断後の保持は、この通信検証だけでは確認できない。

完成したアプリの `Controller` でも I/O カバー（GRB 順）と ARGB 1（RGB 順）へ `181008`、速度 20% を適用し、mode=1、RGB=(24,16,8)、raw speed=204 の読み戻し一致を確認した。全 6 領域の消灯も成功した。終了時には開始前の mode・色・速度・同期フラグをすべて復元し、存在マスク・LED 数・R/G 順序も変更されていないことを確認した。
