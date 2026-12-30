# 独自パッケージの管理

独自レシピは `pkgs/`、アプリ本体は `apps/` や別リポジトリ、導入する場所は `modules/` と `desktop/` に置く。レシピを共通のパッケージセットで一度組み立て、システム導入と個別ビルドから同じものを参照する。

## 普段の更新

リポジトリのルートで実行する。

```bash
# 通信せずに一覧と更新方法を確認
./update.sh packages list

# 自動取得に対応した更新候補を並列確認。ファイルは変更しない
./update.sh packages check

# AI デスクトップ 3 本＋CLI 3 本だけを一括更新・ビルド確認（nixpkgs 全体は更新しない）
./update.sh ai
./update.sh ai --check

# 更新するものを選び、固定情報の更新と対象だけのビルドを実行
./update.sh packages update claude-desktop --build

# 差分を確認
git diff -- pkgs/sources.json
```

`update` は対象の指定が必須。`check claude-desktop` のように確認対象も絞れる。`--jobs 4` が既定で、1〜16 の範囲で変更できる。更新確認では小さな公式メタデータだけを取得し、配布バイナリはダウンロードしない。

`update` は必要な配布物を Nix store に取得してハッシュを検証する。選択した全件が成功してから `sources.json` を一度だけ置き換える。途中で通信・ハッシュ検証に失敗した場合はロックファイルを書き換えない。同じ固定情報であれば再取得・再書き込みを省略する。同時更新はリポジトリ単位のロックで防ぎ、取得中に他の操作がロック情報を編集した場合も上書きせず終了する。

バックアップは `$XDG_STATE_HOME/nixos-package-update/`（未設定なら `~/.local/state/nixos-package-update/`）以下へ保存し、更新時に実際のパスを表示する。ビルド失敗時も更新差分とバックアップを残すので、修正して再ビルドするか、表示されたバックアップを `pkgs/sources.json` へコピーして戻せる。

更新とビルドを分ける場合や、ローカルアプリを変更した場合は次を使う。

```bash
./update.sh packages update claude-desktop
./update.sh packages build claude-desktop
./update.sh packages build google-photos system-manager
```

個別ビルドは一度の `nix build --no-link --no-update-lock-file` に対象を渡す。直接 `nix build --no-link --no-update-lock-file .#claude-desktop` のようにも指定できる。既存の Nix キャッシュを再利用し、システム全体の構築は最終確認時に行う。

特定の公開済み安定版を選ぶ場合は `update claude-desktop --version 19.9903.1 --build` のように指定する。`--version` は1件専用。明示指定なしのダウングレードは拒否する。

## 最終確認とシステムへの反映

```bash
./update.sh packages validate
python3 -m unittest discover -s tests -p 'test_package_update.py' -v
nix flake check --no-build --no-update-lock-file
nix build --no-link --no-update-lock-file .#checks.x86_64-linux.package-maintenance
nix build --no-link --print-out-paths --no-update-lock-file \
  .#nixosConfigurations.nixos.config.system.build.toplevel

# システムへ反映する段階で実行
sudo nixos-rebuild switch --flake /etc/nixos#nixos --no-update-lock-file
```

`packages` 操作は NixOS の switch、Flatpak 同期、Git の stage/commit を実行しない。`./update.sh` または `./update.sh system` は従来どおり nixpkgs/HM・Flatpak を更新して全体ビルドする。パッケージ単体のビルド成功、システム全体のビルド成功、実行中アプリの動作確認はそれぞれ別に確認する。

`checks.x86_64-linux.package-maintenance` は更新ツールの fixture テスト、台帳の検証、Nix 側と更新ツール側のパッケージ一覧の照合、入口スクリプトの構文確認をまとめて行う。`nix flake check` の通常実行でもこのチェックがビルドされる。

## 更新方法の選び方

| 種別 | 対象・操作 |
|---|---|
| 公式配布物の定型更新 | `claude-desktop` / `chatgpt` / `antigravity-hub` / `claude-code` / `codex` / `antigravity-cli`。`./update.sh ai` または `packages check/update` で候補とハッシュを取得する |
| ローカルアプリ | `apps/` 等を編集して `packages build 名前`。外部の最新版探索は不要 |
| 別リポジトリの flake 入力 | 対象の入力を更新してパッケージをビルド |
| 組み合わせの検証が必要 | QtScrcpy、Strata、GNOME 拡張、GPU レイヤー等。`packages list` の注記と各レシピのガードに従う |

Music とシステム設定の Rust 実装は `apps/` 以下で管理する。外部 flake 入力の URL がタグを指定している場合は、そのタグも更新する必要がある（`openlogi`・`claude-code`・`tiling-assistant`・`cliamp` は nixpkgs 標準版へ移行済み）。

QtScrcpy の本体・Core・server の版、Strata のサーバー・推論エンジン (アプリと Control は廃止)、DING の GTK3 フォーク固定、GNOME 拡張の `shell-version` チェックは維持する。配布ファイルのハッシュが一致することだけでは、これらの互換性確認にはならない。

## パッケージの追加

1. `pkgs/名前.nix` に、通常の `pkgs.callPackage` で呼べる derivation を追加する。直下の通常ファイル `*.nix` を自動発見するので、パッケージ一覧への追記は不要。
2. 導入元では `pkgs.localPackages.名前` を参照する。独自パッケージ同士の依存は `localPackages` 引数または `pkgs.localPackages` から参照する。
3. `pkgs/update-config.json` の `packages` に更新方法を登録する。未登録のレシピもビルド一覧には現れるが、更新方法は要レビューとして扱う。
4. `./update.sh packages validate` と対象ビルドを行う。

新規ファイルを Git 管理の flake から使うには Git への登録が必要。作業途中なら対象だけを `git add --intent-to-add -- pkgs/名前.nix` で可視化できる。アプリ本体やサポートファイルも同様に登録する。

ローカルパッケージの登録例:

```json
"my-tool": {
  "kind": "local",
  "note": "apps/my-tool を編集し、対象をビルドする。"
}
```

定型更新を追加する場合は、`kind: release` と対応する adapter の設定を `update-config.json` に、初期の `version/url/hash` を `sources.json` に登録する。レシピは次のように読む。

```nix
{ stdenvNoCC, fetchurl }:
let
  source = (builtins.fromJSON (builtins.readFile ./sources.json)).my-tool;
in
stdenvNoCC.mkDerivation {
  pname = "my-tool";
  inherit (source) version;
  src = fetchurl { inherit (source) url hash; };
  # 必要な installPhase 等を定義する
}
```

既存 adapter は `github-release`、`apt`、`chatgpt-apt`、`claude-code`、`antigravity`、`antigravity-hub`、`antigravity-cli`、`android-cli`。GitHub は安定版タグと正確な asset 名、APT は Package と Architecture を照合する（`chatgpt-apt` は `.gz` パッケージ一覧と `codex-primary-runtime` も取得）。新しい配布方式には adapter と異常系の fixture テストを追加する。Nix 式の正規表現による書き換えは行わない。

`claude-code` の `checksum` は **圧縮された `claude.zst` 自体の SHA256**。上流 manifest にある展開後のバイナリの値とは異なる。ツールが `hash` と `checksum` の一致も検証する。

## 構成上の注意

共通の GTK ガラス表現は `apps/common/glass.py` を編集する。各アプリ内の `glass.py` はローカル実行用のリンクで、Nix のビルドではレシピの `postUnpack` が共通ファイルを展開先へ配置する。アプリ側へ同じ実装をコピーして保守しない。

- `default.nix` がレシピを自動発見し、`overlay.nix` が `pkgs.localPackages` を公開する。上流の `qtscrcpy` と名前が重なっても依存を取り違えないよう、独自属性を `callPackage` のスコープ全体へ展開しない。
- builder/overlay のように通常パッケージでないファイルは `update-config.json` の `excludedRecipes` に理由を登録する。補助コードは `pkgs/lib/` や各 support ディレクトリに置く。
- GNOME 拡張は `pkgs/lib/extensions.nix` が private GNOME runtime を渡して `pkgs.ringoExtensions` を構築する。`desktop/ringo/ui/extensions.nix` と flake の個別ビルドはこの導入用の派生を共有する。
- Settings/Spotlight 等がスキーマを参照する通常側の拡張は `pkgs.localPackages` に残す。これを導入用の private runtime へ一括置換しない。
- flake の `packages.x86_64-linux` はホストの最終 `pkgs` を再利用する。この構成は x86_64-linux の当該ホスト用で、別環境でも私有のローカル Git 入力が必要。
