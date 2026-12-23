# Steel Legend ライティング

ASRock **B550M Steel Legend** のマザーボード照明を NixOS/Linux から設定する、日本語の GTK4 / libadwaita アプリです。Windows 用 Polychrome RGB v2.0.223 の機種別設定データ、公開 USB プロトコル、実機の通信を照合しました。解析の根拠と実機固有の同期解除処理は [ANALYSIS.md](ANALYSIS.md) を参照してください。

## 起動と使い方

アプリ一覧の「Steel Legend ライティング」、または次のコマンドで起動します。

```bash
steel-legend-rgb
```

1. 「照明の場所」で対象を選びます。この PC では RGB LED 1/2（12 V）、ARGB 1/2（5 V）、I/O カバー、チップセットの 6 領域が有効です。「すべての照明」で同じ設定を一括適用できます。
2. 点灯パターン、色、明るさ、速度を選び「適用」を押します。色・明るさは固定色、呼吸、点滅で使えます。実機からの読み戻しが一致したときに成功を表示します。
3. 電源断後も設定を残す場合だけ「本体に保存」を押します。通常の適用と保存は別操作です。

起動・再読み込み・終了だけでは照明設定を書き換えません。「全部消灯」は存在する領域を消灯します。複数領域の現在設定が異なるときや未対応の効果が設定されているときは、その状態を表示し、新たな効果を選ぶまで適用を無効にします。

明るさは RGB 値を縮小する方法です。本体から元の色と明るさを分離して取得できないため、再読み込み後は実際の RGB 値を明るさ 100% として表示します。ヘッダーが有効でも LED ストリップが実際に接続されているとは限りません。

## コマンドライン

```bash
steel-legend-rgb-cli status --json
steel-legend-rgb-cli set --zone 5 --mode static --color 181008 --brightness 100 --speed 20
steel-legend-rgb-cli set --zone all --mode rainbow --speed 50
steel-legend-rgb-cli set --zone all --mode off
steel-legend-rgb-cli save
```

ゾーン番号は 0=RGB LED 1、1=RGB LED 2、2=ARGB 1、3=ARGB 2、4=基板、5=I/O カバー、6=チップセット、7=オーディオです。存在が確認できない領域への書き込みは拒否します。この PC の 4 と 7 は対象外です。

点灯パターン: `off`, `static`, `breathing`, `strobe`, `cycle`, `random`, `wave`, `spring`, `stack`, `cram`, `scan`, `neon`, `water`, `rainbow`。音楽同期、個々の LED の直接制御、LED 数・配線の R/G 順序の変更、ファームウェア更新は実装していません。

## NixOS への組み込み

パッケージは `pkgs/steel-legend-rgb-rs.nix`、導入先は `modules/packages.nix`（udev ルールは `modules/hardware.nix`）です。udev は VID `26ce` / PID `01a2` の hidraw だけに `uaccess` を付け、アクティブなローカルユーザーへアクセスを許可します。アプリ側も DMI のメーカー・機種、HID ID、レポート記述子を照合します。root で画面を起動したり、すべての hidraw のアクセス権を広げたりする必要はありません。

```bash
nix build --no-link --no-update-lock-file /etc/nixos#steel-legend-rgb-rs
```

システムへの反映は、このリポジトリの運用ルールに従ってユーザー承認後に行います。反映前は一般ユーザーから実機を開けず、画面にアクセス権のエラーが表示されます。

## 検証と制約

```bash
nix build --no-link --no-update-lock-file /etc/nixos#steel-legend-rgb-rs
steel-legend-rgb --demo
```

`--demo` は画面検証専用です。デモであることを表示し、実機へ接続も送信もしません。

同じコントローラーを OpenRGB や別の RGB ソフトと同時に操作しないでください。このアプリ同士はファイルロックで排他しますが、別のソフトが同じロックを尊重するとは限りません。通信切断や複数領域の適用途中の失敗はエラーとして表示し、再読み込みで実際の状態を確認できます。自動的なロールバックや永続保存は行いません。

この機種以外は受け付けません。見た目、接続された外部 LED、電源断後の保持を通信テストだけで保証するものではありません。

## ライセンス

アプリのコードは GPL-2.0-or-later。[COPYING](COPYING) を同梱しています。プロトコルの参照元は [OpenRGB の ASRock Polychrome USB 実装](https://github.com/CalcProgrammer1/OpenRGB/tree/b7e34ee98f5acf1881de017174a0f380b052730c/Controllers/ASRockPolychromeUSBController) です。メーカーの Windows バイナリ、画像、ファームウェアは配布物に含みません。
