# RNIX — Rust 製 Nix / NixOS ビルドシステム

## 概要

**RNIX**（`nix (RNIX) 2.28.0-rnix`）は、C++ 製 Nix / NixOS ビルドシステムを **100% 互換** を目標に Rust で全面再実装したプロジェクトです。  
Rust 製 Nix 実装である **Snix**（commit `995d39be5d902a49b74d8cf3cbac4354df4c516e`）をベースとし、上流 Snix で不足・未実装だった以下の要素を体系的に補完・修正しています。

- **評価器の完全互換化**: RFC 148 パイプ演算子（`|>` / `<|`）、`rec { __overrides = ...; }`、Nix 2.x 組み込み関数群、`builtins.nixPath`、`scopedImport`、`fromTOML` 日時対応、循環表示 `«repeated»` 等を網羅。
- **Nix Flakes v7 エンジン & `flake check` / `lock` / `update` 互換**: `flake.lock` v7 読み書き、推移的 `follows`、Flake レジストリ、`--override-input` / `--update-input` / `--recreate-lock-file`、installable（`flake#attr^outputs`）、Git（`safe.directory=*` 対応）・署名付きバイナリキャッシュフェッチャ、`nix flake check` 全スキーマ検証（`--no-build` / `--keep-going` / `--all-systems`・ワーカー分離・`rnix-flake-check-v1` eval-cache）、および `nix flake lock` / `update` の C++ Nix 形式差分出力（`Added` / `Updated` / `Removed input`）をネイティブ実装。
- **Linux サンドボックスビルダー & 動的コア割り当てスケジューラ**: `bubblewrap`（0.9+ / 非特権コンテナ対応・FUSE 不要）による実ビルド、ゼロコピー `ro-bind` 入力、動的 `NIX_BUILD_CORES` スケーリング、CPM 優先度スケジューラ、`timeout` 強制終了、FOD ハッシュ検証、`outputChecks`、`passAsFile`、`--check` 決定性検証、組み込みビルダー（`builtin:fetchurl`, `builtin:unpack-channel`, `builtin:buildenv`）を搭載。ビルド・置換・ハッシュ・DB クエリでは省メモリかつ高速に動作します（一方、単一プロセスでの NixOS フル評価 Peak RSS は現状 `5.55 GiB` で、今後の重点改善対象です）。
- **C++ Nix 1:1 互換ローカルストア & SQLite DB**: `/nix/var/nix/db/db.sqlite`（スキーマ v10）、フル `nix.conf` パーサ、プロファイル世代管理・ロールバック、ハードリンク最適化、マーク＆スイープ GC、NAR 整合性検証、オフライン DB 操作（`--load-db` / `--dump-db` / `--register-validity`）、マルチフレーム Zstd NAR 展開に対応。
- **Nix Daemon プロトコル 1.37**: Unix ドメインソケットおよび `--stdio` 待受、`DAEMON_MAX_WIRE_BUF_SIZE = 64 MiB`、`Realisation` `built_outputs` ワイヤー互換（C++ Nix 2.35+ 相互運用）、クライアント切断時のビルド自動キャンセルを実装。
- **C++ Nix ハッシュ完全互換 & 自動差分テスト**: 参照集合の `BTreeSet` ソート＋`:self` 分離、`0o100` 単一 NAR シリアライザ統一、論理 `store_dir` 全面貫通、CA / Impure / Deferred / `text` / `git` 出力を実装し、C++ Nix `2.31.2` 対照の 14 項目差分テスト（`rnix_cpp_hash_diff`）で一致を検証済み。
- **15 種のドロップイン CLI + `nixos-rebuild`**: `mimalloc` グローバルアロケータ搭載の単一マルチコールバイナリ `rnix` から `nix`, `nix-build`, `nix-instantiate`, `nix-store`, `nix-daemon`, `nixos-rebuild`, `nixos-option`, `nixos-version` 等をそのまま置換利用可能。
- **C++ Nix 準拠エラーコード & OS 言語別診断出力**: 終了コード `1` / `100` / `101` / `102` / `104` / `--keep-going` ビット論理和 `100..=111` / `store verify` ビットマスク `1..=7` を再現しつつ、OS 言語設定に応じて日本語／英語でエラー内容と具体的な改善方法を自動出力。
- **C++ Nix 2.35.6+1 実測比較と出力不変の最適化**: 出力ハッシュ・`.drvPath`・言語セマンティクスを変えずにアルゴリズム改善・AVX2 SIMD・Curve25519 バッチ署名検証・CPM スケジューリング・SQLite CTE・Crane + `mold` + ThinLTO を適用。同一実機 21 項目（出力比較対象 **20/20 一致**）の比較では、CLI 起動（**4.16x〜5.33x**）・`replaceStrings`（**4.51x**）・ハッシュ計算（**1.47x〜1.53x**）・SQLite クロージャ検索（**2.05x〜3.85x**）・並列サンドボックスビルド（**2.29x**）・署名付き Zstd キャッシュ置換（**1.11x**・RSS **-53%**）・unwrapped クロージャ（**-38.2%**）で C++ Nix を上回る一方、大規模 Nixpkgs/NixOS 評価の速度・Peak RSS・`flake metadata`・`dump-path` には改善の余地があります（詳細は「[C++ Nix との実測ベンチマーク比較・性能特性と最適化設計](#c-nix-との実測ベンチマーク比較性能特性と最適化設計)」を参照）。

---

## アーキテクチャ構成

| レイヤー | クレート | 主な機能・互換性強化点 |
| :--- | :--- | :--- |
| **Nix 評価器** | `snix/eval` | 厳格／遅延評価、RFC 148 パイプ演算子（`\|>`, `<\|`）、`rec { __overrides = ...; }`、`builtins.nixPath`、`scopedImport`、`fromTOML` 日時対応、遅延 `replaceStrings`（Aho-Corasick `LeftmostFirst`）・`builtins.sort`（自然ラン安定マージソート `O(n log n)` / 既ソート `O(n)`）・`GenericClosureKeys`（`FxHashSet`＋64 要素ソートチャンク）、`Arc<NixContext>` `O(1)` 共有、永続差分 `AttrsRep::Overlay`＋`OnceCell` `sorted_keys`、`ImportCache.canon_cache`、循環参照 `«repeated»`、Nix 2.x 組み込み関数（`convertHash`, `warn`, `traceVerbose`, `break`, `findFile`, `addDrvOutputDependencies`, `outputOf`, `nixVersion = "2.28.0-rnix"`）、Flake 用ライブ VM コンパイル（`VMRequest::CompileExpr`） |
| **フェッチャ & Flakes v7** | `snix/glue`, `snix/build-glue` | Flakes v7 エンジン（`flake.lock` v7、`follows` 解決、レジストリ、`flake#attr^outputs`、`--recreate-lock-file`）、C++ Nix 形式のロック差分表示（`Added`/`Updated`/`Removed input`）・欠落 `flake.lock` 誤エラー抑止、Git `safe.directory=*` 対応、`builtins.{fetchGit, fetchMercurial, parseFlakeRef, flakeRefToString, fetchTree, fetchClosure, getFlake}`、`/__corepkgs__/*.nix` 仮想ファイル、スライディングウィンドウ `FuturesUnordered`（最大 64 並列 `.narinfo`・並列フォールバックプローブ）、Curve25519 マルチスカラー `VerifyingKey::verify_batch`、Kahn 位相順パイプライン展開＆即時コミット（最大 12 並列 NAR DL・`tokio::sync::watch` 重複 DL 排除）、マルチフレーム Zstd NAR 展開、1 パス `SingleFileNarHasher`、コンポーネント走査型シンボリックリンク解決 |
| **ビルドスケジューラ & サンドボックス** | `snix/build`, `snix/build-glue` | `LocalBwrapBuildService`（`bwrap 0.9+` / 非特権コンテナ対応・FUSE 不要・`Mount::ReadOnlyInput.symlink_target` 再利用＆バッファ付き `bwrap.args`）、ゼロコピー `ro-bind` 入力（`direct_local_outputs` / `direct_store_dir`）＆同一マウント `.rnix-builds` 配置（`EXDEV` 回避）、動的 `NIX_BUILD_CORES` スケーリング（`compute_dynamic_build_cores`）、CPM 優先度付きキャンセル安全 `PrioritySemaphore`＆`realize_derivations_batch`、並行安全・完全 BFS インデックス付き `ClosureCache`（上限 16,384）、64 並列 `query_missing`、`timeout` 強制終了、FOD flat/recursive ハッシュ検証（MD5/SHA1/SHA256/SHA512）、`outputChecks`（`allowedReferences`, `disallowedReferences`, `allowedRequisites`, `disallowedRequisites`, `maxSize`, `maxClosureSize`）、`passAsFile`、`impureEnvVars`、`--check` 決定性検証、クライアント切断時キャンセル、ネイティブ組み込みビルダー（`builtin:fetchurl`, `builtin:unpack-channel`, `builtin:buildenv`） |
| **ローカルストア・NAR・参照スキャン** | `snix/local-store`, `snix/store`, `snix/castore` | C++ Nix スキーマ v10 互換 `db.sqlite`（`ValidPaths`, `Refs`, `DerivationOutputs`, `Realisations`、`WITH RECURSIVE` CTE クロージャクエリ 500 件チャンク分割、`write_derivations_batch` / `register_valid_paths_with_outputs_batch`）、オフライン DB 登録・出力（`--load-db` / `--dump-db` / `--register-validity`）、マルチフレーム Zstd NAR 展開、LRU キャッシュ（`node_cache` 256 / `meta_cache` 32,768）、AVX2 `vpshufb` 32B スキップ＋末尾 `u64` ハッシュ照合 `NixBase32Matcher`（`all_matched()` 早期終了）、ゼロコピー `ScanState`＋`canonicalize_in_place`（`MovePreCanonicalized`）、128 KiB パイプライン NAR 展開＋1 ワーカー非同期 refscan、フル `nix.conf` パーサ、プロファイル世代管理、ハードリンク最適化（`optimise`）、GC、NAR 整合性検証 |
| **Nix Daemon (Protocol 1.37)** | `snix/nix-compat`, `snix/nix-daemon` | プロトコル 1.37 全主要操作（`BuildPaths`, `BuildPathsWithResults`, `BuildDerivation`, `QueryMissing`, `QueryDerivationOutputMap`, `AddToStore`, `AddTextToStore`, `CollectGarbage`, `OptimiseStore`, `VerifyStore`, `AddSignatures`, `AddPermRoot`, `RegisterDrvOutput`, `QueryRealisation` 等）、`DAEMON_MAX_WIRE_BUF_SIZE = 64 MiB`、`Realisation` `built_outputs` ワイヤー互換（C++ Nix 2.35+ 相互運用）、クリーンな `NixError` メッセージ返却、Curve25519 バッチ `verify_batch`、1 パス `DerivationBuilder::build_with_hdm`＆ストリーミング `calculate_derivation_path`、`AddTextToStore` インメモリ NAR ハッシュ、`BuildPathsWithResults` CPM 優先度事前計算、Unix ソケット & `--stdio` 待受、クライアント切断時のビルド自動キャンセル、上流 `NarHash`/`Outputs` ワイヤー形式修正 |
| **マルチコール CLI & NixOS** | `snix/cli/rnix` (`rnix`) | `mimalloc` グローバルアロケータ、`argv[0]` 自動振り分け＋15 コマンド統合バイナリ（`nix key` 含む）、C++ Nix 準拠終了コード＆OS 言語別診断モジュール `diagnostics.rs`（日本語／英語、全 Snix 評価コード `E001`〜`E042`/`E997`〜`E999`・ビルド `100`/`101`/`102`/`104`・`--keep-going` ビット論理和 `100..=111`・`store verify` ビットマスク `1`〜`7` 対応）、`nix flake check` 分離ワーカー `__flake-check-worker`（6 GiB ソフト RSS リサイクル・`MemAvailable >= 44 GiB` 条件付き並列チェック・`rnix-flake-check-v1` eval-cache）、`DaemonPathInfoService` LRU キャッシュ（`meta_cache` 4,096 / `cache` 64）、`nix build` / `flake check` / `nix-build` / `nix-store -r` 一括バッチリアライズ、`[profile.release]` ThinLTO + `codegen-units = 16` + `strip = "symbols"` |

---

## 対応 CLI・サブコマンド一覧

### マルチコールアプレット（全 15 種）

単一バイナリ `rnix` は `argv[0]` のコマンド名で自動振り分けされるほか、`rnix <applet> [ARGS...]` でも直接起動できます（`rnix install-symlinks <bindir>` で一括配置可能、`rnix --version` は `nix (RNIX) 2.28.0-rnix` を出力）。

`nix` / `nix-build` / `nix-instantiate` / `nix-store` / `nix-hash` / `nix-env` / `nix-shell` / `nix-prefetch-url` / `nix-copy-closure` / `nix-collect-garbage` / `nix-channel` / `nix-daemon` / `nixos-rebuild` / `nixos-option` / `nixos-version`

### モダン `nix` サブコマンド

| サブコマンド | 対応操作・備考 |
| :--- | :--- |
| `eval` | Nix 式・Flake installable の評価（`--json` / `--raw` / `--apply` 等） |
| `build` | Derivation ビルド・バイナリキャッシュ置換・バッチリアライズ |
| `derivation` | `show` / `add` |
| `path-info` | ストアパス情報照会 |
| `hash` | 暗号ハッシュ計算・形式変換 |
| `key` | `generate-secret` / `convert-secret-to-public`（署名鍵生成・公開鍵変換） |
| `store` | `ping` / `info`（ローカル `file://` バイナリキャッシュ対応）、`add-file`、`add-path`、`add`、`dump-path`、`cat`、`ls`、`gc`、`delete`、`optimise`（`optimize`）、`verify`、`sign`、`prefetch-file` |
| `flake` | `metadata`、`show`、`lock`（`--recreate-lock-file` 対応）、`update`（C++ Nix 形式差分出力）、`check`（`--no-build` / `--keep-going` / `--all-systems`）、`init`、`new` |
| `copy` | ストア／バイナリキャッシュ（`file://` 含む）間のクロージャ転送 |
| `develop` | Derivation ビルド環境でのシェル起動 |
| `shell` | 指定パッケージを `PATH` に追加したシェル起動 |
| `run` | Nix アプリケーションの実行（子プロセス終了コード透過） |
| `profile` | `list`、`install`、`remove`、`history`、`rollback`、`wipe-history` |
| `repl` | 対話的 Nix 式評価器 |
| `daemon` | Nix Daemon 起動（Unix ドメインソケット / `--stdio`） |
| `show-config` / `config show` | マージ済み `nix.conf` 設定の表示 |

### クラシック CLI & NixOS ツール

- **`nix-store`**: `-r` / `--realise`、`-q` / `--query`（`--outputs`, `--requisites`/`-R`, `--references`, `--referrers`, `--referrers-closure`, `--deriver`/`-d`, `--valid-derivers`, `--hash`, `--size`, `--roots`, `--tree`, `--graph`, `--binding`, `--print-live`, `--print-dead`, `--print-roots`）、`--add`、`--add-fixed`、`--dump`、`--restore`、`--load-db`、`--dump-db`、`--register-validity`、`--gc`、`--delete`、`--optimise`（`--optimize`）、`--verify`、`--generate-binary-cache-key`、`--sign-path`、`--print-env`、`--read-log`（`-l`）。
- **その他 `nix-*`**: `nix-instantiate`、`nix-build`、`nix-hash`、`nix-env`、`nix-shell`、`nix-prefetch-url`、`nix-copy-closure`、`nix-collect-garbage`、`nix-channel`、`nix-daemon`。
- **NixOS ツール**: `nixos-rebuild`（`build` / `switch` / `test` / `boot` / `list-generations` / `--rollback` 等）、`nixos-option`、`nixos-version`。

---

## C++ Nix 準拠エラーコード & OS 言語別診断出力

CLI エラー時の終了コードと診断メッセージ生成は [`snix/cli/rnix/src/diagnostics.rs`](snix/cli/rnix/src/diagnostics.rs) に集約されています。

### 終了コード一覧（C++ Nix 準拠）

| 終了コード | 種別・意味 | 補足情報 |
| :--- | :--- | :--- |
| `0` | 正常終了 | `BrokenPipe` 発生時も正常終了扱い |
| `1` | 一般エラー | 評価・構文・CLI 引数・Flake・ストア・ネットワーク・Daemon・I/O 等。評価エラー時は Snix 評価コード（`[E001]`〜`[E042]` / `[E997]`〜`[E999]`）を併記 |
| `100` | 一般ビルド失敗 | ビルダー非 0 終了、出力欠落、`outputChecks` 違反等。ビルダー終了コードとビルドログ末尾 10 行を表示 |
| `101` | ビルドタイムアウト | `timeout` 設定値超過による強制終了 |
| `102` | ハッシュ不一致 | FOD / CA 出力の `outputHash` 不一致（期待値・実測値を抽出表示） |
| `104` | 非決定性検出 | `--check` 再ビルドで異なるハッシュを生成 |
| `100..=111` | 複合ビルド失敗 | `--keep-going` 時に複数種別のビルド失敗が発生した場合、ベース `96`（`0b1100000`）上のビット論理和で合成（例: `101 \| 102 = 103`, `100 \| 104 = 108`） |
| `1..=7` | ストア検証エラー | `nix store verify` / `nix-store --verify` のビットマスク（`1`: 破損・欠落、`2`: 未信頼、`4`: その他） |
| 透過 | サブプロセス終了コード | `nix run` / `nix shell` / `nix develop` / `nixos-rebuild` 等で起動した外部コマンドの終了コードをそのまま返却 |

### OS 言語自動判定と出力仕様

- **言語判定の優先順**: `LC_ALL` > `LC_MESSAGES` > `LANG` の順で評価します。これらの POSIX 値が `C` / `POSIX` / `C.*` の場合は英語出力に固定します。それ以外の場合は `LANGUAGE` のコロン区切り優先リストを考慮します。環境変数がすべて未設定の場合は、`$XDG_CONFIG_HOME/environment.d/90-ringo-locale.conf` → `$HOME/.config/environment.d/90-ringo-locale.conf` → `/etc/locale.conf` の順にフォールバックします（日本語 `ja` / `ja_*` 以外は英語）。
- **出力フォーマット**: C++ Nix 互換の一次エラー原文を保持しつつ（`error: error[...]` の二重接頭辞を抑止）、空行の後に `エラーコード` / `Error code`・`内容` / `Details`・番号付き `改善方法` / `How to fix` を追記します。
- **カラー制御 & Daemon**: 標準エラー出力が TTY かつ `NO_COLOR` 未設定の場合のみ ANSI カラーを付与します。`nix-daemon` 側でも余分な装飾のないクリーンな `NixError` メッセージを返却します。

### 出力例（`nix eval --expr '({ a = 1; }).b'`、終了コード `1`）

**日本語（`LANG=ja_JP.UTF-8`）**
```text
note: while evaluating this Nix code
 --> [code]:1:1
  |
1 | / (
2 | | ({ a = 1; }).b
3 | | )
  | |_^
note: while evaluating this as native code (force)
 --> [code]:2:1
  |
2 | ({ a = 1; }).b
  | ^^^^^^^^^^^^^^
error[E005]: attribute with name 'b' could not be found in the set
 --> [code]:2:14
  |
2 | ({ a = 1; }).b
  |              ^

エラーコード: 1 [E005] (C++ Nix 準拠: 属性未検出)
内容: 対象の属性セットに属性 'b' が存在しません。
改善方法:
  1. 属性名のスペルミスや大文字・小文字の違いを確認してください。
  2. Flake やパッケージ出力の一覧を確認するには `nix flake show` または `nix eval --apply builtins.attrNames <対象>` を実行してください。
  3. 省略可能な属性を参照する場合は `set.attr or default` のようにフォールバック値を指定してください。
```

**英語（`LC_ALL=C`）**
```text
note: while evaluating this Nix code
 --> [code]:1:1
  |
1 | / (
2 | | ({ a = 1; }).b
3 | | )
  | |_^
note: while evaluating this as native code (force)
 --> [code]:2:1
  |
2 | ({ a = 1; }).b
  | ^^^^^^^^^^^^^^
error[E005]: attribute with name 'b' could not be found in the set
 --> [code]:2:14
  |
2 | ({ a = 1; }).b
  |              ^

Error code: 1 [E005] (C++ Nix compatible: Attribute not found)
Details: Could not find attribute 'b' in the attribute set.
How to fix:
  1. Check for typos or capitalization mismatches in the attribute name.
  2. Inspect available attributes with `nix flake show` or `nix eval --apply builtins.attrNames <target>`.
  3. Use `set.attr or default` when accessing optional attributes.
```

---

## ビルド・インストール方法 & 設定

### 動作要件（Linux）

- **ビルド依存**: Rust ツールチェーン（`rustc` / `cargo` >= `1.95.0`）、`protoc`（Protocol Buffers コンパイラ）、`cmake`、`pkg-config`、`aws-lc`、`sqlite`（`libsqlite3`）、`zstd`、`xz`、`zlib`（任意: 高速リンク用 `mold`）  
  ※ `rnix-cli` は `snix-store` を `default-features = false` で組み込むため、FUSE（`libfuse3`）は不要です。
- **実行時依存**: `bubblewrap`（`bwrap` 0.9+）、`busybox`（または `busybox-sandbox-shell` / `/bin/sh`）、`coreutils`、`git`。

### `rnix` バイナリのビルド

```bash
cd snix
cargo build --release -p rnix-cli
```

### ドロップイン・シンボリックリンクの一括配置

全 15 コマンド（`nix`, `nix-build`, `nix-instantiate`, `nix-store`, `nix-daemon`, `nixos-rebuild` 等）のシンボリックリンクを `PATH` 上のディレクトリへ作成します。

```bash
./snix/target/release/rnix install-symlinks /usr/local/bin
```

### Nix / NixOS パッケージング

`pkgs/rnix.nix` では `rnix-unwrapped` と薄い `stdenvNoCC` ラッパー（`rnix`）を分離し、ラッパーや systemd ユニット変更時の Rust 再コンパイルを回避しています。

- `makeWrapper --inherit-argv0` で `bubblewrap` / `busybox-sandbox-shell` / `coreutils` / `git` を `PATH` に通し、`SNIX_BUILD_SANDBOX_SHELL`・`SSL_CERT_FILE`・`NIX_SSL_CERT_FILE` の既定値を設定（スリムインストーラ ISO 向けの `gitMinimal` 差し替え対応）。実測フットプリントは `rnix-unwrapped` 単体 ELF **49.94 MiB** / クロージャ **109.26 MiB**、標準ラッパー同梱クロージャ **443.10 MiB**、`makeWrapper` の起動オーバーヘッドは `nix --version` で約 **0.94 ms**（wrapped `4.29 ms` vs unwrapped `3.35 ms`）です。
- ビルドバックエンドは `fastCrane.craneLib`（`vendorCargoDeps` + `buildDepsOnly` + `buildPackage` + `cargoTest` + `mold` + ThinLTO）を優先し、未提供時は `rustPlatform.buildRustPackage` へフォールバック。
- `nix-daemon.service`、`nix-daemon.socket`、および `tmpfiles.d` 設定をパッケージに同梱。

### 設定ファイル（`nix.conf`）と主な環境変数

設定は `$NIX_CONF_DIR/nix.conf`（既定 `/etc/nix/nix.conf`）→ `$NIX_USER_CONF_FILES`（または `~/.config/nix/nix.conf`）→ `NIX_CONFIG` → CLI `--option` の順で読み込まれ、`include` / `!include` および `extra-*` 追記セマンティクスに対応しています。

| カテゴリ | 主な `nix.conf` オプション |
| :--- | :--- |
| **ストア・プラットフォーム** | `store`, `store-dir`, `system`, `extra-platforms`, `system-features`, `extra-system-features`, `auto-optimise-store`, `experimental-features`, `extra-experimental-features` |
| **バイナリキャッシュ・署名** | `substituters`, `extra-substituters`, `trusted-substituters`, `extra-trusted-substituters`, `trusted-public-keys`, `extra-trusted-public-keys`, `require-sigs`, `secret-key-files`, `narinfo-cache-negative-ttl`, `connect-timeout`, `fallback` |
| **ビルド・サンドボックス** | `sandbox`, `sandbox-fallback`, `sandbox-paths`, `extra-sandbox-paths`, `max-jobs`（`auto` 対応）, `cores`, `timeout`, `max-silent-time`, `keep-failed`, `keep-outputs`, `keep-derivations`, `builders`, `builders-use-substitutes`, `post-build-hook`, `impure-env` |
| **権限** | `trusted-users`, `extra-trusted-users`, `allowed-users` |

主な環境変数: `NIX_STORE_DIR`、`NIX_STATE_DIR`、`NIX_LOG_DIR`、`NIX_CONF_DIR`、`NIX_USER_CONF_FILES`、`NIX_CONFIG`、`NIX_REMOTE`、`NIX_PATH`、`SNIX_BUILD_SANDBOX_SHELL`、`LC_ALL` / `LC_MESSAGES` / `LANG` / `LANGUAGE`、`NO_COLOR`。

---

## 使用例

```bash
# Nix Flakes のロック・更新・検証・検査・評価・ビルド・実行
nix flake lock
nix flake update
nix flake lock --recreate-lock-file
nix flake check --no-build --keep-going
nix flake metadata --json
nix flake show --json
nix eval .#greeting --raw
nix build .#default --print-out-paths
nix run .#default

# クラシック CLI & オフラインストア DB 操作
nix-instantiate default.nix
nix-build default.nix -A myPkg
nix-store -q --requisites ./result
nix-store --dump-db > registration.db
nix-store --load-db < registration.db
nix-store --verify --check-contents

# バイナリキャッシュ鍵生成・署名・コピー・疎通確認
nix key generate-secret --key-name my-cache-1 > cache.sec
nix key convert-secret-to-public < cache.sec > cache.pub
nix-store --generate-binary-cache-key my-cache-1 cache.sec cache.pub
nix store sign -k cache.sec /nix/store/...
nix copy --to file:///tmp/my-cache /nix/store/...
nix store ping --store file:///tmp/my-cache

# NixOS システム再構築・世代管理・ロールバック
nixos-rebuild build --flake /etc/nixos#my-host
nixos-rebuild switch --flake /etc/nixos#my-host --install-bootloader
nixos-rebuild list-generations --json
nixos-rebuild switch --rollback
nixos-option system.stateVersion
nixos-version

# Nix Daemon (プロトコル 1.37) 起動
nix-daemon --listen /nix/var/nix/daemon-socket/socket
nix-daemon --stdio

# OS 言語別のエラー診断出力切り替え
LANG=ja_JP.UTF-8 nix eval --expr '({ a = 1; }).b'
LC_ALL=C nix eval --expr '({ a = 1; }).b'
```

---

## C++ Nix ハッシュ互換・不変条件と差分テスト

C++ Nix（`2.28.0` 基準、自動差分テストは実バイナリ `2.31.2` 対照）とストアパス・`.drvPath`・出力ハッシュを一致させるため、以下の 4 つの不変条件および互換修正を組み込んでいます。これに加え、2026-12-30 の C++ Nix `2.35.6+1` 対照ベンチマークにおいても、出力比較対象の **20 項目すべて**（`nixpkgs` 複数パッケージ、NixOS フル構成 `toplevel.drvPath`、`nix hash path`、`nix store dump-path`、実 DB クロージャ、32 Derivation 並列 DAG ビルド、署名付き Zstd キャッシュ置換）で出力完全一致を確認しています。

### 中核不変条件（4 点）

1. **参照集合の型レベルソート＆重複排除と `:self` 分離**: `build_text_path_from_content_digest_in` / `build_ca_path_in` で `BTreeSet<StorePathRef>` を強制して順序・一意性を保証し、`verify_ca_path_in` で自己参照 `:self` を分離検証、`NixHash::Ord` を nixbase32 順（末尾バイト比較）へ統一しています。
2. **単一 `0o100` 実行ビット判定と統一 NAR 走査**: `S_IXUSR` (`0o100`) 判定と統一 NAR シリアライザ／ハッシャ（`snix_store::nar::{write_fs_to_nar, compute_fs_hash, git_hash_path}`）へ一本化し、CLI / ローカルストア / 評価器間の重複走査を廃止しています。
3. **論理 `store_dir` の全面貫通**: 定数 `STORE_DIR` へのハードコードを排し、[`snix/nix-compat/src/store_path/mod.rs`](snix/nix-compat/src/store_path/mod.rs) の `normalize_store_dir` / `current_store_dir` / `set_global_store_dir` / `with_store_dir_guard` / `*_in` 系 API を通じて `NIX_STORE_DIR`・`store-dir`・`--store local?root=...&store=...` を全パス計算・ATerm・`builtins.storeDir` へ伝播させます。
4. **C++ Nix 実バイナリ対照の自動差分テスト**: [`snix/cli/rnix/tests/rnix_cpp_hash_diff.rs`](snix/cli/rnix/tests/rnix_cpp_hash_diff.rs) にて、境界条件（複数参照 `toFile`、実行可能単一ファイル、ルート symlink、`DrvDeep`、空 `outputHash`、特殊文字キー、CA/Impure/Deferred/`text`/`git`、文字列 `outputs`、`--truncate`、`prefetch-file`、カスタム `storeDir`、構造化属性 JSON、dirty Git ツリー、tar ハードリンク、`toJSON`/`toXML` 浮動小数点等）に対する出力ハッシュを C++ Nix と自動照合します。

### 主な対応項目

- **組み込み関数・評価シリアライズ (`snix/eval`, `snix/glue`)**: `toFile` 参照ソート、`path`/`filterSource` の単一実行ファイル `0o100` 維持・ルート symlink 解決（`canonicalize`）・`recursive`/`sha256` 強制評価、`appendContext` の未コンテキスト文字列対応・キー非引用展開、`hashString` のコンテキスト付き文字列許容、`convertHash` の `"base32"` エイリアス・大文字 hex 許容・厳格 `--from` 検証、`toJSON`（`NlohmannCompactFormatter`）および `toXML`（`%.6g`）の浮動小数点表現整合。
- **Derivation・ATerm (`snix/nix-compat`, `snix/glue`)**: `derivationStrict` の `DrvDeep` 推移的クロージャ展開、`outputHash = ""` の FOD 扱い、`__ignoreNulls`、複数出力 FOD の `||` 検証、Floating CA / Impure / Deferred / `text` / `git` 出力と `downstream_placeholder`、文字列 `outputs` 分割、`__json` の `to_nix_json_string` 化、ATerm `write_system` 非エスケープ・`write_environment` キーエスケープ。
- **CLI・Fetcher・Daemon (`snix/build-glue`, `snix/nix-daemon`, `snix/cli/rnix`)**: `nix-hash --truncate` の `compress_hash::<20>` 統一（`sri` 含む）、`nix-prefetch-url` / `prefetch-file` の Flat ハッシュ既定（`--executable` / `--type` / `--unpack` 反映）、`nix derivation add` のトップレベル `"name"` 優先と `"structuredAttrs"` 正規化、`add-file` 用 `DiskExtraHash::Flat` と FOD 用 `FlatFod` 分離、`fetchTree { type = "file"; narHash }` の `CAHash::Nar` 検証、dirty Git ツリーの `ls-files -z` 生バイト走査（submodules / `exportIgnore` 含む）、`Fetch::Executable` の `nar_size` 修正、tar アーカイブのハードリンク（`EntryType::Link`）と複数トップレベル／単一非ディレクトリ入力対応、`nix-daemon` の全アルゴリズム・`Text`/`Git`・`:self`・参照事前ソート対応および `DaemonClient::ingest_nar_from_path`（`Operation::NarFromPath` フォールバック）。

> **既知の意図的差異**: `builtins.nixVersion` は `"2.28.0-rnix"` を維持しているため、`builtins.nixVersion` の値そのものを入力・文字列へ直接埋め込む Derivation は C++ Nix と異なる出力になります。

---

## C++ Nix との実測ベンチマーク比較・性能特性と最適化設計

### C++ Nix 2.35.6+1 との実測ベンチマーク比較

#### 計測環境・条件

| 項目 | 内容 |
| :--- | :--- |
| **計測日** | 2026-12-30 |
| **ハードウェア** | AMD Ryzen 7 5700X3D（8 コア / 16 スレッド）、RAM 62 GiB（物理 64 GB）、CPU governor `powersave` / EPP `balance_performance` |
| **OS / カーネル** | Ringo `27.05 (Axolotl)` / Linux `7.4.0-ringo3` (`x86_64`) |
| **比較対象 (RNIX)** | `nix (RNIX) 2.28.0-rnix`（`/nix/store/r9njxkra4sdj84hp39xwbbdmka2lbx9m-rnix-2.28.0-rnix`、`crane` + `mold` + ThinLTO + `codegen-units = 16` + `strip = "symbols"` + `mimalloc`） |
| **比較対象 (RNIX unwrapped)** | `/nix/store/cf95cwbxwsv30s383hf3kvhnw9vx61zd-rnix-unwrapped-2.28.0-rnix/bin/rnix`（起動計測で `makeWrapper` ラッパー差分を分離計測） |
| **比較対象 (C++ Nix)** | `nix (Nix) 2.35.6+1`（`/nix/store/hkchw0mhg9ijgjmdpwbbagbxk9ymfgmp-nix-2.35.6+1`、`nixpkgs` 既定 `pkgs.nix`） |
| **固定入力** | `nixpkgs` rev `08188e72276848880a783b2a36619fe3766f3173`、静的 `busybox-sandbox-shell` `1.37.0`、実機 DB コピー（`db.sqlite` **157.8 MiB**） |
| **公平化ルール** | `LC_ALL=C`、専用一時 `HOME` / `XDG_CACHE_HOME` / `XDG_CONFIG_HOME`、`--no-eval-cache`、`--offline`、`--no-update-lock-file`。実稼働中の `nix-daemon`（RNIX 製）との混線を避けるため、評価・ビルド・置換・DB クエリは独立 `--store "local?root=<tmp>"` で実行（`nixos_toplevel_drv` のみ既存 `/nix/store` 上の実運用条件で計測）。ウォームアップ 1 回後に交互実行（起動系 10 回、通常 5 回、重量級・ビルド系 3 回）し、**中央値 (median)** と GNU `time -f %M` の **Peak RSS** を取得。 |
| **出力一致検証** | 計測全 21 項目のうち、`nix --version` を除く **20 項目すべてで RNIX と C++ Nix の出力（`.drvPath` / ハッシュ / パス集合 SHA-256 / JSON / 数値）が完全一致**。 |

#### 1. パッケージ・バイナリ・クロージャサイズ

| 項目 | RNIX (`2.28.0-rnix`) | C++ Nix (`2.35.6+1`) | 比較 |
| :--- | ---: | ---: | :--- |
| コアバイナリ / ライブラリ合計 | **49.94 MiB**（単一 ELF `rnix-unwrapped`） | **21.61 MiB**（`bin/nix` `4.63 MiB` + `libnix*.so` 7 本 `16.98 MiB`） | C++ Nix の **2.31x** |
| ランタイムクロージャ（unwrapped） | **109.26 MiB** | **176.83 MiB** | RNIX **-38.2%**（`0.62x`） |
| ランタイムクロージャ（wrapped） | **443.10 MiB**（`git` / `coreutils` / `bubblewrap` / `busybox` / `cacert` 同梱） | **176.83 MiB** | C++ Nix の **2.51x** |

#### 2. CLI 起動 & 純粋 Nix 言語評価（10 回 / 5 回の中央値）

| ベンチマーク項目 | RNIX (ms) | C++ Nix (ms) | 速度比較 | RNIX RSS (MiB) | C++ Nix RSS (MiB) | メモリ比較 | 一致 |
| :--- | ---: | ---: | :--- | ---: | ---: | :--- | :---: |
| `nix --version`（wrapped） | **4.29** | 17.84 | RNIX **4.16x** 高速 | **13.0** | 41.1 | RNIX **-68%**（`0.32x`） | — |
| `nix --version`（unwrapped ELF） | **3.35** | 17.84 | RNIX **5.33x** 高速 | **12.8** | 41.1 | RNIX **-69%**（`0.31x`） | — |
| `nix eval --expr '1 + 2'`（wrapped） | **8.33** | 19.14 | RNIX **2.30x** 高速 | **42.3** | 48.0 | RNIX **-12%**（`0.88x`） | ✓ |
| `nix eval --expr '1 + 2'`（unwrapped ELF） | **9.52** | 19.14 | RNIX **2.01x** 高速 | **42.3** | 48.0 | RNIX **-12%**（`0.88x`） | ✓ |
| `builtins.sort`（4,000 要素逆順） | 55.79 | **18.74** | C++ Nix **2.98x** 高速 | **45.0** | 48.3 | RNIX **-7%**（`0.93x`） | ✓ |
| `builtins.sort`（8,000 要素逆順） | 108.06 | **20.79** | C++ Nix **5.20x** 高速 | 48.6 | **48.5** | 同等（`1.00x`） | ✓ |
| `builtins.replaceStrings`（64 パターン・約 180 KB） | **10.44** | 47.04 | RNIX **4.51x** 高速 | **50.9** | 58.4 | RNIX **-13%**（`0.87x`） | ✓ |
| `builtins.genericClosure`（10,000 キー） | 43.50 | **23.81** | C++ Nix **1.83x** 高速 | **49.1** | 51.9 | RNIX **-5%**（`0.95x`） | ✓ |
| `listToAttrs` + `mapAttrs` + `toJSON`（10,000 属性） | 54.56 | **29.72** | C++ Nix **1.84x** 高速 | 60.9 | **57.1** | C++ Nix **-6%**（`1.07x`） | ✓ |
| `builtins.foldl'`（100,000 要素） | 188.99 | **33.05** | C++ Nix **5.72x** 高速 | 94.5 | **58.9** | C++ Nix **-38%**（`1.60x`） | ✓ |

#### 3. 実世界 Nixpkgs・Flake・NixOS 評価（5 回 / 3 回の中央値）

| ベンチマーク項目 | RNIX (ms) | C++ Nix (ms) | 速度比較 | RNIX RSS (MiB) | C++ Nix RSS (MiB) | メモリ比較 | 一致 |
| :--- | ---: | ---: | :--- | ---: | ---: | :--- | :---: |
| `nixpkgs` `hello.drvPath`（独立空ストア） | 3,930.23 | **492.60** | C++ Nix **7.98x** 高速 | 421.2 | **122.5** | C++ Nix **-71%**（`3.44x`） | ✓ |
| `nixpkgs` 5 パッケージ `drvPath` 一括（`hello`, `ripgrep`, `git`, `jq`, `python3`・独立空ストア） | 4,824.18 | **1,036.10** | C++ Nix **4.66x** 高速 | 664.5 | **174.8** | C++ Nix **-74%**（`3.80x`） | ✓ |
| `nixpkgs` 全トップレベル属性数（29,150 属性） | 258.43 | **140.02** | C++ Nix **1.85x** 高速 | 332.0 | **94.0** | C++ Nix **-72%**（`3.53x`） | ✓ |
| `nix flake metadata --json --offline /etc/nixos` | 718.36 | **54.27** | C++ Nix **13.24x** 高速 | **50.6** | 59.4 | RNIX **-15%**（`0.85x`） | ✓ |
| NixOS フル構成 `toplevel.drvPath`（`/etc/nixos`・既存 `/nix/store` 条件） | 43,206.20 | **13,934.80** | C++ Nix **3.10x** 高速 | 5,552.0 | **1,068.4** | C++ Nix **-81%**（`5.20x`） | ✓ |

#### 4. ストア・NAR・暗号ハッシュ・SQLite DB クエリ（5 回の中央値）

| ベンチマーク項目 | RNIX (ms) | C++ Nix (ms) | 速度比較 | RNIX RSS (MiB) | C++ Nix RSS (MiB) | メモリ比較 | 一致 |
| :--- | ---: | ---: | :--- | ---: | ---: | :--- | :---: |
| `nix hash path`（単一バイナリ 49.9 MiB） | **34.42** | 50.53 | RNIX **1.47x** 高速 | **13.9** | 41.0 | RNIX **-66%**（`0.34x`） | ✓ |
| `nix hash path`（`nixpkgs/nixos` 4,781 ファイル・21.6 MiB） | **45.70** | 69.97 | RNIX **1.53x** 高速 | **18.3** | 40.7 | RNIX **-55%**（`0.45x`） | ✓ |
| `nix store dump-path`（49.9 MiB → `/dev/null`） | 73.98 | **24.07** | C++ Nix **3.07x** 高速 | 44.0 | **41.2** | C++ Nix **-6%**（`1.07x`） | ✓ |
| `nix-store -q --requisites`（実 DB コピー・システム 2,743 パス） | **21.59** | 83.04 | RNIX **3.85x** 高速 | **40.1** | 54.1 | RNIX **-26%**（`0.74x`） | ✓ |
| `nix-store -q --referrers-closure`（実 DB コピー・`glibc` 5,096 パス） | **200.81** | 412.48 | RNIX **2.05x** 高速 | **50.5** | 70.4 | RNIX **-28%**（`0.72x`） | ✓ |

> **注記**: `dump-path` は本計測前に両エンジンの出力 SHA-256 一致（`f106c0081b8f31cbb6f3c470b493ceaf5333bfa5c74b99e838e10416e84de6e5`）を検証済みです。`requisites` / `referrers-closure` はソート済みパス集合の SHA-256 で完全一致を確認しています。

#### 5. サンドボックスビルド & 署名付きバイナリキャッシュ置換（毎回空ストア・3 回の中央値）

| ベンチマーク項目 | RNIX (ms) | C++ Nix (ms) | 速度比較 | RNIX RSS (MiB) | C++ Nix RSS (MiB) | メモリ比較 | 一致 |
| :--- | ---: | ---: | :--- | ---: | ---: | :--- | :---: |
| 単一 Derivation サンドボックスビルド（`sandbox=true`） | **43.75** | 96.89 | RNIX **2.21x** 高速 | **52.5** | 64.5 | RNIX **-19%**（`0.81x`） | ✓ |
| 32 Derivation 並列 DAG ビルド（`max-jobs=8`, `sandbox=true`, 各 ~256 KiB＋依存参照） | **140.23** | 321.18 | RNIX **2.29x** 高速 | 112.2 | **94.2** | C++ Nix **-16%**（`1.19x`） | ✓ |
| 署名付き Zstd `file://` キャッシュ置換（32 パス・`require-sigs=true`） | **65.12** | 72.13 | RNIX **1.11x** 高速 | **81.4** | 173.8 | RNIX **-53%**（`0.47x`） | ✓ |

---

### 実測結果の分析：強みと今後の最適化課題

#### RNIX が C++ Nix を上回る領域

- **CLI 起動・軽量呼び出し**: `nix --version` は **4.16x**（unwrapped で **5.33x**）、`nix eval '1 + 2'` は **2.30x** 高速で、起動時 RSS も **12.8〜13.0 MiB**（C++ Nix は `41.1 MiB`）と軽量です。
- **Aho-Corasick 文字列置換・ハッシュ計算**: `builtins.replaceStrings`（64 パターン・約 180 KB）は **4.51x** 高速。`nix hash path` は単一バイナリ・多数ファイルツリー（4,781 ファイル）の双方で **1.47x〜1.53x** 高速かつ Peak RSS を **55%〜66%** 削減しています。
- **SQLite グラフクエリ**: `WITH RECURSIVE` CTE により `--requisites`（2,743 パス）で **3.85x**、`--referrers-closure`（5,096 パス）で **2.05x** 高速かつ RSS も **26%〜28%** 削減しています。
- **サンドボックスビルド & 署名付きキャッシュ置換**: `bwrap` + ゼロコピー `ro-bind` + CPM スケジューラにより単一ビルド **2.21x**・32 Derivation 並列 DAG ビルド **2.29x** 高速。署名付き Zstd キャッシュ置換（32 パス・`require-sigs=true`）も **1.11x** 高速かつ RSS **53%** 削減しています。
- **unwrapped ランタイムクロージャ**: `109.26 MiB` vs `176.83 MiB`（**-38.2%**）。

#### 今後の最適化課題（C++ Nix 2.35.6+1 が優位な領域）

1. **大規模 Nixpkgs / NixOS 評価の速度と Peak RSS 削減（最優先）**: `nixpkgs` 単体・複数パッケージ評価で C++ Nix が **4.66x〜7.98x**、NixOS フル構成 `toplevel.drvPath` で **3.10x** 高速です。Peak RSS も RNIX `5,552.0 MiB`（`5.55 GiB`）に対し C++ Nix `1,068.4 MiB`（`1.07 GiB`）と約 **5.2 倍** の開きがあり、8 GB RAM 環境で単一プロセス評価を安定化させる上での最大の課題です。
2. **高頻度 VM ループ・クロージャ呼び出し最適化**: `builtins.foldl'`（100,000 要素）で **5.72x**、`builtins.sort`（8,000 要素逆順）で **5.20x**、`builtins.genericClosure`（10,000 キー）で **1.83x**、`listToAttrs + mapAttrs + toJSON`（10,000 属性）で **1.84x** C++ Nix が高速です。
3. **`nix flake metadata --offline /etc/nixos` の高速パス**: C++ Nix が **13.24x** 高速（`54.27 ms` vs `718.36 ms`）。ローカル作業ツリーのメタデータ取得・ハッシュ処理に改善余地があります。
4. **`nix store dump-path` のストリーミング高速化**: 49.9 MiB バイナリの NAR 書き出しで C++ Nix が **3.07x** 高速（`24.07 ms` vs `73.98 ms`）。バッファリングと非同期書き込み経路の見直し対象です。
5. **コアバイナリおよび wrapped クロージャの軽量化**: 単一 ELF `49.94 MiB`（C++ Nix `bin/nix + libnix*.so` 合計 `21.61 MiB` の **2.31x**）。wrapped パッケージは `git` / `coreutils` / `bubblewrap` / `busybox` / `cacert` 同梱により **443.10 MiB** となるため、スリム環境では `gitMinimal` 差し替え等で削減しています。

---

### 実装済みの省メモリ・高速化設計

#### ビルド・キャッシュ置換・ワーカー分離の省メモリ & 動的並列実行

- **ゼロコピー入力と同一マウント作業領域**: メタデータ参照ビルドと `ro-bind` によるローカルストア入力のゼロコピーマウント（`direct_local_outputs` / `direct_store_dir`）、同一マウント上の `.rnix-builds` 配置（`EXDEV` 回避）、クライアント切断時のビルド自動キャンセルにより、実ビルド・置換時のメモリ消費とコピー負荷を抑えています（上表のハッシュ・DB・置換ベンチマークで実証済み）。
- **動的 `NIX_BUILD_CORES` 割り当て (`compute_dynamic_build_cores`)**: `max-jobs = 1` では `cores` を厳守し、`max-jobs > 1` では待機・実行中ジョブ数に応じて `min(cores * max_jobs, avail_cpus) / clamp(active + queued, 1, max_jobs)`（下限 `base_cores`）を算出し、アイドルコアを有効活用します。
- **`flake check` 分離ワーカー & 並行安全キャッシュ**: 単一プロセスでの大規模評価は現状約 `5.55 GiB` の Peak RSS を消費するため、8 GB 端末での `nix flake check` は分離ワーカー（**6 GiB ソフト RSS リサイクル**・`MemAvailable >= 44 GiB` 時のみ並列チェック実行・`rnix-flake-check-v1` eval-cache）で制御しています。また完全 BFS インデックス付きの並行安全 `ClosureCache` およびマルチフレーム Zstd NAR 展開に対応しています。

#### 出力不変の数学的ビルド最適化（4 層）

出力ハッシュ・`.drvPath`・言語セマンティクスを変えずに、以下の 4 層で最適化を実装しています（`crates.io` 新規依存追加なし、`Cargo.lock` 内の `curve25519-dalek` 4.1.3 を再利用）。

1. **計算量・永続データ構造 (`snix/eval`, `snix/nix-compat`)**: `builtins.sort` を比較回数 `O(n log n)`（既ソート `O(n)`）の自然ラン安定マージソートへ置換、`replaceStrings` への Aho-Corasick (`LeftmostFirst`) 適用、`GenericClosureKeys`（`FxHashSet`＋64 要素ソートチャンク）、`Arc<NixContext>` の `O(1)` 共有、永続差分属性マップ `AttrsRep::Overlay`＋`OnceCell` `sorted_keys`、`ImportCache.canon_cache`、および 1 パス `DerivationBuilder::build_with_hdm`・ストリーミング `calculate_derivation_path` を導入。
2. **SIMD 参照スキャン＆暗号バッチ検証 (`snix/castore`, `snix/nix-compat`)**: `NixBase32Matcher` に AVX2 `vpshufb` 32B ブロックスキップ＋末尾 `u64` ハッシュテーブル照合＋`all_matched()` 早期終了を導入し、Ed25519 署名検証を Curve25519 マルチスカラー `VerifyingKey::verify_batch` へ統合（Strict Ed25519・`.is_identity()` 互換保持）。
3. **グラフスケジューリング・パイプライン I/O・SQLite CTE (`snix/store`, `snix/local-store`, `snix/build`, `snix/build-glue`, `snix/nix-daemon`)**: クリティカルパス法（CPM）優先度付き `PrioritySemaphore`＆一括 `realize_derivations_batch`、世代安全・疎ビットセット `ClosureCache`（上限 16,384）、64 並列 `query_missing`／`FuturesUnordered` `.narinfo` 取得＆並列フォールバックプローブ、12 並列 Kahn 位相順 NAR パイプライン展開（`IO_BUF_SIZE = 64 KiB` / `PIPE_BUF_SIZE = 128 KiB`＋1 ワーカー非同期 refscan）、1 パス `SingleFileNarHasher`、ゼロコピー `ScanState`＋`MovePreCanonicalized`、SQLite `WITH RECURSIVE` CTE クロージャ検索（500 件チャンク）＆`write_derivations_batch`、LRU キャッシュ拡充（`LocalNixStore`: `node_cache` 256 / `meta_cache` 32,768、`DaemonPathInfoService`: `meta_cache` 4,096 / `cache` 64）を実装。
4. **コンパイラ最適化・Crane パッケージング ([`snix/Cargo.toml`](snix/Cargo.toml), `pkgs/rnix.nix`)**: `[profile.release]` に ThinLTO（`lto = "thin"`）＋`codegen-units = 16`＋`strip = "symbols"`（`CARGO_BUILD_RUSTFLAGS = "-C debuginfo=0"`）を適用し、Nix ビルド側では `fastCrane.craneLib`＋`mold`（`rustPlatform.buildRustPackage` フォールバック付き）で増分ビルドを高速化。

#### 参考：RNIX 内部最適化前後の推移（旧 RNIX 対比・全項目で出力完全一致）

| ベンチマーク項目 | 最適化前 | 最適化後 | 改善倍率 / 効果 |
| :--- | ---: | ---: | ---: |
| `builtins.sort`（4,000 要素逆順） | 14,219.9 ms | 56.4 ms | **252.0x** |
| `builtins.sort`（8,000 要素逆順） | 55,266.6 ms | 113.0 ms | **489.2x**（`O(n²)` → `O(n log n)`） |
| `builtins.replaceStrings`（64 パターン・約 180 KB） | 59.5 ms | 34.6 ms | **1.72x** |
| `builtins.genericClosure`（10,000 キー） | 51.7 ms | 42.5 ms | **1.22x** |
| NixOS フル構成評価（`/etc/nixos` `toplevel.drvPath`） | 42,989.6 ms | 38,681.5 ms | **1.11x（-4.3 秒）** |
| リリースバイナリサイズ（`codegen-units = 1` 計測時） | 62.2 MB (`62,249,824 B`) | 46.6 MB (`46,644,088 B`) | **-25.1%** |

> **注記**: 上表は最適化導入直後（`codegen-units = 1`・旧テスト式・当時の `/etc/nixos` 構成）の RNIX 内部比較履歴です。その後の増分ビルド高速化のための `codegen-units = 16` 化、診断モジュール `diagnostics.rs` の追加、および計測条件の違い（独立入力式・最新 `/etc/nixos` 構成）により、現行版の実測値は上の C++ Nix 比較表（バイナリ `49.94 MiB`・`/etc/nixos` `43,206.20 ms`・`replaceStrings` `10.44 ms`）を参照してください。

---

## テストの実行

```bash
cd snix
cargo test -p snix-castore -p snix-eval -p snix-store -p snix-glue \
  -p snix-build -p snix-build-glue -p rnix-local-store -p nix-daemon -p rnix-cli
cargo test -p nix-compat --features "daemon serde"

# C++ Nix 実バイナリとのハッシュ差分テスト（14 項目）
CPPNIX_BIN=/path/to/cpp-nix/bin/nix cargo test -p rnix-cli --test rnix_cpp_hash_diff
```

各クレートの主要テスト内訳:

- `nix-compat --features "daemon serde"`: unit **1,790** + 統合 **30**（3 ignored）
- `snix-castore`: **304**（1 ignored）
- `snix-eval`: **370**
- `snix-store`: **101**
- `snix-build`: **44**
- `snix-build-glue`: unit **39** + `rnix_step4_builds` **4**
- `rnix-local-store`: **8**
- `nix-daemon`: unit **2** + `lowmem_local_store` **2** + `rnix_step6_daemon` **2**
- `rnix-cli`: unit **14**（`diagnostics::tests` 含む）+ `rnix_e2e_compat` **11** + C++ Nix `2.31.2` 対照 `rnix_cpp_hash_diff` **14**

> **注記**: `lowmem_local_store` / `rnix_step6_daemon` / `rnix_e2e_compat` などのサンドボックス統合テストを直接実行する場合は、`SNIX_BUILD_SANDBOX_SHELL` に `CONFIG_FEATURE_SH_STANDALONE=y` でビルドされた静的 `busybox` を指定してください。また実運用 NixOS マシン上での完全な上流 `nixpkgs` / `nixos` 評価および systemd・ブートローダの実切替検証には、`nixpkgs` チェックアウトと実 NixOS 環境が必要です。

---

## 出典・ライセンス

本プロジェクトは **Snix**（commit `995d39be5d902a49b74d8cf3cbac4354df4c516e`）をベースに構築されています。  
ライセンスは **GNU General Public License v3.0** です。詳細は [`LICENSE`](LICENSE) および [`PROVENANCE.md`](PROVENANCE.md) を参照してください。
