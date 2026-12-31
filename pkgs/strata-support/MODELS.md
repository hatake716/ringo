# Strata 0.2.47 現行モデル・構成リファレンス

## 現行モデル

`strata.service` は既定の Qwen4-35B-A3B GSQ-RCO-Q4_K_S（`qwen4_q4_k_s`）、Qwen4-35B-A3B Enpitsu-JA v2.1（`qwen4_enpitsu_ja`）、Meta Muse-Glimmer 1.5 30B GSQ-RCO-IQ3_S（`muse_glimmer_iq3_s`）の 3 モデルを切り替えて使用します。同時に読み込むモデルは 1 つです。Python サーバーは v0.2.47 向けの Control 0.1.99 です。ソースは `~/.local/share/strata/source`（実体は `~/src/Strata-0.2.47/terminal`）で、選択状態は `~/.config/strata/selected-model.json` に保存されます。旧 Qwen4 Balanced v3 / Qwen3.8 v31 / Compact / Ultra およびその他のモデル実装（Inkling / GLM / Gyro / Swift / Clover / LLM-jp / DeepSeek / Qwen3.6 / Qwen3.8 Dense / ZLUDA）はすべて削除済みです。

| モデル ID | API モデル名 | 設定ファイル（`~/.local/share/strata/source/` 直下） | エンジン・実行方式 | 入力対応 | 主な設定 |
|---|---|---|---|---|---|
| `qwen4_q4_k_s`（既定） | `qwen4-35b-a3b-gsq-rco-q4_k_s` | `strata-qwen4-35b-a3b-gsq-rco-q4_k_s.json` | `q4-lite/strata` 0.1.99（HIP、gfx1101）＋ CPU Vision | テキスト・CPU画像 | 524,288 トークン、2 GPU `layer-split 19`（VM 時は ASUS 1 枚 `--kv-grow`）、共有 Q8_0 PLE、KV `int8`（VRAM 常駐 131,072）、`--mtp .../mtp-rt-blk40 --spec 4` |
| `qwen4_enpitsu_ja` | `qwen4-35b-a3b-enpitsu-ja-v2.1` | `strata-qwen4-35b-a3b-enpitsu-ja.json` | `q4-lite/strata` 0.1.99（HIP、gfx1101）＋ CPU Vision | テキスト・CPU画像 | 524,288 トークン、2 GPU `layer-split 18`（VM 時は ASUS 1 枚 `--kv-grow`）、共有 Q8_0 PLE、KV `int8`（VRAM 常駐 131,072）、`--mtp .../mtp-rt-blk40 --spec 4` |
| `muse_glimmer_iq3_s` | `glimmer-gsq-rco-iq3_s` | `strata-glimmer-gsq-rco-iq3_s.json` | `glimmer/strata-glimmer` 0.1.99（HIP、gfx1101）＋内蔵 Vision | テキスト・GPU画像（VM 時 CPU 画像） | 524,288 トークン（`--elastic 1 --kv-init 16384`）、2 GPU `--split-layer 30`（VM 時は ASUS 1 枚 131,072 `--elastic 1 --prefill-chunk 1024` + `GLIMMER_IQ_REPACK=0`）、KV/SWA `q8_0`、Dec 23 DFlash-2 + Q8_0 mmproj（`--vision-mode gpu --mmproj-ram 0`） |

### Qwen4 GSQ-RCO-Q4_K_S（既定）

ISTA-DASLab の `Qwen4-35B-A3B-GSQ-RCO-Q4_K_S-00001-of-00002.gguf`（`20,924,383,520` バイト、4.5 bpw、HF リビジョン `fb2076cf`）と `mmproj-Qwen4-35B-A3B-BF16.gguf`（`902,822,048` バイト）、および Balanced v3 と共有する `Qwen4-35B-A3B-PLE-Q8_0.gguf`（`21,760,423,792` バイト）を使用し、[`restore-qwen4-q4-k-s.py`](restore-qwen4-q4-k-s.py) で `~/.local/share/strata/models/qwen4-35b-a3b/gguf/gsq-rco-q4_k_s/`（`trunk40-GSQ-RCO-Q4_K_S.gguf` `20,437,597,504` B、`pack/`、`mtp-rt-blk40/`、`expert-profile-40x256.bin`）を準備します。OpenCode では `strata/qwen4_q4_k_s` を選択します。[測定条件と結果](qwen4-q4-k-s/benchmark.json)

通常時は ASUS（`0000:06:00.0`、層 0–18）と ASRock（`0000:0b:00.0`、層 19–39）に `--layer-split 19`・`--pipeline-windows 2`・`--trim-stage-weights` で分割し、**10,240 個すべてのエキスパート（100%）を VRAM 常駐**させます。KV は `int8`（VRAM 常駐 `--kv-resident 131072`）、チャンク `--prefill 4096`、`--ple-io direct --ple-row-cache 16777216`、GGUF 内蔵 `blk.40` 由来の `--mtp .../mtp-rt-blk40 --spec 4 --spec-min-p 0.5` と CPU Vision（`strata-vision` / 8 スレッド / `max_tokens 300`）を使用します。

Strata 0.2.32 / HIP 0.1.81 の実機測定（`MemoryHigh=42G` / `MemoryMax=44G`、`--layer-split 19 --kv-resident 131072 --spec 4` + Vision）では、READY 14.044 秒、空き VRAM ASUS 4,214 MiB / ASRock 2,634 MiB、RSS 29.149 GiB（HWM 29.209 GiB）、短文生成 75.9–97.1 tok/s、1.6K 時 158.3 tok/s、6.3K 入力 1,420.7 tok/s・生成 143.8 tok/s、140,272 トークンの長文入力 2,652.0 tok/s・生成 87.0 tok/s、追質問の 140,293 トークン再利用で生成 96.1 tok/s（前後とも埋込コード全件正答）、実画像入力テスト（赤円・青四角の位置認識）で 140.6 tok/s 正答を確認しました。Windows VM 時の ASUS 1 枚フォールバック（`win11-topology.py`、`--kv-grow --vram-reserve-mib 1536 --prefill auto --spec 2`）では READY 11.776 秒、空き VRAM 1,536 MiB、RSS 22.614 GiB、生成 51.2–54.2 tok/s、6.3K 入力 1,223.9 tok/s（2K/10K 埋込コード全件正答）を記録しました。[全ケースの比較記録](qwen4-q4-k-s/benchmark.json)

### Qwen4 Enpitsu-JA v2.1（日本語特化・Unbound v1.4 ベース）

`yasono-enpitsu/Qwen4-35B-A3B-Enpitsu-JA` v2.1 の `Qwen4-35B-A3B-Enpitsu-JA-v2.1-Q4_K_M-00001-of-00002.gguf`（`23,984,939,136` バイト、HF リビジョン `2745f680`）と v2.1 用 `mmproj-BF16.gguf`（`902,822,592` バイト）、および Unbound v1.4 Q8_0 PLE と SHA-256 完全一致を確認済みの共有 `Qwen4-35B-A3B-PLE-Q8_0.gguf`（`21,760,423,792` バイト）を使用し、[`restore-qwen4-enpitsu-ja.py`](restore-qwen4-enpitsu-ja.py) で `~/.local/share/strata/models/qwen4-35b-a3b/gguf/enpitsu-ja-v2.1/`（`trunk40-Enpitsu-JA-v2.1-Q4_K_M.gguf` `23,498,153,120` B、`pack/`、`mtp-rt-blk40/`、`expert-profile-40x256.bin`）を準備します。OpenCode では `strata/qwen4_enpitsu_ja` を選択します。[測定条件と結果](qwen4-enpitsu-ja/benchmark.json)

`Q4_K_M` は前段層の量子化精度が高く本体が 23.50 GB あるため、実機スイープ比較の結果、ASUS（`0000:06:00.0`、層 0–17、4,608 エキスパート / 9.21 GiB）と ASRock（`0000:0b:00.0`、層 18–39、5,632 エキスパート / 9.79 GiB）に `--layer-split 18`・`--pipeline-windows 2`・`--trim-stage-weights` で分割する構成を採用しました。**10,240 個すべてのエキスパート（100%）を VRAM 常駐**させたまま、両 GPU の空き VRAM を均衡させています（`split 19` だと表示側 ASUS に偏る）。KV は `int8`（VRAM 常駐 `--kv-resident 131072`）、チャンク `--prefill 4096`、`--ple-io direct --ple-row-cache 16777216`、GGUF 内蔵 `blk.40` 由来の `--mtp .../mtp-rt-blk40 --spec 4 --spec-min-p 0.5`（native `Q4_0/Q4_0`）と CPU Vision（`strata-vision` / 8 スレッド / `max_tokens 300`）を使用します。

Strata 0.2.32 / HIP 0.1.81 の実機測定（`MemoryHigh=42G` / `MemoryMax=44G`、`--layer-split 18 --kv-resident 131072 --spec 4` + Vision）では、READY 15.304 秒、エンジン空き VRAM ASUS 2,508 MiB / ASRock 1,428 MiB（sysfs 残 1,251 / 1,327 MiB）、RSS 30.544 GiB（HWM 30.887 GiB）、日本語短文 72.4 tok/s、Python コード生成 156.5 tok/s（MTP 採択 44/54）、3.1K 入力 1,131.1 tok/s・生成 128.5 tok/s、13.8K 入力 1,962.3 tok/s・生成 126.0 tok/s、275,927 トークン長文入力 2,642.7 tok/s・生成 88.3 tok/s、275,958 トークン再利用の追質問で生成 82.7 tok/s（3K/14K/276K/追質問すべて埋込コード全件正答）、実画像入力テスト（赤円・青四角の位置認識）で 101.5 tok/s 日本語正答、思考モード（`high`）153.0 tok/s 正答、ツール呼び出し 150.4 tok/s 正答を確認しました。Windows VM 時の ASUS 1 枚フォールバック（`win11-topology.py`、`--kv-grow --vram-reserve-mib 1536 --prefill auto --spec 2`）では READY 12.782 秒、空き VRAM 1,686 MiB、RSS 24.808 GiB、13.8K 入力 1,470.1 tok/s・生成 48.1–53.9 tok/s を記録しました。[全ケースの比較記録](qwen4-enpitsu-ja/benchmark.json)

### Meta Muse-Glimmer 1.5 30B GSQ-RCO-IQ3_S（`muse_glimmer_iq3_s`）

ISTA-DASLab の `Muse-Glimmer-1.5-30B-GSQ-RCO-IQ3_S.gguf`（`13,442,362,880` バイト、HF リビジョン `910b6e20`）、Dec 23 改訂版 `dflash-Muse-Glimmer-1.5-30B-Q4_K.gguf`（`1,883,988,992` バイト）、`mmproj-Muse-Glimmer-1.5-30B-Q8_0.gguf`（`2,055,298,080` バイト）を使用し、[`restore-muse-glimmer-iq3-s.py`](restore-muse-glimmer-iq3-s.py) で `~/.local/share/strata/models/glimmer/` と `~/.local/share/strata/packs/glimmer-gsq-rco-iq3_s/tokenizer/` を準備します。OpenCode では `strata/muse_glimmer_iq3_s` を選択します。[測定条件と結果](muse-glimmer-iq3-s/benchmark.json)

通常時は ASUS（`0000:06:00.0`）と ASRock（`0000:0b:00.0`）の 2 枚で `--gpus 2 --split-layer 30 --ctx 524288 --kv q8_0 --kv-swa q8_0 --host-selector 1 --elastic 1 --kv-init 16384 --vision-mode gpu --mmproj-ram 0` を使用し、全 52 層を VRAM へ収容して `222/222` IQ リパックと内蔵 zero-BLAS BF16 HIP 画像エンコーダーを有効化します。実機ベンチマーク（`gpu-perf-mode compute`、`temperature=1.0 top_p=0.95 top_k=64`、`chunk=4096` / `--draft-k 15`）では、READY 11.26 秒、待機空き VRAM ASUS 7.09 GiB / ASRock 6.33 GiB、RSS 3.42 GiB（静的 512K 時も ASUS 5.47 GiB / ASRock 2.40–4.80 GiB）、生成速度 日本語 33.7 tok/s・Python 89.1 tok/s・数学 123.0 tok/s・14K 入力 688.4 tok/s / 生成 60.7 tok/s、実画像テスト（`--vision-mode gpu --mmproj-ram 0`）で画像エンコード 2.63 秒（CPU AVX2 版 11.10 秒比 4.2 倍高速）・正答、長文ニードルテスト（125K / 320K / 320K プレフィックス再利用 319,718 tok キャッシュ一致）で全問正答・`--elastic 1` 拡張動作を確認しました。Windows VM 時の ASUS 1 枚フォールバック（`win11-topology.py`、`--gpus 1 --vision-mode cpu --host-selector 1 --ctx 131072 --kv q8_0 --kv-swa q8_0 --elastic 1 --kv-init 16384 --prefill-chunk 1024` + `GLIMMER_IQ_REPACK=0`）では、`cpu_ffn=0/0` と DFlash を維持したまま空き VRAM 2.41 GiB（115K 長文充填時も 1.80 GiB）、RSS 3.04 GiB、14K 入力 578.8 tok/s、コード 64.3 tok/s、数学 95.6 tok/s、115K ニードル全問正答を記録しました。[全ケースの比較記録](muse-glimmer-iq3-s/benchmark.json)

### 共通運用・Windows VM 共存・メモリ制限

- **デュアル GPU / Windows VM 共存**: 実行時に PCI アドレスと amdgpu の render node を確認します。ASRock（`0000:0b:00.0`）を Linux が使用できるときは ASUS（`0000:06:00.0`）と 2 枚で推論し、Windows が使用中または予約中は [`win11-topology.py`](win11-topology.py) が ASUS 1 枚構成へ自動切替し、Qwen4 系は `--layer-split` 等を外して `--vram-reserve-mib 1536 --prefill auto --spec 2 --kv-grow`、Muse-Glimmer 系は `GLIMMER_IQ_REPACK=0` ＋ `--gpus 1 --vision-mode cpu --ctx 131072 --elastic 1 --kv-init 16384 --prefill-chunk 1024` を適用します。無操作 300 秒で自動解放します。
- **メモリ制限**: `strata.service` はユーザー systemd drop-in（`~/.config/systemd/user/strata.service.d/60-memory-limit.conf`）で `MemoryHigh=42G`、`MemoryMax=44G`、`MemorySwapMax=0` に制限されています。
- **モデル表示設定**: `~/.config/strata/model-visibility.json` は `version: 1` の `{ "hidden": [] }` を保持します。OpenCode の設定生成（`opencode-render-config --live`）は `/strata/models` の `installed` / `visible` を読み、条件に合うモデルだけを出力します。
- **設定のバックアップ・復元**: 現行の設定 JSON 一式は `restore/strata/` に保存されており、手順は `restore/STRATA.md` を参照してください。
- **削除済みモデル**: Qwen4 Balanced v3（`qwen4_balanced`）および Qwen3.8-Flash-Next UD-IQ4_XS-v31（`iq4_xs_v31`）は 2026-12-19 に削除しました（旧記録・ベンチマーク・調整データは Git 履歴を参照）。

## このディレクトリ（`pkgs/strata-support/`）と Rust CLI の役割

| 分類 | 主なファイル | 用途 |
|---|---|---|
| Rust 製 CLI / ランチャー / 監視・エージェント MCP | `apps/strata-rs/`（`strata`, `strata-runtime`, `strata-server`, `strata-setup`, `strata-release-for-win11`, `strata-agent-mcp`, `opencode-render-config`, `strata-check`, `opencode-askpass`, `mcp-nixos`） | Python/Bash 常駐・起動ラッパー・設定生成・MCP サーバーを軽量ネイティブバイナリ化 |
| モデル検証・WebUI 起動 | `web-launch.py`, `model-switching.{py,js,css}`, `win11-topology.py`, `helper-topology.py`, `gpu-telemetry.py` | WebUI 起動とローカル拡張の注入、モデル設定・ハードウェア整合性検証 |
| WebUI 拡張・履歴・圧縮 | `chat-history.{py,js,css}`, `context-compaction.{py,js,css}`, `context-integration.py`, `workspace.{py,js,css}`, `system-profile.{py,js,css}`, `desktop-compat.{py,js}`, `mobile.{js,css}`, `data-transfer.js` | 会話履歴の SQLite 管理、コンテキスト圧縮、ワークスペース統合、モバイル表示 |
| ブラウザー連携・MCP 補助 | `browser-tools.py`, `mcp-rounds.py` | `strata-browser-mcp`（Playwright MCP 連携）および会話履歴 MCP ラウンド整理 |
| パッチ・HIP ビルド・校正表 | `resident-mlock-0.1.99.patch`, `runtime-compat-0.2.47.patch`, `build-hip-0.1.99.sh`, `build-q4-lite-0.1.99.sh`, `build-glimmer-0.1.99.sh`, `gfx1101-hipblaslt-100202.txt` | RX 7800 XT（`gfx1101`）用 HIP ビルド（0.1.99 / q4-lite main 0.1.99 / strata-glimmer 0.1.99）、常駐ロックパッチ、Python サーバー互換パッチ、hipBLASLt 校正表 |
| テスト・計測 | `test-*.py`, `test-*.js`, `benchmark-performance.py` | 単体テスト一式および稼働中 API の非破壊ベンチマークスクリプト |
