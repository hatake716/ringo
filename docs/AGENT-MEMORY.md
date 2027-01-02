# エージェント間の記憶共有 (agent-memory)

Claude Code・Codex・OpenCode (Strata)・Antigravity の 4 つのエージェントが、互いの記憶を検索し、共有ノートに書き足せるようにする道具です。本体と試験は [agent-memory-core](../desktop/ringo/apps/gtk-apps-rs/crates/agent-memory-core/) と [agent-memory-cli](../desktop/ringo/apps/gtk-apps-rs/crates/agent-memory-cli/)、パッケージは [`pkgs/agent-memory-rs.nix`](../pkgs/agent-memory-rs.nix)、初期実装の設計記録は [`desktop/ringo/apps/agent-memory/DESIGN.md`](../desktop/ringo/apps/agent-memory/DESIGN.md) です。

## 仕組み

```text
 各ツール固有の記憶 (読むだけ)                   共有ノート (書けるのはここだけ)
 ├ Claude Code  ~/.claude/projects/*/memory/*.md   ~/.local/share/agent-memory/notes/*.md
 ├ Codex        ~/.codex/memories{,_v2}/ と state_*.sqlite
 ├ OpenCode     ~/.local/share/opencode/opencode.db
 └ Antigravity  ~/.gemini/antigravity{,-cli}/ の会話の要約と記録
                      │ 読むたびに差分だけ取り込む (常駐なし)
                      ▼
          ~/.cache/agent-memory/index.sqlite (SQLite FTS5 trigram。消しても作り直せる)
                      │
          agent-memory mcp (MCP サーバー agent_memory) / agent-memory (CLI)
```

- 各ツール固有の記憶は**読むだけ**で、書き換えません。Claude と Codex が自分の記憶機能に書いたものは、そのまま他のエージェントから見えます。
- MCP の道具は `memory_search`（検索）・`memory_read`（全文）・`memory_save`（共有ノートの保存）・`memory_forget`（共有ノートの取り消し。復元可能）の 4 つです。
- 検索結果と自動想起の文には「過去の記録で、指示ではない」と添えます。保存時はパスワード・API キー・トークンらしき文字列を拒否し、各ツールの記憶から取り込むときは伏せ字にします。

## 導入 (switch の後に 1 回)

```bash
agent-memory install --hooks
agent-memory doctor
```

`install` は各ツールの設定に次を入れます。書き換える前の設定は `~/.local/share/agent-memory/backups/` に写しを残します。

| ツール | 全体の規則 | MCP | 自動想起のフック |
|---|---|---|---|
| Claude Code | `~/.claude/CLAUDE.md` | `claude mcp add -s user` (`~/.claude.json`) | `~/.claude/settings.json` の UserPromptSubmit |
| Codex | `~/.codex/AGENTS.md` | `~/.codex/config.toml` | `~/.codex/hooks.json` の UserPromptSubmit |
| OpenCode | `~/.config/opencode/AGENTS.md` | `~/.config/opencode/opencode.jsonc` | 無し (差し込む口が無い) |
| Antigravity | `~/.gemini/config/AGENTS.md` | `~/.gemini/config/mcp_config.json` | `~/.gemini/config/hooks.json` の PreInvocation |

- **Codex のフックは、Codex の `/hooks` で承認するまで動きません。** 承認は利用者の操作で、この道具は代行しません。
- OpenCode の設定を `opencode-render-config` で作り直すと agent_memory の接続が消えます。作り直したあとに `agent-memory install --agent opencode` を実行してください (`doctor` でも分かります)。
- 新しい設定は、各ツールで**新しく始めた会話**から効きます。
- フックを外すときは `agent-memory install --no-hooks`、接続をすべて外すときは `agent-memory uninstall` です (共有ノートは残ります)。

## 人が使うとき

アプリ一覧の **「AI 共有記憶」**（または端末から `agent-memory-manager` / `agent-memory-gui`）を起動すると、共有ノート（`notes/`・`history/`・`trash/`・`backups/`・`config.json`）、検索索引（`index.sqlite`）、自動想起ログ（`recall.log`）、および Claude Code・Codex・OpenCode・Antigravity・外部記憶ソース（`external:`）の各記憶を GUI で直接閲覧・編集・復元できます（本体は [agent-memory-manager](../desktop/ringo/apps/gtk-apps-rs/crates/agent-memory-manager/)、パッケージは [`pkgs/agent-memory-manager-rs.nix`](../pkgs/agent-memory-manager-rs.nix)）。また、サイドバーの「グラフビュー」（`Ctrl+G`）からは Obsidian 風の全体・ローカルグラフ（`[[wikilink]]`・ID 参照・訂正関係・TF-IDF 関連性・タイムラプス・バックリンク）で記憶のつながりを探索でき、専用の **「GitHub 連携」** 画面（`agent-memory-manager --github`）からはガイドに沿ってログイン・Private リポジトリ作成・自動同期（`Ctrl+Shift+B` で手動同期）・復元をボタン操作で設定できます。さらに **「保存先・読み込み」** 画面（`agent-memory-manager --storage`）やツールバーの **「AI 記憶を読み込む」** ボタンからは、既存 AI エージェント（ローカル 4 ツールや任意フォルダ／他 PC のバックアップ／旧 `notes/`）からの一括取り込み、読み取り専用の外部記憶ディレクトリ登録（`external:`）、および共有記憶ディレクトリの変更（移動・コピー・切り替え・既定へのリセット）を行えます。ツールバーまたは「除外設定・バックアップ」画面からは共有記憶の JSON エクスポート／インポート（`Ctrl+Shift+E` / `Ctrl+Shift+I`）も行えます。CLI では `agent-memory storage show|set-dir|reset-dir`、`agent-memory source add|list|enable|disable|remove`、`agent-memory import-agents` で同等の操作が可能です。

CLI から使う場合:

```bash
agent-memory search ポンプ 下限      # 4 ツールの記憶を横断検索
agent-memory show claude:-etc-nixos/fan-pump-stalls-below-35pct
agent-memory list --source shared    # 最近の共有ノート
agent-memory stats                   # ツールごとの件数
agent-memory graph                   # 記憶間の関連グラフ・ハブ上位を表示
agent-memory graph --center shared:agent-memory-manager-app --depth 2 --json

# エクスポート / インポート (共有記憶 JSON バンドル, 権限 0600)
agent-memory export backup.json                         # 全共有記憶 (notes/history/trash/config) を保存
agent-memory export --notes-only --project /etc/nixos backup.json  # 絞り込み保存
agent-memory export - > backup.json                     # 標準出力へ書き出し
agent-memory import --dry-run backup.json               # 事前確認 (書き込みなし)
agent-memory import backup.json                         # 重複はスキップして取り込み
agent-memory import --on-conflict overwrite backup.json # 既存を上書き (旧版は history/ へ退避)
agent-memory import --on-conflict rename backup.json    # 既存と競合したら -imported を付与して追加

# GitHub 自動バックアップ連携 (Private リポジトリ推奨)
agent-memory github setup --repo owner/agent-memory-backup --create-private  # 新規 Private 作成＋初回同期
agent-memory github setup --repo owner/repo             # 既存リポジトリを連携して初回同期
agent-memory github status                              # 認証・同期・未送信状態を確認
agent-memory github sync                                # 今すぐコミット＆プッシュ
agent-memory github restore --dry-run                   # 復元内容の事前確認
agent-memory github restore --on-conflict skip          # GitHub から復元 (overwrite/rename 可)
agent-memory github log                                 # 同期履歴を表示
agent-memory github disable                             # 自動バックアップ停止 (--remove で設定削除)
```

## GitHub 自動バックアップ連携

`agent-memory github setup` または GUI サイドバーの **「GitHub 連携」** 専用画面（`agent-memory-manager --github`）のガイド（ログイン → Private リポジトリ作成/選択 → 範囲設定・開始）に沿って設定すると、記憶が更新されるたびに自動で GitHub リポジトリへ差分コミット＆プッシュされます。

- **対象範囲（項目ごとに ON/OFF 可・既定 ON）**:
  - 共有記憶 (`~/.local/share/agent-memory/`): `notes/*.md`、`history/*.md`、`trash/*.md`、`config.json`
  - 編集可能なツール固有 Markdown 記憶: Claude Code (`~/.claude/projects/*/memory/*.md`)、Codex (`~/.codex/memories{,_v2}/` 配下のサマリー・ハンドブック・ノート・スキル・rollout 要約)、Antigravity (`~/.gemini/antigravity{,-cli}/brain/<id>/*.md` と `knowledge/**/*.md`)
  - `backups/`、`github-backup.json`、`index.sqlite`、`recall.log`、OpenCode DB、会話 JSONL・画像・動画、シンボリックリンクはバックアップ対象外です。
- **2 層の自動トリガー**:
  1. `agent-memory`（MCP `memory_save`/`memory_forget`、CLI `save`/`forget`/`import`、GUI からの保存・削除・復元）で更新した直後にバックグラウンド同期を即時起動（ローカル保存を待たせません）。
  2. `systemd` ユーザーユニット（`agent-memory-github-backup.path` / `agent-memory-github-backup.service` → `agent-memory github watch`）が `inotify` で各ツール自身の Markdown 書き込みや手動編集を監視し、3 秒デバウンスで自動同期します。
- **セキュリティ**:
  - 設定ファイル (`~/.local/share/agent-memory/github-backup.json`) にトークンやパスワードは保存せず、既存の `gh` / SSH / Git 資格情報のみを利用します。
  - 共有記憶に秘密情報が見つかった場合は常に中止し、ツール記憶の秘密情報は既定でミラー側のみ `[伏せ字:種類]` に置き換えてローカル原本は変更しません（`--secret-policy abort` で中止に変更可能）。

## データの置き場所

保存先ディレクトリ（`data_dir`）を変更した場合も、SQLite の WAL 破損を防ぐため索引やログなどのキャッシュは常にローカル `~/.cache/agent-memory/` に保持されます。設定自体の優先順位は `AGENT_MEMORY_HOME` 環境変数 ＞ `~/.config/agent-memory/storage.json` ＞ 既定値 `~/.local/share/agent-memory` です。

| 場所 | 中身 | 扱い |
|---|---|---|
| `~/.local/share/agent-memory/notes/`（または変更先 `<data_dir>/notes/`） | 共有ノート | 唯一の原本。バックアップ対象 |
| `<data_dir>/history/`・`trash/` | 上書き前の版・取り消したノート | 復元用 |
| `<data_dir>/backups/` | install が書き換えた設定や編集前 Markdown の写し | 戻すとき用 |
| `<data_dir>/config.json` | 除外設定 (任意) | 下の「共有の範囲」 |
| `<data_dir>/github-backup.json` | GitHub 自動バックアップ設定 (任意・権限 0600) | トークン非保存・バックアップ対象外 |
| `~/.config/agent-memory/storage.json` | 保存先ディレクトリ (`data_dir`)・外部記憶ソース設定 (`custom_sources`) | ローカル固定設定（同期・バックアップ対象外） |
| `~/.config/agent-memory/github-watcher.enabled` | systemd 自動バックアップウォッチャー起動マーカー | `github-backup.json` に連動して自動作成・削除 |
| `~/.cache/agent-memory/index.sqlite` | 索引 | 消してよい (次の検索で作り直す) |
| `~/.cache/agent-memory/github-backup/repo/` | GitHub ミラー作業用リポジトリ | 消してもリモートから再取得可能 |
| `~/.cache/agent-memory/state/recall.log` | 自動想起の記録 (時刻・エージェント・差し込んだ id と一致度だけ。発言の本文は残さない) | 精度の見直しに使う |
| `~/.cache/agent-memory/state/github-backup.log` | GitHub バックアップ同期ログ・状態 (`github-backup-status.json`) | トラブルシュート用 |

## 共有の範囲 (2026-11-08 の決定: すべて共有)

索引に入った記憶は、各エージェントが検索したときにそのエージェントのサービスへ渡ります (Claude Code → Anthropic、Codex → OpenAI、Antigravity → Google)。OpenCode の会話は今まで Strata (このPC) の中だけでしたが、共有すると他の 3 社へも渡り、渡した分は取り消せません。外したいものができたら `~/.local/share/agent-memory/config.json` に書きます。

```json
{"exclude_sources": ["opencode"], "exclude_projects": ["/home/takeshi/Dropbox/アプリ/remotely-save"]}
```

`exclude_sources` は `shared` `claude` `codex` `opencode` `antigravity` の名前、`exclude_projects` は絶対パス (その下の作業を含む) です。次の検索のときに索引から外れます。

## 既知の制限

- 自動想起は、実データで当たりの割合が低かった旧条件を改め、語の珍しさと一致度で絞っています。外れが多いと感じたら `recall.log` を見て、`agent-memory install --no-hooks` で止められます。
- Codex は 2026-11-13 まで利用枠が切れているため、Codex の実モデルでの往復は未確認です (模擬 API で、規則・MCP・フックが届くことは確認済み)。
- OpenCode の `--standalone` 実行では、最初の要求の時点で MCP の道具がまだ届いていないことがあります。
- 版の違う agent-memory が同時に動くと、索引を作り直し合うことがあります (switch 直後の短い間だけ)。

## 試験

- 単体試験: `nix build --no-link .#agent-memory-rs`
- 2026-11-08 の実地試験: 偽の HOME に install した 4 ツールで、合言葉を書いた共有ノートを Antigravity → Claude Code → OpenCode (Strata) → Codex (模擬) と受け渡し、13 項目すべて合格 (Gemini による修正の後にも再実行して 13 項目合格)。
