# RNIX — Rust 製 Nix / NixOS ビルドシステム

## 概要

**RNIX** は、C++ 製 Nix / NixOS ビルドシステムを **100% 互換** を目標に Rust で全面再実装したプロジェクトです。  
Rust 製 Nix 実装である **Snix**（commit `995d39be5d902a49b74d8cf3cbac4354df4c516e`）をベースとし、上流 Snix で不足・未実装だった以下の要素を体系的に補完・修正しています。

- **評価器の完全互換化**: RFC 148 パイプ演算子（`|>` / `<|`）、`rec { __overrides = ...; }`、Nix 2.x 組み込み関数群、`builtins.nixPath`、`scopedImport`、循環表示 `«repeated»` 等を網羅。
- **Nix Flakes v7 エンジン**: `flake.lock` v7 読み書き、推移的 `follows`、Flake レジストリ、`--override-input` / `--update-input`、installable（`flake#attr^outputs`）、Git / 署名付きバイナリキャッシュフェッチャをネイティブ実装。
- **ポータブルな Linux サンドボックスビルダー & スケジューラ**: `bubblewrap`（0.9+ / 非特権コンテナ対応・FUSE 不要）による実ビルド実行、FOD ハッシュ検証、`outputChecks`、`passAsFile`、`--check` 決定性検証、組み込みビルダー（`builtin:fetchurl`, `builtin:unpack-channel`, `builtin:buildenv`）を搭載。
- **C++ Nix 1:1 互換ローカルストア & SQLite DB**: `/nix/var/nix/db/db.sqlite`（スキーマ v10）、フル `nix.conf` パーサ、プロファイル世代管理・ロールバック、ハードリンク最適化、マーク＆スイープ GC、NAR 整合性検証を実装。
- **Nix Daemon プロトコル 1.37**: 上流のワイヤープロトコル不整合を修正し、Unix ドメインソケットおよび `--stdio` で全主要ワーカプロトコル操作を処理。
- **C++ Nix ハッシュ完全互換 & 自動差分テスト**: 参照集合の `BTreeSet` 強制ソート＋`:self` 分離、`S_IXUSR` (`0o100`) 単一 NAR シリアライザ統一、論理 `store_dir`（`NIX_STORE_DIR` / `--store local?root=...&store=...`）全面貫通、Floating CA / Impure / Deferred / `text` / `git` 出力、ATerm・`toJSON`/`toXML` 浮動小数点形式整合、`nix-daemon` / `DaemonClient`（`Operation::NarFromPath` フォールバック含む）互換化を実装し、C++ Nix `2.31.2` 対照の 14 項目差分テスト（`rnix_cpp_hash_diff`）で一致を検証済み。
- **15 種のドロップイン CLI + `nixos-rebuild`**: 単一マルチコールバイナリ `rnix` から `nix`, `nix-build`, `nix-instantiate`, `nix-store`, `nix-daemon`, `nixos-rebuild`, `nixos-option`, `nixos-version` 等をそのまま置換利用可能。

---

## アーキテクチャ構成

| レイヤー | クレート | 主な機能・互換性強化点 |
| :--- | :--- | :--- |
| **Nix 評価器** | `snix/eval` | 厳格／遅延評価、RFC 148 パイプ演算子（`\|>`, `<\|`）、`rec { __overrides = ...; }`、`builtins.nixPath`、`scopedImport`、`fromTOML` 日時対応、遅延 `replaceStrings`、`genericClosure` キー比較、循環参照 `«repeated»`、Nix 2.x 組み込み関数（`convertHash`, `warn`, `traceVerbose`, `break`, `findFile`, `addDrvOutputDependencies`, `outputOf`, `nixVersion = "2.28.0-rnix"`）、Flake 用ライブ VM コンパイル（`VMRequest::CompileExpr`） |
| **フェッチャ & Flakes v7** | `snix/glue`, `snix/build-glue` | Flakes v7 エンジン（`flake.lock` v7、`follows` 解決、レジストリ、`flake#attr^outputs`）、`builtins.{fetchGit, fetchMercurial, parseFlakeRef, flakeRefToString, fetchTree, fetchClosure, getFlake}`、`/__corepkgs__/*.nix` 仮想ファイル、Ed25519 署名検証、コンポーネント走査型シンボリックリンク解決 |
| **ビルドスケジューラ & サンドボックス** | `snix/build`, `snix/build-glue` | `LocalBwrapBuildService`（`bwrap 0.9+` / 非特権コンテナ対応・FUSE 不要）、FOD flat/recursive ハッシュ検証（MD5/SHA1/SHA256/SHA512）、`outputChecks`（`allowedReferences`, `disallowedReferences`, `allowedRequisites`, `disallowedRequisites`, `maxSize`, `maxClosureSize`）、`passAsFile`、`impureEnvVars`、`--check` 決定性検証、バイナリキャッシュ置換、ネイティブ組み込みビルダー（`builtin:fetchurl`, `builtin:unpack-channel`, `builtin:buildenv`） |
| **ローカルストア & SQLite DB** | `snix/local-store` (`rnix-local-store`) | C++ Nix スキーマ v10 互換 `db.sqlite`（`ValidPaths`, `Refs`, `DerivationOutputs`, `Realisations`）、フル `nix.conf` パーサ（`include` / `!include`, `extra-*`, `NIX_CONFIG`, `--option`）、プロファイル世代作成・切替・ロールバック・削除、ハードリンク最適化（`optimise`）、GC ルート（`gcroots/auto`）、GC、NAR 整合性検証 |
| **Nix Daemon (Protocol 1.37)** | `snix/nix-compat`, `snix/nix-daemon` | プロトコル 1.37 全主要操作（`BuildPaths`, `BuildPathsWithResults`, `BuildDerivation`, `QueryMissing`, `QueryDerivationOutputMap`, `AddToStore`, `AddTextToStore`, `CollectGarbage`, `OptimiseStore`, `VerifyStore`, `AddSignatures`, `AddPermRoot`, `RegisterDrvOutput`, `QueryRealisation` 等）、Unix ソケット & `--stdio` 待受、上流 `NarHash`/`Outputs` ワイヤー形式修正 |
| **マルチコール CLI & NixOS** | `snix/cli/rnix` (`rnix`) | `argv[0]` 自動振り分けおよび `rnix <applet>` による 15 コマンド統合バイナリ：`nix`, `nix-build`, `nix-instantiate`, `nix-store`, `nix-hash`, `nix-env`, `nix-shell`, `nix-prefetch-url`, `nix-copy-closure`, `nix-collect-garbage`, `nix-channel`, `nix-daemon`, `nixos-rebuild`, `nixos-option`, `nixos-version` |

---

## ビルド・インストール方法

### 動作要件（Linux）
- Rust ツールチェーン（`rustc` / `cargo` >= 1.95）
- `protoc`（Protocol Buffers コンパイラ）、`libsqlite3-dev`、`libfuse3-dev`
- `bubblewrap`（`bwrap`）および `busybox`（または `/bin/sh`）
- 任意: 高速リンク用 `mold`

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

---

## 使用例

```bash
# Nix Flakes のロック・検査・評価・ビルド・実行
nix flake lock
nix flake metadata --json
nix flake show --json
nix eval .#greeting --raw
nix build .#default --print-out-paths
nix run .#default

# クラシック Nix CLI ワークフロー
nix-instantiate default.nix
nix-build default.nix -A myPkg
nix-store -q --requisites ./result

# バイナリキャッシュ鍵生成・署名・コピー・署名検証付き置換
nix-store --generate-binary-cache-key my-cache-1 cache.sec cache.pub
nix store sign -k cache.sec /nix/store/...
nix copy --to file:///tmp/my-cache /nix/store/...

# NixOS システム再構築・世代管理・ロールバック
nixos-rebuild build --flake /etc/nixos#my-host
nixos-rebuild switch --flake /etc/nixos#my-host --install-bootloader
nixos-rebuild list-generations --json
nixos-rebuild switch --rollback

# Nix Daemon (プロトコル 1.37) 起動
nix-daemon --listen /nix/var/nix/daemon-socket/socket
```

---

## C++ Nix ハッシュ互換・不変条件と差分テスト

C++ Nix（`2.28.0` 基準、実バイナリ `2.31.2` 対照）とストアパス・`.drvPath`・出力ハッシュを一致させるため、以下の 4 つの不変条件および互換修正を組み込んでいます。

### 中核不変条件（4 点）
1. **参照集合の型レベルソート＆重複排除と `:self` 分離**: `build_text_path_from_content_digest_in` / `build_ca_path_in` で `BTreeSet<StorePathRef>` を強制して順序・一意性を保証し、`verify_ca_path_in` で自己参照 `:self` を分離検証、`NixHash::Ord` を nixbase32 順（末尾バイト比較）へ統一しています。
2. **単一 `0o100` 実行ビット判定と統一 NAR 走査**: `S_IXUSR` (`0o100`) 判定と統一 NAR シリアライザ／ハッシャ（`snix_store::nar::{write_fs_to_nar, compute_fs_hash, git_hash_path}`）へ一本化し、CLI / ローカルストア / 評価器間の重複走査を廃止しています。
3. **論理 `store_dir` の全面貫通**: 定数 `STORE_DIR` へのハードコードを排し、[`nix-compat/src/store_path`](snix/nix-compat/src/store_path/mod.rs) の `normalize_store_dir` / `current_store_dir` / `set_global_store_dir` / `with_store_dir_guard` / `*_in` 系 API を通じて `NIX_STORE_DIR`・`store-dir`・`--store local?root=...&store=...` を全パス計算・ATerm・`builtins.storeDir` へ伝播させます。
4. **C++ Nix 実バイナリ対照の自動差分テスト**: `snix/cli/rnix/tests/rnix_cpp_hash_diff.rs` にて、境界条件（複数参照 `toFile`、実行可能単一ファイル、ルート symlink、`DrvDeep`、空 `outputHash`、特殊文字キー、CA/Impure/Deferred/`text`/`git`、文字列 `outputs`、`--truncate`、`prefetch-file`、カスタム `storeDir`、構造化属性 JSON、dirty Git ツリー、tar ハードリンク、`toJSON`/`toXML` 浮動小数点等）に対する出力ハッシュを C++ Nix と自動照合します。

### 主な対応項目
- **組み込み関数・評価シリアライズ (`snix/eval`, `snix/glue`)**: `toFile` 参照ソート、`path`/`filterSource` の単一実行ファイル `0o100` 維持・ルート symlink 解決（`canonicalize`）・`recursive`/`sha256` 強制評価、`appendContext` の未コンテキスト文字列対応・キー非引用展開、`hashString` のコンテキスト付き文字列許容、`convertHash` の `"base32"` エイリアス・大文字 hex 許容・厳格 `--from` 検証、`toJSON`（`NlohmannCompactFormatter`）および `toXML`（`%.6g`）の浮動小数点表現整合。
- **Derivation・ATerm (`snix/nix-compat`, `snix/glue`)**: `derivationStrict` の `DrvDeep` 推移的クロージャ展開、`outputHash = ""` の FOD 扱い、`__ignoreNulls`、複数出力 FOD の `||` 検証、Floating CA / Impure / Deferred / `text` / `git` 出力と `downstream_placeholder`、文字列 `outputs` 分割、`__json` の `to_nix_json_string` 化、ATerm `write_system` 非エスケープ・`write_environment` キーエスケープ。
- **CLI・Fetcher・Daemon (`snix/build-glue`, `snix/nix-daemon`, `snix/cli/rnix`)**: `nix-hash --truncate` の `compress_hash::<20>` 統一（`sri` 含む）、`nix-prefetch-url` / `prefetch-file` の Flat ハッシュ既定（`--executable` / `--type` / `--unpack` 反映）、`nix derivation add` のトップレベル `"name"` 優先と `"structuredAttrs"` 正規化、`add-file` 用 `DiskExtraHash::Flat` と FOD 用 `FlatFod` 分離、`fetchTree { type = "file"; narHash }` の `CAHash::Nar` 検証、dirty Git ツリーの `ls-files -z` 生バイト走査（submodules / `exportIgnore` 含む）、`Fetch::Executable` の `nar_size` 修正、tar アーカイブのハードリンク（`EntryType::Link`）と複数トップレベル／単一非ディレクトリ入力対応、`nix-daemon` の全アルゴリズム・`Text`/`Git`・`:self`・参照事前ソート対応および `DaemonClient::ingest_nar_from_path`（`Operation::NarFromPath` フォールバック）。

> **既知の意図的差異**: `builtins.nixVersion` は `"2.28.0-rnix"` を維持しているため、`builtins.nixVersion` の値そのものを入力・文字列へ直接埋め込む Derivation は C++ Nix と異なる出力になります。

---

## テストの実行

```bash
cd snix
cargo test -p snix-eval -p snix-glue -p snix-build -p snix-build-glue \
  -p rnix-local-store -p nix-daemon -p rnix-cli
cargo test -p nix-compat --features "daemon serde"

# C++ Nix 実バイナリとのハッシュ差分テスト（14 項目）
CPPNIX_BIN=/path/to/cpp-nix/bin/nix cargo test -p rnix-cli --test rnix_cpp_hash_diff
```

- `nix-compat --features "daemon serde"`（1,788 passed; 3 ignored）、`snix-eval`・`snix-castore`・`snix-store`・`snix-build-glue`・`snix-glue`（18 passed）・`rnix-local-store`（8 passed）・`nix-daemon`（unit 2 / `lowmem_local_store` 2 / `rnix_step6_daemon` 2）および `rnix-cli`（unit 5 / E2E 8 / C++ Nix `2.31.2` 対照 `rnix_cpp_hash_diff` 14）が合格することを確認済みです。

> **注記**: `lowmem_local_store` / `rnix_step6_daemon` / `rnix_e2e_compat` などのサンドボックス統合テストを直接実行する場合は、`SNIX_BUILD_SANDBOX_SHELL` に `CONFIG_FEATURE_SH_STANDALONE=y` でビルドされた静的 `busybox` を指定してください。また実運用 NixOS マシン上での完全な上流 `nixpkgs` / `nixos` 評価および systemd・ブートローダの実切替検証には、`nixpkgs` チェックアウトと実 NixOS 環境が必要です。

---

## 出典・ライセンス

本プロジェクトは **Snix**（commit `995d39be5d902a49b74d8cf3cbac4354df4c516e`）をベースに構築されています。  
ライセンスは **GNU General Public License v3.0** です。詳細は [`LICENSE`](LICENSE) および [`PROVENANCE.md`](PROVENANCE.md) を参照してください。