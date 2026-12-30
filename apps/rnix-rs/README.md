# RNIX — Rust 製 Nix / NixOS ビルドシステム

## 概要

**RNIX**（`nix (RNIX) 2.28.0-rnix`）は、C++ 製 Nix / NixOS ビルドシステムを **100% 互換** を目標に Rust で全面再実装したプロジェクトです。  
Rust 製 Nix 実装である **Snix**（commit `995d39be5d902a49b74d8cf3cbac4354df4c516e`）をベースとし、上流 Snix で不足・未実装だった以下の要素を体系的に補完・最適化しています。

- **評価器の完全互換化 & 低オーバーヘッド化**: RFC 148 パイプ演算子（`|>` / `<|`）、`rec { __overrides = ...; }`、Nix 2.x 組み込み関数群、`builtins.nixPath`、`scopedImport`、`fromTOML` 日時対応、循環表示 `«repeated»` 等を網羅しつつ、64 KiB スレッドローカル `Thunk` スラブアリーナ（`THUNK_ARENA`）・インライン `Blackhole`・文字列インターン＆不死文字列（`IMMORTAL_REFCOUNT`）・スーパーインストラクション・モノモーフィック `AttrSelectCache`・カリー化 `Frame::Foldl` 高速ループ・コンパクト `Formals`・31+ 同期組み込み高速パスを搭載。
- **Nix Flakes v7 エンジン & In-Process Git リーダー**: `flake.lock` v7 読み書き、推移的 `follows`、Flake レジストリ、`--override-input` / `--update-input` / `--recreate-lock-file`、installable（`flake#attr^outputs`）、純 Rust の外部依存ゼロ **In-Process Git Flake リーダー**（`git_inproc.rs`：loose & pack v2 + `OFS_DELTA`/`REF_DELTA`・`.git/index` v2/v3/v4 + `TREE` 拡張・並列 worktree dirty 検査・並列 NAR 先読み）、署名付きバイナリキャッシュフェッチャ、`nix flake check`（`--no-build` / `--keep-going` / `--all-systems`・ワーカー分離・`rnix-flake-check-v1` eval-cache）、および `nix flake lock` / `update` の C++ Nix 形式差分出力（`Added` / `Updated` / `Removed input`）をネイティブ実装。
- **Linux サンドボックスビルダー & マルチコア並列実行**: `bubblewrap`（0.9+ / 非特権コンテナ対応・FUSE 不要）による実ビルド、ゼロコピー `ro-bind` 入力、動的 `NIX_BUILD_CORES` スケーリング、CPM 優先度スケジューラ、`timeout` 強制終了、FOD ハッシュ検証、`outputChecks`、`passAsFile`、`--check` 決定性検証、組み込みビルダー（`builtin:fetchurl`, `builtin:unpack-channel`, `builtin:buildenv`）に加え、複数 `-A` 属性の評価 VM 共有・並列複数ファイル／Flake 評価・並列 NAR/Git ツリーハッシュ計算・並列ストア整合性検証＆ハードリンク重複排除を実装。
- **C++ Nix 1:1 互換ローカルストア & SQLite DB**: `/nix/var/nix/db/db.sqlite`（スキーマ v10）、フル `nix.conf` パーサ、プロファイル世代管理・ロールバック、ハードリンク最適化（並列ストリーミング `optimise_store`）、マーク＆スイープ GC、NAR 整合性検証（並列 `verify_store`）、オフライン DB 操作（`--load-db` / `--dump-db` / `--register-validity`）、マルチフレーム Zstd NAR 展開に対応。
- **Nix Daemon プロトコル 1.37**: Unix ドメインソケットおよび `--stdio` 待受、`DAEMON_MAX_WIRE_BUF_SIZE = 64 MiB`、`Realisation` `built_outputs` ワイヤー互換（C++ Nix 2.35+ 相互運用）、クライアント切断時のビルド自動キャンセルを実装。
- **C++ Nix ハッシュ完全互換 & 自動差分テスト**: 参照集合の `BTreeSet` ソート＋`:self` 分離、`0o100` 単一 NAR シリアライザ統一、論理 `store_dir` 全面貫通、CA / Impure / Deferred / `text` / `git` 出力を実装。C++ Nix `2.35.6+1` 対照の最新 26 項目実測ベンチマークでは出力比較可能な **25/25 項目でハッシュ・`.drvPath`・出力が完全一致** し、`rnix_cpp_hash_diff` で見つかった旧 `nix-2.31.2` との唯一の違い（`diff_12` 空サブモジュール扱い）も現行 C++ Nix `2.35.6+1` と完全一致することを確認済みです。
- **15 種のドロップイン CLI + `nixos-rebuild`**: `mimalloc` グローバルアロケータ搭載の単一マルチコールバイナリ `rnix` から `nix`, `nix-build`, `nix-instantiate`, `nix-store`, `nix-daemon`, `nixos-rebuild`, `nixos-option`, `nixos-version` 等をそのまま置換利用可能。
- **C++ Nix 準拠エラーコード & OS 言語別診断出力**: 終了コード `1` / `100` / `101` / `102` / `104` / `--keep-going` ビット論理和 `100..=111` / `store verify` ビットマスク `1..=7` を再現しつつ、OS 言語設定に応じて日本語／英語でエラー内容と具体的な改善方法を自動出力。
- **Round 3 最適化 (`x86-64-v3` + 3-Stage PGO + FatLTO + LLVM BOLT)**: 出力セマンティクスと `Cargo.lock`（`--locked`）を変えずに 4 本柱（Evaluator・並列化・In-Process Git・PGO+FatLTO+BOLT）を実装し、`rnix-unwrapped` 単体 ELF を **35.65 MiB**（ベース `49.94 MiB` 比 **-28.6%**）、unwrapped ランタイムクロージャを **95.0 MiB**（C++ Nix `176.8 MiB` 比 **-46.3%**）へ縮小しました。Round 2 比では `nix-instantiate -A` 5 pkg **3.04x**（RSS **-58%**）、`hash path --mode git` **2.68x**（対 C++ **4.05x**）、複数引数ハッシュ **2.22x**（対 C++ **3.47x**）、`nix-store --verify` **1.90x**（対 C++ **2.92x**）、`store optimise` **1.78x**（対 C++ **4.42x**）、複数ファイル `nix-instantiate` **1.79x**（対 C++ **1.40x**）、同一 Flake 4 属性 `nix build --dry-run` **1.32x**（対 C++ **1.22x**・RSS **-54%**）、warm Flake metadata **1.25x**（対 C++ **3.81x**）を達成しています。詳細は「[C++ Nix との実測ベンチマーク比較・性能特性と最適化設計](#c-nix-との実測ベンチマーク比較性能特性と最適化設計)」を参照。

---

## アーキテクチャ構成

| レイヤー | クレート | 主な機能・互換性・高速化設計 |
| :--- | :--- | :--- |
| **Nix 評価器** | `snix/eval` | 64 KiB スレッドローカル `THUNK_ARENA` スラブ（32B `ThunkSlot`＋インライン `Blackhole`・余剰スラブ自動解放）、64B 以下有界文字列インターン（上限 `131_072`）＆`IMMORTAL_REFCOUNT`、厳格／遅延評価（`compile_strict`＋ラムダ二重サンク廃止）、16B ヘッダ原子的参照カウント `NixString`、`ThunkRepr` 24B 化＋`SourceSpan.start` `u32` 化、`Upvalues` 24B 化（1-upvalue インライン化）、コンパクト `Formals`、フラットソート済み `NixAttrs`（`Sorted` 1..=64・`Indexed` >64＋遅延 `u32` ハッシュインデックス・ゼロコピー `Overlay`・`SortedPos` 圧縮・`map_values`）、`Builtin` 8B 化＋拡張同期高速パス（`sync_is_*`, `sync_length`, `sync_head`/`tail`/`elem_at`, `sync_has_attr`/`get_attr`/`attr_names`/`attr_values`, `sync_map`/`map_attrs`/`gen_list`/`function_args`/`intersect_attrs`, `sync_add`/`sub`/`mul`/`div`/`bit_*`）、スーパーインストラクション＋モノモーフィック `AttrSelectCache`、カリー化 2 引数 `Frame::Foldl` 高速ループ＆インライン `Op::Call`、ゼロジェネレータ `force_thunk` / `Call1Force` / `Call2Force`、RFC 148 パイプ演算子（`\|>`, `<\|`）、`rec { __overrides = ...; }`、`builtins.nixPath`、`scopedImport`、`fromTOML` 日時対応、遅延 `replaceStrings`（Aho-Corasick `LeftmostFirst`）・`builtins.sort`（自然ラン安定マージソート＋降順ラン反転）・`GenericClosureKeys`（`FxHashSet`＋64 要素ソートチャンク）、ストリーミング `toJSON`、`Arc<NixContext>` `O(1)` 共有、`ImportCache.canon_cache`、循環参照 `«repeated»`、Nix 2.x 組み込み関数群（`nixVersion = "2.28.0-rnix"`）、Flake 用ライブ VM コンパイル（`VMRequest::CompileExpr`） |
| **フェッチャ & Flakes v7** | `snix/glue`, `snix/build-glue` | Flakes v7 エンジン（`flake.lock` v7、`follows` 解決、レジストリ、`flake#attr^outputs`、`--recreate-lock-file`）、静的 `flake.nix` 無評価パーサ（`try_parse_declared_inputs_static`）、C++ Nix 形式のロック差分表示（`Added`/`Updated`/`Removed input`）・欠落 `flake.lock` 誤エラー抑止、外部依存ゼロ **In-Process Git Flake リーダー**（`fetchers/git_inproc.rs`: RFC 1950/1951 純 Rust DEFLATE、`GitObjectStore` による loose & pack v2 `OFS_DELTA`/`REF_DELTA` 展開、`.git/HEAD`・`packed-refs`・`.git/index` v2/v3/v4 + `TREE` キャッシュ解析、単一パス並列 worktree dirty/racy 判定、`GitSmallBatchReader` 並列先読み、`CE_INTENT_TO_ADD` (`git add -N`) や特殊設定時は安全に `git` CLI へ自動フォールバック）、`fetch_local_git_in_place`（`tree_oid` キャッシュ `git-tree-nar-v2.json`、gitlink `160000` 空ディレクトリ互換）、Git `safe.directory=*` 対応、`builtins.{fetchGit, fetchMercurial, parseFlakeRef, flakeRefToString, fetchTree, fetchClosure, getFlake}`、`/__corepkgs__/*.nix` 仮想ファイル、スライディングウィンドウ `FuturesUnordered`（最大 64 並列 `.narinfo`・並列フォールバックプローブ）、Curve25519 マルチスカラー `VerifyingKey::verify_batch`、Kahn 位相順パイプライン展開＆即時コミット（最大 12 並列 NAR DL・`tokio::sync::watch` 重複 DL 排除）、マルチフレーム Zstd NAR 展開、1 パス `SingleFileNarHasher`、コンポーネント走査型シンボリックリンク解決 |
| **ビルドスケジューラ & サンドボックス** | `snix/build`, `snix/build-glue` | `LocalBwrapBuildService`（`bwrap 0.9+` / 非特権コンテナ対応・FUSE 不要・`fuse` feature ゲートで `bigtable_rs`/`fuse-backend-rs` を除外・`Mount::ReadOnlyInput.symlink_target` 再利用＆バッファ付き `bwrap.args`）、未知ストアパスでの盲目的キャッシュ照会を排除した `realize_known_store_path*`、ゼロコピー `ro-bind` 入力（`direct_local_outputs` / `direct_store_dir`）＆同一マウント `.rnix-builds` 配置（`EXDEV` 回避）、動的 `NIX_BUILD_CORES` スケーリング（`compute_dynamic_build_cores`）、CPM 優先度付きキャンセル安全 `PrioritySemaphore`＆`realize_derivations_batch`、並行安全・完全 BFS インデックス付き `ClosureCache`（上限 16,384）、64 並列 `query_missing`、`timeout` 強制終了、FOD flat/recursive ハッシュ検証（MD5/SHA1/SHA256/SHA512）、`outputChecks`（`allowedReferences`, `disallowedReferences`, `allowedRequisites`, `disallowedRequisites`, `maxSize`, `maxClosureSize`）、`passAsFile`、`impureEnvVars`、`--check` 決定性検証、クライアント切断時キャンセル、ネイティブ組み込みビルダー（`builtin:fetchurl`, `builtin:unpack-channel`, `builtin:buildenv`） |
| **ローカルストア・NAR・参照スキャン** | `snix/local-store`, `snix/store`, `snix/castore` | C++ Nix スキーマ v10 互換 `db.sqlite`（`ValidPaths`, `Refs`, `DerivationOutputs`, `Realisations`、`WITH RECURSIVE` CTE クロージャクエリ 500 件チャンク分割、`query_all_valid_path_hashes`、`write_derivations_batch` / `register_valid_paths_with_outputs_batch`）、`std::thread::scope` による並列 `verify_store`（再ハッシュ検証）＆ストリーミング並列 `optimise_store`（ハードリンク重複排除）、`build_nar_manifest`（32 ファイル超時の並列ツリー走査＋`NAR_BATCH_FILES = 128` 並列先読み）＆並列 `hash_node`（Git ツリーハッシュ計算）、オフライン DB 登録・出力（`--load-db` / `--dump-db` / `--register-validity`）、マルチフレーム Zstd NAR 展開、LRU キャッシュ（`node_cache` 256 / `meta_cache` 32,768）、AVX2 `vpshufb` 32B スキップ＋末尾 `u64` ハッシュ照合 `NixBase32Matcher`（`all_matched()` 早期終了）、ゼロコピー `ScanState`＋`canonicalize_in_place`（`MovePreCanonicalized`）、`IO_BUF_SIZE = 256 KiB`・128 KiB パイプライン NAR 展開＋1 ワーカー非同期 refscan、フル `nix.conf` パーサ、プロファイル世代管理、GC |
| **Nix Daemon (Protocol 1.37)** | `snix/nix-compat`, `snix/nix-daemon` | プロトコル 1.37 全主要操作（`BuildPaths`, `BuildPathsWithResults`, `BuildDerivation`, `QueryMissing`, `QueryDerivationOutputMap`, `AddToStore`, `AddTextToStore`, `CollectGarbage`, `OptimiseStore`, `VerifyStore`, `AddSignatures`, `AddPermRoot`, `RegisterDrvOutput`, `QueryRealisation` 等）、`DAEMON_MAX_WIRE_BUF_SIZE = 64 MiB`、`Realisation` `built_outputs` ワイヤー互換（C++ Nix 2.35+ 相互運用）、クリーンな `NixError` メッセージ返却、Curve25519 バッチ `verify_batch`、1 パス `DerivationBuilder::build_with_hdm`＆ストリーミング `calculate_derivation_path`、`AddTextToStore` インメモリ NAR ハッシュ、`BuildPathsWithResults` CPM 優先度事前計算、Unix ソケット & `--stdio` 待受、クライアント切断時のビルド自動キャンセル、上流 `NarHash`/`Outputs` ワイヤー形式修正 |
| **マルチコール CLI & NixOS** | `snix/cli/rnix` (`rnix`), `pkgs/rnix.nix` | `mimalloc` グローバルアロケータ、`argv[0]` 自動振り分け＋15 コマンド統合バイナリ（`nix key` 含む）、`EvalWorkerFactory` / `parallel_eval_worker_limit` による `-A` 複数属性の単一 VM 共有評価および複数ファイル／複数 Flake グループの並列評価、`nix hash path` 複数引数の並列計算、`dump-path` / `nix-store --dump` 同期高速パス（`StorePath::from_absolute_path_full` 正規化）、C++ Nix 準拠終了コード＆OS 言語別診断モジュール `diagnostics.rs`（日本語／英語、全 Snix 評価コード `E001`〜`E042`/`E997`〜`E999`・ビルド `100`/`101`/`102`/`104`・`--keep-going` ビット論理和 `100..=111`・`store verify` ビットマスク `1`〜`7` 対応）、`nix flake check` 分離ワーカー `__flake-check-worker`（6 GiB ソフト RSS リサイクル・`MemAvailable >= 44 GiB` 条件付き並列チェック・`rnix-flake-check-v1` eval-cache）、`DaemonPathInfoService` LRU キャッシュ（`meta_cache` 4,096 / `cache` 64）、`nix build` / `flake check` / `nix-build` / `nix-store -r` 一括バッチリアライズ、`x86-64-v3`＋3-Stage PGO＋FatLTO (`CGU=1`)＋LLVM BOLT（`--bolt-info=false`＋`disallowedReferences` ガード） |

---

## 対応 CLI・サブコマンド一覧

### マルチコールアプレット（全 15 種）

単一バイナリ `rnix` は `argv[0]` のコマンド名で自動振り分けされるほか、`rnix <applet> [ARGS...]` でも直接起動できます（`rnix install-symlinks <bindir>` で一括配置可能、`rnix --version` は `nix (RNIX) 2.28.0-rnix` を出力）。

`nix` / `nix-build` / `nix-instantiate` / `nix-store` / `nix-hash` / `nix-env` / `nix-shell` / `nix-prefetch-url` / `nix-copy-closure` / `nix-collect-garbage` / `nix-channel` / `nix-daemon` / `nixos-rebuild` / `nixos-option` / `nixos-version`

### モダン `nix` サブコマンド

| サブコマンド | 対応操作・備考 |
| :--- | :--- |
| `eval` | Nix 式・Flake installable の評価（`--json` / `--raw` / `--apply` 等） |
| `build` | Derivation ビルド・バイナリキャッシュ置換・バッチリアライズ（同一 Flake グループ VM 共有＆並列評価対応） |
| `derivation` | `show` / `add` |
| `path-info` | ストアパス情報照会 |
| `hash` | 暗号ハッシュ計算・形式変換（`nix hash path` 並列木走査・Git ハッシュ・複数引数並列対応） |
| `key` | `generate-secret` / `convert-secret-to-public`（署名鍵生成・公開鍵変換） |
| `store` | `ping` / `info`（ローカル `file://` バイナリキャッシュ対応）、`add-file`、`add-path`、`add`、`dump-path`、`cat`、`ls`、`gc`、`delete`、`optimise`（`optimize`・並列重複排除）、`verify`（並列内容検証）、`sign`、`prefetch-file` |
| `flake` | `metadata`、`show`、`lock`（`--recreate-lock-file` 対応）、`update`（C++ Nix 形式差分出力）、`check`（`--no-build` / `--keep-going` / `--all-systems`）、`init`、`new` |
| `copy` | ストア／バイナリキャッシュ（`file://` 含む）間のクロージャ転送（`?secret-key=` 指定で直接署名可） |
| `develop` | Derivation ビルド環境でのシェル起動 |
| `shell` | 指定パッケージを `PATH` に追加したシェル起動 |
| `run` | Nix アプリケーションの実行（子プロセス終了コード透過） |
| `profile` | `list`、`install`、`remove`、`history`、`rollback`、`wipe-history` |
| `repl` | 対話的 Nix 式評価器 |
| `daemon` | Nix Daemon 起動（Unix ドメインソケット / `--stdio`） |
| `show-config` / `config show` | マージ済み `nix.conf` 設定の表示 |

### クラシック CLI & NixOS ツール

- **`nix-store`**: `-r` / `--realise`、`-q` / `--query`（`--outputs`, `--requisites`/`-R`, `--references`, `--referrers`, `--referrers-closure`, `--deriver`/`-d`, `--valid-derivers`, `--hash`, `--size`, `--roots`, `--tree`, `--graph`, `--binding`, `--print-live`, `--print-dead`, `--print-roots`）、`--add`、`--add-fixed`、`--dump`、`--restore`、`--load-db`、`--dump-db`、`--register-validity`、`--gc`、`--delete`、`--optimise`（`--optimize`）、`--verify`、`--generate-binary-cache-key`、`--sign-path`、`--print-env`、`--read-log`（`-l`）。
- **その他 `nix-*`**: `nix-instantiate`（`-A` 単一 VM 共有＆複数ターゲット並列評価対応）、`nix-build`、`nix-hash`、`nix-env`、`nix-shell`、`nix-prefetch-url`、`nix-copy-closure`、`nix-collect-garbage`、`nix-channel`、`nix-daemon`。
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

- **ビルド依存**: Rust ツールチェーン（`rustc` / `cargo` >= `1.95.0`）、`protoc`（Protocol Buffers コンパイラ）、`cmake`、`pkg-config`、`aws-lc`、`sqlite`（`libsqlite3`）、`zstd`、`xz`、`zlib`（任意: 高速リンク用 `mold`、PGO+BOLT 用 `llvmPackages_23.{llvm,lld,bolt}`）  
  ※ `rnix-cli` は `snix-build` / `snix-store` 等を `default-features = false` で組み込むため、FUSE（`libfuse3` / `fuse-backend-rs`）および `bigtable_rs` 依存は不要です。
- **実行時依存**: `bubblewrap`（`bwrap` 0.9+）、`busybox`（または `busybox-sandbox-shell` / `/bin/sh`）、`coreutils`、`git`。

### `rnix` バイナリのビルド

```bash
cd snix
cargo build --release --offline --locked -p rnix-cli
```

### ドロップイン・シンボリックリンクの一括配置

全 15 コマンド（`nix`, `nix-build`, `nix-instantiate`, `nix-store`, `nix-daemon`, `nixos-rebuild` 等）のシンボリックリンクを `PATH` 上のディレクトリへ作成します。

```bash
./snix/target/release/rnix install-symlinks /usr/local/bin
```

### Nix / NixOS パッケージング（PGO + FatLTO + LLVM BOLT）

`pkgs/rnix.nix` では `rnix-unwrapped` と薄い `stdenvNoCC` ラッパー（`rnix`）を分離し、ラッパーや systemd ユニット変更時の Rust 再コンパイルを回避しています。既定パラメータ `targetCpu ? "x86-64-v3"`, `enablePgo ? true`, `enableBolt ? true` により、サンドボックス純粋な 3 段階最適化パイプラインを実行します。

1. **Stage 1 (PGO 生成)**: ThinLTO + `codegen-units = 16` + `-C target-cpu=x86-64-v3` + `-C profile-generate` でビルドし、Evaluator・NAR/Git ハッシュ・ストア検証/最適化・Git Flake・複数 `-A` インスタンス化の学習ワークロードを実行して `llvm-profdata merge` で `pgo.profdata` を生成。
2. **Stage 2 (FatLTO + PGO + `ld.lld`)**: `NIX_CFLAGS_LINK=""` により `mold` 混入を抑止しつつ、`-C profile-use` + FatLTO (`codegen-units = 1`) + `-C link-arg=-fuse-ld=lld -C link-arg=-Wl,--emit-relocs -C link-arg=-Wl,-rpath,${runtimeLibPath}` でリロケーション保持リンク。
3. **Stage 3 (LLVM BOLT + クロージャ隔離)**: `llvm-bolt --instrument` バイナリで同一学習ワークロードを計測後、`merge-fdata` → `llvm-bolt --bolt-info=false --reorder-blocks=ext-tsp --reorder-functions=cdsort --split-functions --split-all-cold --icf=all` → `llvm-strip --strip-unneeded` を適用。`--bolt-info=false` と `disallowedReferences`（`llvm`/`lld`/`bolt`）により、最適化ツールチェーンのストアパスが `.note.bolt_info` 等を通じて実行時クロージャへ混入するのを構造的に遮断します。

- `makeWrapper --inherit-argv0` で `bubblewrap` / `busybox-sandbox-shell` / `coreutils` / `git` を `PATH` に通し、`SNIX_BUILD_SANDBOX_SHELL`・`SSL_CERT_FILE`・`NIX_SSL_CERT_FILE` の既定値を設定。`unwrapped` 側の `nativeBuildInputs` を `gitMinimal` に揃えているため、スリムインストーラ ISO（`git = pkgs.gitMinimal` 上書き）とも `rnix-unwrapped` の `.drvPath` を共有します。
- 実測フットプリントは `rnix-unwrapped` 単体 ELF **35.65 MiB**（`37,379,680 B`）／クロージャ **95.0 MiB**、標準ラッパー同梱クロージャ **428.8 MiB**、PGO+BOLT 後 `nix --version` は unwrapped **2.21 ms** / wrapped **3.12 ms** です。
- ビルドバックエンドは `fastCrane.craneLib`（`vendorCargoDeps` + `buildDepsOnly` + `buildPackage` + `cargoTest`）を優先し、未提供時は `rustPlatform.buildRustPackage` へフォールバック。`nix-daemon.service`・`nix-daemon.socket`・`tmpfiles.d` 設定をパッケージに同梱。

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
nix copy --to "file:///tmp/my-cache?compression=zstd&secret-key=cache.sec" /nix/store/...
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

C++ Nix（`2.28.0` 基準、自動差分テストは `2.31.2` および `2.35.6+1` 対照）とストアパス・`.drvPath`・出力ハッシュを一致させるため、以下の 4 つの不変条件および互換修正を組み込んでいます。2026-12-31 の C++ Nix `2.35.6+1` 対照ベンチマークでも、`nix --version` を除く出力比較可能な **25 項目すべて**（純粋評価、`nixpkgs` 評価、`nixos` コンテナ `toplevel.drvPath`、Flake metadata / 複数属性、`nix hash path` NAR/Git/複数引数、`nix-store --verify` / `optimise`、9-path DAG サンドボックスビルド、署名付き Zstd キャッシュ置換）で出力・ハッシュ完全一致を確認しています。

### 中核不変条件（4 点）

1. **参照集合の型レベルソート＆重複排除と `:self` 分離**: `build_text_path_from_content_digest_in` / `build_ca_path_in` で `BTreeSet<StorePathRef>` を強制して順序・一意性を保証し、`verify_ca_path_in` で自己参照 `:self` を分離検証、`NixHash::Ord` を nixbase32 順（末尾バイト比較）へ統一しています。
2. **単一 `0o100` 実行ビット判定と統一 NAR 走査**: `S_IXUSR` (`0o100`) 判定と統一 NAR シリアライザ／ハッシャ（`snix_store::nar::{write_fs_to_nar, compute_fs_hash, git_hash_path}`）へ一本化し、CLI / ローカルストア / 評価器間の重複走査を廃止しています。
3. **論理 `store_dir` の全面貫通**: 定数 `STORE_DIR` へのハードコードを排し、[`snix/nix-compat/src/store_path/mod.rs`](snix/nix-compat/src/store_path/mod.rs) の `normalize_store_dir` / `current_store_dir` / `set_global_store_dir` / `with_store_dir_guard` / `*_in` 系 API を通じて `NIX_STORE_DIR`・`store-dir`・`--store local?root=...&store=...` を全パス計算・ATerm・`builtins.storeDir` へ伝播させます。
4. **C++ Nix 実バイナリ対照の自動差分テスト**: [`snix/cli/rnix/tests/rnix_cpp_hash_diff.rs`](snix/cli/rnix/tests/rnix_cpp_hash_diff.rs) にて、境界条件（複数参照 `toFile`、実行可能単一ファイル、ルート symlink、`DrvDeep`、空 `outputHash`、特殊文字キー、CA/Impure/Deferred/`text`/`git`、文字列 `outputs`、`--truncate`、`prefetch-file`、カスタム `storeDir`、構造化属性 JSON、dirty Git ツリー、tar ハードリンク、`toJSON`/`toXML` 浮動小数点等）に対する出力ハッシュを C++ Nix と自動照合します。  
   なお `diff_12_fetchers_file_narhash_dirty_git_and_tarball`（`exportIgnore` を含む dirty Git＋サブモジュールツリー）では、旧 C++ Nix `2.31.2` のみ空サブモジュールディレクトリを含めないため 1 件差分が生じますが、現行 C++ Nix `2.35.6+1` とは同一ツリーに対して変更前 RNIX・変更後 RNIX・C++ Nix `2.35.6+1` すべてが `sha256-2huN302kmW8S9delzL2UTX7+eE6FHgilZU3fD6HD3uo=` で完全一致することを確認しています。

### 主な対応項目

- **組み込み関数・評価シリアライズ (`snix/eval`, `snix/glue`)**: `toFile` 参照ソート、`path`/`filterSource` の単一実行ファイル `0o100` 維持・ルート symlink 解決（`canonicalize`）・`recursive`/`sha256` 強制評価、`appendContext` の未コンテキスト文字列対応・キー非引用展開、`hashString` のコンテキスト付き文字列許容、`convertHash` の `"base32"` エイリアス・大文字 hex 許容・厳格 `--from` 検証、`toJSON`（`NlohmannCompactFormatter`）および `toXML`（`%.6g`）の浮動小数点表現整合。
- **Derivation・ATerm (`snix/nix-compat`, `snix/glue`)**: `derivationStrict` の `DrvDeep` 推移的クロージャ展開、`outputHash = ""` の FOD 扱い、`__ignoreNulls`、複数出力 FOD の `||` 検証、Floating CA / Impure / Deferred / `text` / `git` 出力と `downstream_placeholder`、文字列 `outputs` 分割、`__json` の `to_nix_json_string` 化、ATerm `write_system` 非エスケープ・`write_environment` キーエスケープ。
- **CLI・Fetcher・Daemon (`snix/build-glue`, `snix/nix-daemon`, `snix/cli/rnix`)**: `nix-hash --truncate` の `compress_hash::<20>` 統一（`sri` 含む）、`nix-prefetch-url` / `prefetch-file` の Flat ハッシュ既定（`--executable` / `--type` / `--unpack` 反映）、`nix derivation add` のトップレベル `"name"` 優先と `"structuredAttrs"` 正規化、`add-file` 用 `DiskExtraHash::Flat` と FOD 用 `FlatFod` 分離、`fetchTree { type = "file"; narHash }` の `CAHash::Nar` 検証、dirty Git ツリーの `ls-files -z` 生バイト走査（submodules / `exportIgnore` 含む・`git_inproc.rs` も同等仕様）、`Fetch::Executable` の `nar_size` 修正、tar アーカイブのハードリンク（`EntryType::Link`）と複数トップレベル／単一非ディレクトリ入力対応、`nix-daemon` の全アルゴリズム・`Text`/`Git`・`:self`・参照事前ソート対応および `DaemonClient::ingest_nar_from_path`（`Operation::NarFromPath` フォールバック）。

> **既知の意図的差異**: `builtins.nixVersion` は `"2.28.0-rnix"` を維持しているため、`builtins.nixVersion` の値そのものを入力・文字列へ直接埋め込む Derivation は C++ Nix と異なる出力になります。

---

## C++ Nix との実測ベンチマーク比較・性能特性と最適化設計

### Round 3（4 本柱 CPU 最適化 + PGO + FatLTO + BOLT）実測ベンチマーク比較（2026-12-31）

#### 計測環境・条件

| 項目 | 内容 |
| :--- | :--- |
| **計測日** | 2026-12-31 |
| **ハードウェア** | AMD Ryzen 7 5700X3D（8 コア / 16 スレッド）、RAM 62 GiB |
| **OS / カーネル** | Ringo `27.05 (Axolotl)` / Linux `7.4.0-ringo4` (`x86_64`) |
| **変更前 RNIX (Round 2)** | `/nix/store/3xrlp74ccrm8wjlhj1npvzvfp6rq68sd-rnix-2.28.0-rnix`（`crane` + `mold` + ThinLTO） |
| **変更後 RNIX (Round 3)** | 4 本柱 CPU 最適化 + `x86-64-v3` + PGO + FatLTO + LLVM BOLT（ランタイム 26 項目は `/nix/store/am5lahyl3pzgwhnkqglzg37rshiq5w89-rnix-2.28.0-rnix` で計測、バイナリ・クロージャサイズは `.note.bolt_info` を除いた同一コード生成ビルド `/nix/store/zffljfskjs37d059mybm0ldfcbcsh3fj-rnix-2.28.0-rnix` で計測） |
| **対照 C++ Nix** | `nix (Nix) 2.35.6+1`（`/nix/store/hkchw0mhg9ijgjmdpwbbagbxk9ymfgmp-nix-2.35.6+1`） |
| **固定入力 & 公平化** | `nixpkgs` rev `c4761e97a7a1219b83355ea42658cecc5f6d9b40`、`LC_ALL=C`、分離 `HOME`/`XDG_CACHE_HOME`/`NIX_CONF_DIR`、`--store local?root=...`（実ストア非汚染）。各項目ウォームアップ 1 回＋本計測 3 回（起動確認は 5 回）の **中央値 (median)** と **最大 RSS** を取得。 |
| **出力一致検証** | `nix --version` を除く全 **25/25 項目**（項目 #2〜#26）で、変更前 RNIX・変更後 RNIX・C++ Nix `2.35.6+1` の 3 者出力（`.drvPath` / ハッシュ / ストアパス集合 / JSON / 数値）が完全一致。 |

#### 1. パッケージ・バイナリ・クロージャサイズ（Base → Round 2 → Round 3 vs C++ Nix）

| 項目 | Base (`3e83a9b`) | Round 2 (`60741ba`) | Round 3（現行） | C++ Nix (`2.35.6+1`) | 比較（Round 3） |
| :--- | ---: | ---: | ---: | ---: | :--- |
| コアバイナリ / ライブラリ合計 | 49.94 MiB | 38.80 MiB | **35.65 MiB** (`37,379,680 B`) | **21.61 MiB**（`bin/nix` + `libnix*.so` 7 本） | Base 比 **-28.6%** / Round 2 比 **-8.1%** / C++ 比 `1.65x` |
| ランタイムクロージャ（unwrapped） | — | 98.1 MiB | **95.0 MiB** | 176.8 MiB | C++ Nix 比 **-46.3%**（`0.54x`） |
| ランタイムクロージャ（wrapped） | — | 432.0 MiB | **428.8 MiB**（`git` / `coreutils` / `bwrap` 等同梱） | 176.8 MiB | Round 2 比 **-3.2 MiB** |

> **補足**: Stage 3 の `llvm-bolt` 既定設定では実行バイナリの `.note.bolt_info` にビルダ側の `llvm-bolt` コマンドラインパスが記録され、`bolt-23.1.7`（379.1 MiB）が実行時参照に入ります。`pkgs/rnix.nix` では `--bolt-info=false` と `disallowedReferences` を併用し、最適化済みコードレイアウトを維持したまま `unwrapped` クロージャを **95.0 MiB** へ抑えています。また `unwrapped` 導出は `ringo-installer`（`git = pkgs.gitMinimal`）と同一（`/nix/store/wkjyyqyczh47nynb4xgi6al68772fc57-rnix-unwrapped-2.28.0-rnix.drv`）です。

#### 2. CLI 起動 & 純粋 Nix 言語評価（#1〜#6）

| # | ベンチマーク項目 | 変更前 RNIX (Round 2) | 変更後 RNIX (Round 3) | C++ Nix `2.35.6+1` | 対 Round 2 | 対 C++ Nix | 一致 |
|---:|---|---:|---:|---:|---:|---:|:---:|
| 1 | `CLI: nix --version` (wrapped) | 3.65 ms (18.7 MiB) | **3.12 ms (18.7 MiB)** | 17.79 ms (40.6 MiB) | **1.17x** | **5.70x** | — |
| 2 | `eval: foldl' 100k` | 44.95 ms (50.3 MiB) | 44.52 ms (52.5 MiB) | **33.26 ms (58.3 MiB)** | 1.01x | 0.75x | ✓ |
| 3 | `eval: fixpoint 500 attrs` | 9.98 ms (42.7 MiB) | **8.98 ms (42.5 MiB)** | 19.81 ms (48.5 MiB) | **1.11x** | **2.21x** | ✓ |
| 4 | `eval: sort 8k` | 12.21 ms (42.4 MiB) | **11.07 ms (40.5 MiB)** | 20.49 ms (48.4 MiB) | **1.10x** | **1.85x** | ✓ |
| 5 | `eval: replaceStrings 5k` | 86.27 ms (44.8 MiB) | 75.95 ms (46.5 MiB) | **21.89 ms (48.9 MiB)** | **1.14x** | 0.29x | ✓ |
| 6 | `eval: builtins mix 5k` | 15.08 ms (48.6 MiB) | **14.14 ms (44.7 MiB)** | 22.17 ms (49.3 MiB) | **1.07x** | **1.57x** | ✓ |

#### 3. Nixpkgs・NixOS・Flake・複数ターゲット評価（#7〜#18）

| # | ベンチマーク項目 | 変更前 RNIX (Round 2) | 変更後 RNIX (Round 3) | C++ Nix `2.35.6+1` | 対 Round 2 | 対 C++ Nix | 一致 |
|---:|---|---:|---:|---:|---:|---:|:---:|
| 7 | `nixpkgs: all top-level attr count` | 215.70 ms (121.8 MiB) | 195.92 ms (128.5 MiB) | **143.04 ms (96.9 MiB)** | **1.10x** | 0.73x | ✓ |
| 8 | `nixpkgs: hello.drvPath` | 511.96 ms (162.7 MiB) | **466.66 ms (160.5 MiB)** | 480.73 ms (120.1 MiB) | **1.10x** | **1.03x** | ✓ |
| 9 | `nixpkgs: 5 pkgs (hello,rg,git,jq,py3)` | 1,151.14 ms (275.5 MiB) | 1,061.19 ms (287.9 MiB) | **1,025.24 ms (178.6 MiB)** | **1.08x** | 0.97x | ✓ |
| 10 | `nixos: container toplevel.drvPath` | 7,318.84 ms (972.7 MiB) | 6,992.52 ms (1,043.3 MiB) | **4,391.84 ms (660.5 MiB)** | **1.05x** | 0.63x | ✓ |
| 11 | `flake metadata: 1k clean (cold)` | 79.39 ms (45.1 MiB) | 73.45 ms (53.9 MiB) | **64.78 ms (56.9 MiB)** | **1.08x** | 0.88x | ✓ |
| 12 | `flake metadata: 1k clean (warm)` | 11.34 ms (40.6 MiB) | **9.07 ms (55.6 MiB)** | 34.53 ms (57.2 MiB) | **1.25x** | **3.81x** | ✓ |
| 13 | `flake metadata: 1k dirty` | 79.42 ms (44.6 MiB) | 73.91 ms (55.8 MiB) | **55.44 ms (57.0 MiB)** | **1.07x** | 0.75x | ✓ |
| 14 | `flake metadata: /etc/nixos (warm inputs)` ※ | 80.38 ms (50.5 MiB) | 85.28 ms (129.1 MiB) | **64.52 ms (61.2 MiB)** | 0.94x | 0.76x | ✓ |
| 15 | `nix-instantiate: 4 attrs shared` | 53.36 ms (44.4 MiB) | **39.42 ms (41.0 MiB)** | 56.29 ms (51.8 MiB) | **1.35x** | **1.43x** | ✓ |
| 16 | `nix-instantiate: nixpkgs 5 pkgs (-A)` | 3,208.21 ms (686.9 MiB) | 1,054.24 ms (286.1 MiB) | **1,011.23 ms (174.1 MiB)** | **3.04x**（RSS **-58%**） | 0.96x | ✓ |
| 17 | `nix-instantiate: 4 target files` | 109.55 ms (44.3 MiB) | **61.26 ms (103.4 MiB)** | 85.98 ms (72.7 MiB) | **1.79x** | **1.40x** | ✓ |
| 18 | `nix build --dry-run: 4 attrs same flake` | 7,678.13 ms (620.9 MiB) | **5,836.96 ms (288.6 MiB)** | 7,137.55 ms (211.1 MiB) | **1.32x**（RSS **-54%**） | **1.22x** | ✓ |

> ※ **項目 #14 注記**: 計測時のローカルリポジトリには未追跡ファイルを仮登録する `git add -N`（`CE_INTENT_TO_ADD` エントリ）が存在していたため、`git_inproc` の安全ポリシーに従い `git` CLI パスへフォールバックした状態です。通常のステージ／コミット済みツリー（項目 #11〜#13）では In-Process Git リーダーが直接動作します。

#### 4. ハッシュ・ストア保守・ビルド・キャッシュ置換（#19〜#26）

| # | ベンチマーク項目 | 変更前 RNIX (Round 2) | 変更後 RNIX (Round 3) | C++ Nix `2.35.6+1` | 対 Round 2 | 対 C++ Nix | 一致 |
|---:|---|---:|---:|---:|---:|---:|:---:|
| 19 | `hash path: 2k files NAR` | 33.49 ms (19.7 MiB) | **29.68 ms (31.3 MiB)** | 53.21 ms (40.5 MiB) | **1.13x** | **1.79x** | ✓ |
| 20 | `hash path: nixpkgs/nixos NAR` | 47.49 ms (19.7 MiB) | **41.41 ms (61.2 MiB)** | 68.78 ms (40.7 MiB) | **1.15x** | **1.66x** | ✓ |
| 21 | `hash path: 2k files Git` | 36.35 ms (19.7 MiB) | **13.57 ms (41.2 MiB)** | 54.91 ms (42.7 MiB) | **2.68x** | **4.05x** | ✓ |
| 22 | `hash path: 4x500 multi-arg` | 33.52 ms (19.7 MiB) | **15.07 ms (51.5 MiB)** | 52.33 ms (40.8 MiB) | **2.22x** | **3.47x** | ✓ |
| 23 | `nix-store --verify --check-contents` | 19.21 ms (38.4 MiB) | **10.10 ms (52.9 MiB)** | 29.55 ms (44.1 MiB) | **1.90x** | **2.92x** | ✓ |
| 24 | `store optimise (32 paths, 256 files)` | 19.67 ms (38.1 MiB) | **11.06 ms (53.0 MiB)** | 48.91 ms (44.5 MiB) | **1.78x** | **4.42x** | ✓ |
| 25 | `sandbox DAG build (8+1 drvs)` | 54.66 ms (74.1 MiB) | **51.52 ms (68.8 MiB)** | 156.36 ms (90.3 MiB) | **1.06x** | **3.03x** | ✓ |
| 26 | `signed Zstd copy (9 paths)` | 446.96 ms (70.5 MiB) | 444.87 ms (72.0 MiB) | **58.39 ms (108.3 MiB)** | 1.00x | 0.13x | ✓ |

---

### 実測結果の分析：強みと今後の最適化課題

#### Round 3 RNIX の優位点（26 項目中 16 項目で C++ Nix を上回る速度）

- **複数ターゲット・同一 Flake / VM 共有評価**: `nix-instantiate` 複数 `-A` 指定で VM 再利用により **3.04x** 高速化＋RSS **58% 削減**（686.9 → 286.1 MiB）、複数ファイル指定で **1.79x**（対 C++ **1.40x**）、同一 Flake 4 パッケージ `nix build --dry-run` でも **1.32x** 高速化・RSS **54% 削減**し C++ Nix 比 **1.22x** 高速になりました。
- **並列 I/O・ハッシュ・ストア保守**: `hash path --mode git` が **2.68x**（対 C++ **4.05x**）、複数引数 `hash path` が **2.22x**（対 C++ **3.47x**）、`nix-store --verify --check-contents` が **1.90x**（対 C++ **2.92x**）、`store optimise` が **1.78x**（対 C++ **4.42x**）。
- **CLI 起動・軽量評価・warm Flake・サンドボックスビルド**: `nix --version` が **3.12 ms**（unwrapped **2.21 ms**、対 C++ **5.70x**）、warm clean `flake metadata` が **9.07 ms**（対 C++ **3.81x**）、`fixpoint 500 attrs` が **2.21x**、`sort 8k` が **1.85x**、`builtins mix 5k` が **1.57x**、`nixpkgs hello.drvPath` が **1.03x**、8+1 DAG サンドボックスビルドが **3.03x** 高速です。
- **バイナリ＆ランタイムクロージャ**: unwrapped ELF **35.65 MiB**、unwrapped クロージャ **95.0 MiB**（C++ Nix `176.8 MiB` 比 **-46.3%**）。

#### 今後の最適化課題（C++ Nix `2.35.6+1` が優位な領域）

1. **`builtins.replaceStrings`（高頻度短文字列ループ・#5）**: 64 パターン×約 180 KB の一括置換では RNIX の Aho-Corasick が **5.11x** 高速（Round 2 実測 `9.24 ms` vs `47.21 ms`）である一方、短い固定文字列 5,000 回反復（#5）では毎回パターン照合構造を構築・文字列割り当てするコストが勝ち、C++ Nix（`21.89 ms`）に対し `75.95 ms` に留まっています。
2. **大規模 Nixpkgs / NixOS 評価の時間・RSS（#7, #10）**: 29,150 属性列挙（`195.92 ms` vs `143.04 ms`）や NixOS コンテナ構成 `toplevel.drvPath`（`6,992.52 ms / 1,043.3 MiB` vs `4,391.84 ms / 660.5 MiB`）では依然として C++ Nix 側の単一スレッド評価密度・Boehm GC とメモリアリーナの差が残っています。
3. **署名付き Zstd `file://` キャッシュ置換（#26, 9 パス小規模クロージャ）**: 32 パス×256 KiB の比較では並列展開で C++ Nix を上回った（Round 2 実測 `62.52 ms` vs `73.51 ms`）一方、9 パス小規模クロージャの `nix copy --from file://` では SQLite トランザクション／並列ワーカー起動コストが優勢となり `444.87 ms` vs `58.39 ms` の差があります。

---

### 実装済みの省メモリ・高速化設計（履歴＋4 本柱概要）

#### Round 3 で追加された 4 本柱 (`pkgs/rnix.nix`・`snix/{eval,local-store,store,build-glue,cli/rnix}`)

1. **Evaluator (`snix/eval`)**: 64 KiB `THUNK_ARENA` スラブアリーナ＋インライン `Blackhole`、64B/`131_072` 有界文字列インターン＋`IMMORTAL_REFCOUNT`、スーパーインストラクション＋モノモーフィック `AttrSelectCache`、カリー化 2 引数 `Frame::Foldl` 高速ループ、コンパクト `Formals`、インライン `Op::Call`、拡張同期組み込み関数群。
2. **CPU マルチコア並列化 (`local-store`, `store`, `cli/rnix`)**: `query_all_valid_path_hashes` 併用並列 `verify_store`＆ストリーミング並列 `optimise_store`、並列 NAR マニフェスト＋`NAR_BATCH_FILES = 128` 並列先読み＆並列 Git ツリーハッシュ計算、複数引数並列 `nix hash path`、`EvalWorkerFactory` / `parallel_eval_worker_limit` による `-A` 単一 VM 共有＆複数ターゲット／複数 Flake 並列評価。
3. **In-Process Git Flake リーダー (`build-glue/src/fetchers/{git_inproc.rs,git.rs}`)**: 外部クレート追加なしの純 Rust DEFLATE＋loose/pack v2 delta 展開＋`.git/index` v2/v3/v4 (`TREE` 拡張) 解析＋並列 worktree/NAR 走査＋`CE_INTENT_TO_ADD` 時の `git` CLI 安全フォールバック。
4. **コンパイラ最適化 (`pkgs/rnix.nix`)**: `x86-64-v3`＋3-Stage サンドボックス純粋 PGO＋FatLTO (`CGU=1`)＋LLVM BOLT（`ld.lld --emit-relocs` + `--bolt-info=false` + `disallowedReferences`）。

#### 既存・継続実装されている基盤最適化

- **ビルド・置換・`flake check` の省メモリ & 並列実行**: `ro-bind` ゼロコピー入力、`direct_local_outputs`、同一マウント `.rnix-builds` 配置（`EXDEV` 回避）、動的 `NIX_BUILD_CORES` スケーリング（`compute_dynamic_build_cores`）、`nix flake check` 分離ワーカー（6 GiB ソフト RSS リサイクル・`MemAvailable >= 44 GiB` 条件付き並列チェック・`rnix-flake-check-v1` eval-cache）、並行安全 `ClosureCache`（上限 16,384）、マルチフレーム Zstd NAR 展開。
- **データ構造・SIMD・暗号・SQLite 基盤**: 16B ヘッダ原子的参照カウント `NixString`、24B `ThunkRepr` / `Upvalues`、フラットソート済み `NixAttrs`（`Sorted`/`Indexed`/`Overlay`/`SortedPos`）、`Builtin` 8B 化、`compile_strict`、ゼロジェネレータ `force_thunk` / `Call1Force` / `Call2Force`、AVX2 `vpshufb` 32B スキップ `NixBase32Matcher`、Curve25519 マルチスカラー `VerifyingKey::verify_batch`、1 パス `DerivationBuilder::build_with_hdm`、64 並列 `FuturesUnordered` `.narinfo` 取得＆12 並列 Kahn 位相順 NAR 展開、SQLite `WITH RECURSIVE` CTE（500 件チャンク）＆`meta_cache` LRU、[`snix/Cargo.toml`](snix/Cargo.toml) の `fuse` feature ゲートによる `bigtable_rs`/`fuse-backend-rs` 除外。

#### 参考：Round 1/2 時点の改善実績（Base `3e83a9b` → Round 2 `60741ba`, 2026-12-30）

| ベンチマーク項目 | 最適化前 (`3e83a9b`) | Round 2 (`60741ba`) | 改善倍率 / 効果 |
| :--- | ---: | ---: | :--- |
| `nix store dump-path`（49.94 MiB） | 73.98 ms (44.0 MiB) | **7.86 ms (16.1 MiB)** | **9.41x**（RSS **-63.3%**） |
| `nix flake metadata --offline /etc/nixos` | 718.36 ms (50.6 MiB) | **81.16 ms (58.5 MiB)** | **8.85x** |
| `builtins.sort`（8,000 要素逆順） | 108.06 ms (48.6 MiB) | **12.40 ms (43.5 MiB)** | **8.71x** |
| `nixpkgs` `hello.drvPath`（独立空ストア） | 3,930.23 ms (421.2 MiB) | **474.06 ms (167.8 MiB)** | **8.29x**（RSS **-60.2%**） |
| `builtins.sort`（4,000 要素逆順） | 55.79 ms (45.0 MiB) | **10.12 ms (41.4 MiB)** | **5.51x** |
| `builtins.foldl'`（100,000 要素） | 188.99 ms (94.5 MiB) | **42.71 ms (51.3 MiB)** | **4.42x**（RSS **-45.8%**） |
| `nixpkgs` 5 パッケージ `drvPath` 一括 | 4,824.18 ms (664.5 MiB) | **1,106.85 ms (281.7 MiB)** | **4.36x**（RSS **-57.6%**） |
| `builtins.genericClosure`（10,000 キー） | 43.50 ms (49.1 MiB) | **18.26 ms (47.2 MiB)** | **2.38x** |
| `listToAttrs` + `mapAttrs` + `toJSON`（10,000 属性） | 54.56 ms (60.9 MiB) | **24.89 ms (55.6 MiB)** | **2.19x** |
| NixOS フル構成 `toplevel.drvPath`（実ストア） | 43,206.20 ms (5,552.0 MiB) | **21,718.36 ms (2,488.8 MiB)** | **1.99x**（RSS **-55.2%** / -3.06 GiB） |
| `nixpkgs` 全トップレベル属性数（29,150 属性） | 258.43 ms (332.0 MiB) | **172.80 ms (122.5 MiB)** | **1.50x**（RSS **-63.1%**） |
| `rnix-unwrapped` 単体 ELF サイズ | 49.94 MiB | **38.80 MiB** | **-22.3%**（Round 3 で **35.65 MiB** まで圧縮） |

---

## テストの実行

```bash
cd snix
cargo test --offline --locked -p snix-castore -p snix-eval -p snix-serde -p snix-store -p snix-glue \
  -p snix-build -p snix-build-glue -p rnix-local-store -p nix-daemon -p rnix-cli --lib --bins
cargo test --offline --locked -p nix-compat --features "daemon serde"

# C++ Nix 実バイナリとのハッシュ差分テスト（14 項目）
CPPNIX_BIN=/path/to/cpp-nix/bin/nix cargo test --offline --locked -p rnix-cli --test rnix_cpp_hash_diff
```

各クレートの主要テスト内訳（Round 3 `--offline --locked` 実行結果）:

- `nix-compat --features "daemon serde"`: unit **1,790** + 統合 **30**（3 ignored）
- `snix-castore`: **333**（1 ignored）
- `snix-eval`: **372**（+ doc-test 1）
- `snix-serde`: **49**（+ doc-test 2）
- `snix-store`: **101**
- `snix-glue`: **19**
- `snix-build`: **46**
- `snix-build-glue`: unit **41**（`git_inproc` clean/dirty/packed v4/gitlink・80 ファイル並列テスト含む）+ `rnix_step4_builds` **4**
- `rnix-local-store`: **8**
- `nix-daemon`: unit **2** + `lowmem_local_store` **2** + `rnix_step6_daemon` **2**
- `rnix-cli`: unit **14**（`diagnostics::tests` 含む）+ `rnix_e2e_compat` **11** + C++ Nix 対照 `rnix_cpp_hash_diff` **14**（`diff_12` は旧 `2.31.2` のみ差分・現行 `2.35.6+1` とは完全一致）

> **注記**: `lowmem_local_store` / `rnix_step6_daemon` / `rnix_e2e_compat` などのサンドボックス統合テストを直接実行する場合は、`SNIX_BUILD_SANDBOX_SHELL` に `CONFIG_FEATURE_SH_STANDALONE=y` でビルドされた静的 `busybox` を指定してください。また実運用 NixOS マシン上での完全な上流 `nixpkgs` / `nixos` 評価および systemd・ブートローダの実切替検証には、`nixpkgs` チェックアウトと実 NixOS 環境が必要です。

---

## 出典・ライセンス

本プロジェクトは **Snix**（commit `995d39be5d902a49b74d8cf3cbac4354df4c516e`）をベースに構築されています。  
ライセンスは **GNU General Public License v3.0** です。詳細は [`LICENSE`](LICENSE) および [`PROVENANCE.md`](PROVENANCE.md) を参照してください。
