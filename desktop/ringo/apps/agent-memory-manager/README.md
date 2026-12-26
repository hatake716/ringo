# AI 共有記憶 (`agent-memory-manager`)

Claude Code・Codex・OpenCode・Antigravity の共有記憶 (`agent-memory`) および各ツール固有の記憶データを直接閲覧・編集する GTK4 / libadwaita デスクトップアプリケーションです。

## 起動方法

- アプリ一覧から **「AI 共有記憶」** を選択
- または端末から `agent-memory-manager`（別名 `agent-memory-gui`）を実行

```bash
agent-memory-manager               # GUI 起動
agent-memory-manager --stats       # 統計情報を JSON 出力
agent-memory-manager --self-check  # 画面を開かずに CSS・アイコン・データ層を検査
```

## 対応する記憶データと操作

### 1. 共有記憶（`agent-memory` が書く場所）
- `/home/takeshi/.local/share/agent-memory/notes/<name>.md`: 共有ノート原本の一覧・新規作成・フォーム/Raw Markdown 編集・ゴミ箱移動 (`memory_forget`)
- `/home/takeshi/.local/share/agent-memory/history/`: 上書き前の版の閲覧・現在版との Diff 比較・復元・削除
- `/home/takeshi/.local/share/agent-memory/trash/`: 取り消したノートの理由・日時・本文確認・元の共有ノートへの復元・完全削除
- `/home/takeshi/.local/share/agent-memory/backups/`: `install` が書き換えた各ツール設定や Markdown 直接編集前の写しの閲覧・Diff 比較・復元
- `/home/takeshi/.local/share/agent-memory/config.json`: 除外ソース (`exclude_sources`) と除外プロジェクト (`exclude_projects`) の編集・リセット
- **グラフビュー (`Ctrl+G`)**: 共有ノート・各 AI の記憶間の `[[wikilink]]`・明示 ID 参照・訂正関係 (`corrects`)・相対 Markdown リンクおよび TF-IDF 関連性をインタラクティブに可視化（全体／ローカルグラフ切替、フィルター・色分けグループ・表示・物理演算パネル、タイムラプス再生、バックリンク／訂正関係インスペクター）
- 共有記憶のエクスポート / インポート: ツールバー（`Ctrl+Shift+E` / `Ctrl+Shift+I`）または「除外設定・バックアップ」画面から、`notes/`・`history/`・`trash/`・`config.json` を `agent-memory-export` v1 JSON（権限 `0600`）として書き出し、事前プレビュー・重複処理（スキップ／上書き／別名追加）・秘密情報・SHA-1 整合性チェック付きで取り込み可能
- `/home/takeshi/.cache/agent-memory/index.sqlite`: 統計の確認・差分更新・強制再構築・削除再生成、および 4 ツールの接続診断 (`doctor` / `install`)
- `/home/takeshi/.cache/agent-memory/state/recall.log`: 自動想起ログの閲覧・注入された記憶 ID へのジャンプ・ログのクリア

### 2. 各ツール固有の記憶
- **Claude Code** (`/home/takeshi/.claude/projects/<プロジェクト>/memory/*.md`): プロジェクト別一覧、`MEMORY.md` を含む全 Markdown の直接編集・新規作成・削除・共有ノートへの複製/訂正作成
- **Codex** (`/home/takeshi/.codex/memories_v2/`, `/home/takeshi/.codex/memories/`, `state_*.sqlite`): `memory_summary.md`・`MEMORY.md`・`rollout_summaries/*.md`・`notes/*.md`・`skills/*/SKILL.md` の直接編集と新規指示メモ作成、および `state_*.sqlite` 未要約スレッドの閲覧
- **OpenCode** (`/home/takeshi/.local/share/opencode/opencode.db`): 会話の要約（依頼・引き継ぎ要約・応答）および `session_message` 全履歴の閲覧・共有ノート作成
- **Antigravity** (`/home/takeshi/.gemini/antigravity/`, `/home/takeshi/.gemini/antigravity-cli/`): `conversation_summaries.db` と `brain/<会話ID>/.system_generated/logs/` の会話記録閲覧、および `brain/<会話ID>/*.md`・`knowledge/**/*.md` の直接編集
