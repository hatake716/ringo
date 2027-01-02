//! `agent-memory` コマンドライン入口 (Rust 製、非 GTK)。

mod hook;
mod mcp;

use std::io::{self, Read};
use std::path::Path;
use std::process::ExitCode;

use agent_memory_core::adapters::{self, project_key, SOURCE_ORDER};
use agent_memory_core::agent_import::{
    import_agent_memories, scan_directory_agent_memories, scan_local_agent_memories,
    AgentImportOptions, ImportSecretPolicy,
};
use agent_memory_core::github::{self, RestoreOptions, SyncOptions, ToolSecretPolicy};
use agent_memory_core::graph::{GraphBuildOptions, GraphData, GraphEdge, GraphNode};
use agent_memory_core::index::{load_config, Index};
use agent_memory_core::install::{Wiring, AGENTS};
use agent_memory_core::notes;
use agent_memory_core::paths::{AppError, Paths};
use agent_memory_core::recall;
use agent_memory_core::storage::{
    add_custom_source, change_data_dir, custom_source_capabilities, get_storage_info,
    list_custom_sources, remove_custom_source, set_custom_source_enabled, CustomSourceFormat,
    StorageMigrationMode,
};
use agent_memory_core::transfer::{self, ConflictPolicy, ExportOptions, ImportOptions};

fn print_help() {
    println!(
        "usage: agent-memory [-h] [--version] {{search,show,list,save,forget,export,import,import-agents,storage,source,github,graph,stats,reindex,mcp,hook,recall,install,uninstall,doctor}} ...\n\n\
         このPCのエージェント間で記憶を共有する道具\n\n\
         commands:\n\
           search         記憶を検索する\n\
           show           記憶の全文を表示する\n\
           list           最近の記憶を一覧表示する\n\
           save           共有ノートを保存する\n\
           forget         共有ノートを取り消す\n\
           export         共有記憶を JSON ファイルへエクスポートする\n\
           import         エクスポートした記憶データをインポートする\n\
           import-agents  既存 AI エージェント記憶・外部フォルダを共有ノートへ取り込む\n\
           storage        共有記憶の保存先ディレクトリを確認・変更する\n\
           source         外部・カスタム AI 記憶ディレクトリを登録・管理する\n\
           github         GitHub 自動バックアップの設定・同期・復元・監視\n\
           graph          記憶の関連グラフを表示・出力する\n\
           stats          索引の統計を表示する\n\
           reindex        索引を更新する\n\
           mcp            MCP サーバーを起動する\n\
           hook           フックを実行する\n\
           recall         発言から関連する記憶を選ぶ\n\
           install        各エージェントの設定へ接続する\n\
           uninstall      各エージェントの設定から接続を外す\n\
           doctor         接続と索引の状態を点検する"
    );
}

fn require_val(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    if *i + 1 >= args.len() {
        return Err(format!("{flag} に値が必要です"));
    }
    *i += 1;
    Ok(args[*i].clone())
}

fn store_exists(source: &str, paths: &Paths) -> bool {
    let home = &paths.home;
    match source {
        "shared" => paths.notes().exists(),
        "claude" => home.join(".claude/projects").exists(),
        "codex" => home.join(".codex/memories").exists() || home.join(".codex/memories_v2").exists(),
        "opencode" => home.join(".local/share/opencode/opencode.db").exists(),
        "antigravity" => {
            home.join(".gemini/antigravity").exists()
                || home.join(".gemini/antigravity-cli").exists()
        }
        "external" => list_custom_sources(paths)
            .map(|list| {
                list.iter()
                    .any(|s| s.enabled && custom_source_capabilities(s).contains_key("external"))
            })
            .unwrap_or(false),
        _ => false,
    }
}

fn cmd_search(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut query_parts = Vec::new();
    let mut limit: usize = 8;
    let mut source: Option<String> = None;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" => {
                let v = require_val(args, &mut i, "--limit").map_err(AppError::Note)?;
                limit = v
                    .parse::<usize>()
                    .map_err(|_| AppError::Note(format!("--limit が不正です: {v}")))?;
            }
            "--source" => {
                source = Some(require_val(args, &mut i, "--source").map_err(AppError::Note)?);
            }
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: agent-memory search [--limit N] [--source SOURCE] [--json] query...");
                return Ok(0);
            }
            other => query_parts.push(other.to_string()),
        }
        i += 1;
    }
    if query_parts.is_empty() {
        eprintln!("検索語を指定してください");
        return Ok(2);
    }
    let query = query_parts.join(" ");
    let cfg = load_config(paths)?;
    let excluded: Vec<&str> = SOURCE_ORDER
        .iter()
        .copied()
        .filter(|s| cfg.exclude_sources.contains(*s))
        .collect();
    let idx = Index::open(paths)?;
    idx.refresh(false, true)?;
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let home = paths.home.to_string_lossy();
    let proj_keys: Vec<String> = recall::project_keys_for(&cwd, &home)
        .into_iter()
        .map(|k| project_key(&k))
        .collect();
    let src_arr: Option<[&str; 1]> = source.as_deref().map(|s| [s]);
    let hits = idx.search(
        &query,
        limit,
        src_arr.as_ref().map(|a| a.as_slice()),
        &excluded,
        &proj_keys,
    );
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&hits).unwrap_or_else(|_| "[]".into())
        );
    } else {
        println!("{}", mcp::format_hits(&hits, false));
    }
    Ok(0)
}

fn cmd_show(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut id: Option<String> = None;
    let mut offset: usize = 0;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--offset" => {
                let v = require_val(args, &mut i, "--offset").map_err(AppError::Note)?;
                offset = v
                    .parse::<usize>()
                    .map_err(|_| AppError::Note(format!("--offset が不正です: {v}")))?;
            }
            "-h" | "--help" => {
                println!("usage: agent-memory show [--offset N] id");
                return Ok(0);
            }
            other => {
                if id.is_none() {
                    id = Some(other.to_string());
                }
            }
        }
        i += 1;
    }
    let Some(doc_id) = id else {
        eprintln!("記憶の id を指定してください");
        return Ok(2);
    };
    let idx = Index::open(paths)?;
    idx.refresh(false, true)?;
    let Some(doc) = idx.get(&doc_id) else {
        eprintln!("記憶が見つかりません: {doc_id}");
        return Ok(1);
    };
    println!("{}", mcp::format_doc(&doc, offset));
    Ok(0)
}

fn cmd_list(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut limit: usize = 20;
    let mut source: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" => {
                let v = require_val(args, &mut i, "--limit").map_err(AppError::Note)?;
                limit = v
                    .parse::<usize>()
                    .map_err(|_| AppError::Note(format!("--limit が不正です: {v}")))?;
            }
            "--source" => {
                source = Some(require_val(args, &mut i, "--source").map_err(AppError::Note)?);
            }
            "-h" | "--help" => {
                println!("usage: agent-memory list [--limit N] [--source SOURCE]");
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
        i += 1;
    }
    let idx = Index::open(paths)?;
    idx.refresh(false, true)?;
    let src_arr: Option<[&str; 1]> = source.as_deref().map(|s| [s]);
    let hits = idx.recent(limit, src_arr.as_ref().map(|a| a.as_slice()));
    println!("{}", mcp::format_hits(&hits, true));
    Ok(0)
}

fn cmd_save(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut note_type = "project".to_string();
    let mut project: Option<String> = None;
    let mut corrects = Vec::new();
    let mut agent = "unknown".to_string();
    let mut body: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" => name = Some(require_val(args, &mut i, "--name").map_err(AppError::Note)?),
            "--description" => {
                description = Some(require_val(args, &mut i, "--description").map_err(AppError::Note)?)
            }
            "--type" => note_type = require_val(args, &mut i, "--type").map_err(AppError::Note)?,
            "--project" => {
                project = Some(require_val(args, &mut i, "--project").map_err(AppError::Note)?)
            }
            "--corrects" => {
                corrects.push(require_val(args, &mut i, "--corrects").map_err(AppError::Note)?)
            }
            "--agent" => agent = require_val(args, &mut i, "--agent").map_err(AppError::Note)?,
            "--body" => body = Some(require_val(args, &mut i, "--body").map_err(AppError::Note)?),
            "-h" | "--help" => {
                println!("usage: agent-memory save --name NAME --description DESC [--type T] [--project P] [--corrects ID] [--agent A] [--body TEXT]");
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
        i += 1;
    }
    let Some(name) = name else {
        return Err(AppError::Note("--name が必要です".into()));
    };
    let Some(description) = description else {
        return Err(AppError::Note("--description が必要です".into()));
    };
    let body_text = match body {
        Some(b) => b,
        None => {
            let mut buf = String::new();
            let _ = io::stdin().read_to_string(&mut buf);
            buf
        }
    };
    let proj = match project {
        Some(p) => p,
        None => {
            let cwd = std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            mcp::default_project(&cwd, &paths.home.to_string_lossy())
        }
    };
    let res = notes::save_note(
        paths,
        &name,
        &description,
        &body_text,
        &note_type,
        &proj,
        &agent,
        &corrects,
    )?;
    github::trigger_auto_backup(paths, &agent, &format!("save {}", res.id));
    println!("保存しました: {}", res.id);
    Ok(0)
}

fn cmd_forget(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut name: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut agent = "unknown".to_string();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--reason" => {
                reason = Some(require_val(args, &mut i, "--reason").map_err(AppError::Note)?)
            }
            "--agent" => agent = require_val(args, &mut i, "--agent").map_err(AppError::Note)?,
            "-h" | "--help" => {
                println!("usage: agent-memory forget name --reason REASON [--agent A]");
                return Ok(0);
            }
            other => {
                if name.is_none() {
                    name = Some(other.to_string());
                } else {
                    return Err(AppError::Note(format!("未知の引数です: {other}")));
                }
            }
        }
        i += 1;
    }
    let Some(name) = name else {
        return Err(AppError::Note("ノート名を指定してください".into()));
    };
    let Some(reason) = reason else {
        return Err(AppError::Note("--reason が必要です".into()));
    };
    let _archived = notes::forget_note(paths, &name, &reason, &agent)?;
    let stem = notes::normalize_name(&name)?;
    github::trigger_auto_backup(paths, &agent, &format!("forget shared:{stem}"));
    println!("取り消しました: shared:{stem}");
    Ok(0)
}

fn format_cat_counts(c: &transfer::CategoryImportCounts) -> String {
    format!(
        "追加 {} / 上書き {} / 別名 {} / 同一 {} / スキップ {}",
        c.added, c.overwritten, c.renamed, c.unchanged, c.skipped
    )
}

fn format_config_status(s: transfer::ConfigImportStatus) -> &'static str {
    match s {
        transfer::ConfigImportStatus::None => "なし",
        transfer::ConfigImportStatus::Imported => "取り込み",
        transfer::ConfigImportStatus::Unchanged => "同一",
        transfer::ConfigImportStatus::Skipped => "スキップ",
    }
}

fn cmd_export(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut output: Option<String> = None;
    let mut opts = ExportOptions::default();
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" | "--output" => {
                if output.is_some() {
                    return Err(AppError::Note("出力先は 1 つだけ指定してください".into()));
                }
                let flag = args[i].as_str();
                output = Some(require_val(args, &mut i, flag).map_err(AppError::Note)?);
            }
            "--notes-only" => {
                opts.include_notes = true;
                opts.include_history = false;
                opts.include_trash = false;
                opts.include_config = false;
            }
            "--no-history" => opts.include_history = false,
            "--no-trash" => opts.include_trash = false,
            "--no-config" => opts.include_config = false,
            "--note" => {
                let n = require_val(args, &mut i, "--note").map_err(AppError::Note)?;
                opts.note_names.push(n);
            }
            "--project" => {
                let p = require_val(args, &mut i, "--project").map_err(AppError::Note)?;
                opts.project_prefix = Some(p);
            }
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "usage: agent-memory export [-o PATH | OUTPUT_PATH] [--notes-only] [--no-history] [--no-trash] [--no-config] [--note NAME]... [--project PREFIX] [--json]"
                );
                return Ok(0);
            }
            other if other.starts_with('-') && other != "-" => {
                return Err(AppError::Note(format!("未知の引数です: {other}")));
            }
            other => {
                if output.is_some() {
                    return Err(AppError::Note("出力先は 1 つだけ指定してください".into()));
                }
                output = Some(other.to_string());
            }
        }
        i += 1;
    }

    let to_stdout = matches!(output.as_deref(), None | Some("-"));
    if to_stdout {
        let (json, _report) = transfer::export_to_json(paths, &opts)?;
        print!("{json}");
        return Ok(0);
    }

    let out_path = output.unwrap();
    let report = transfer::export_to_file(paths, Path::new(&out_path), &opts)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
        );
    } else {
        let cfg_str = if report.config_included {
            "あり"
        } else {
            "なし"
        };
        println!(
            "エクスポートしました: {} (共有ノート {} 件 / 変更履歴 {} 件 / ゴミ箱 {} 件 / 除外設定 {})",
            out_path, report.notes, report.history, report.trash, cfg_str
        );
    }
    Ok(0)
}

fn cmd_import(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut input: Option<String> = None;
    let mut opts = ImportOptions::default();
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--on-conflict" => {
                let v = require_val(args, &mut i, "--on-conflict").map_err(AppError::Note)?;
                opts.conflict = ConflictPolicy::parse_str(&v)?;
            }
            "--notes-only" => {
                opts.include_notes = true;
                opts.include_history = false;
                opts.include_trash = false;
                opts.include_config = false;
            }
            "--no-history" => opts.include_history = false,
            "--no-trash" => opts.include_trash = false,
            "--no-config" => opts.include_config = false,
            "--dry-run" => opts.dry_run = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "usage: agent-memory import INPUT_PATH [--on-conflict skip|overwrite|rename] [--notes-only] [--no-history] [--no-trash] [--no-config] [--dry-run] [--json]"
                );
                return Ok(0);
            }
            other if other.starts_with('-') && other != "-" => {
                return Err(AppError::Note(format!("未知の引数です: {other}")));
            }
            other => {
                if input.is_none() {
                    input = Some(other.to_string());
                } else {
                    return Err(AppError::Note("入力ファイルは 1 つだけ指定してください".into()));
                }
            }
        }
        i += 1;
    }

    let Some(in_path) = input else {
        return Err(AppError::Note(
            "インポートする JSON ファイルのパス (または標準入力 '-') を指定してください".into(),
        ));
    };

    let bundle = if in_path == "-" {
        let mut buf = String::new();
        io::stdin()
            .take(transfer::MAX_IMPORT_BYTES + 1)
            .read_to_string(&mut buf)
            .map_err(|e| AppError::Note(format!("標準入力を読めません: {e}")))?;
        transfer::parse_bundle_str(&buf)?
    } else {
        transfer::read_bundle_file(Path::new(&in_path))?
    };

    let report = transfer::import_bundle(paths, &bundle, &opts)?;
    if !opts.dry_run {
        let changed = report.notes.added
            + report.notes.overwritten
            + report.notes.renamed
            + report.history.added
            + report.history.overwritten
            + report.history.renamed
            + report.trash.added
            + report.trash.overwritten
            + report.trash.renamed
            + usize::from(report.config == transfer::ConfigImportStatus::Imported);
        if changed > 0 {
            github::trigger_auto_backup(paths, "import", "JSON インポート");
        }
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
        );
    } else {
        let heading = if report.dry_run {
            "インポート予定 (dry-run・書き込みなし):"
        } else {
            "インポート完了:"
        };
        println!("{heading}");
        println!("  共有ノート: {}", format_cat_counts(&report.notes));
        println!("  変更履歴:   {}", format_cat_counts(&report.history));
        println!("  ゴミ箱:     {}", format_cat_counts(&report.trash));
        println!("  除外設定:   {}", format_config_status(report.config));
        for (orig, new_stem) in &report.renamed_notes {
            println!("  別名保存: {orig} -> {new_stem}");
        }
        if let Some(total) = report.indexed_total {
            println!("  索引合計:   {total} 件");
        }
    }
    Ok(0)
}

fn cmd_import_agents(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut from_dir: Option<String> = None;
    let mut format = CustomSourceFormat::Auto;
    let mut sources = Vec::new();
    let mut kinds = Vec::new();
    let mut conflict = ConflictPolicy::Skip;
    let mut secret_policy = ImportSecretPolicy::Redact;
    let mut dry_run = false;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--from-dir" => {
                from_dir = Some(require_val(args, &mut i, "--from-dir").map_err(AppError::Note)?);
            }
            "--format" => {
                let v = require_val(args, &mut i, "--format").map_err(AppError::Note)?;
                format = CustomSourceFormat::parse_str(&v)?;
            }
            "--source" => {
                let s = require_val(args, &mut i, "--source").map_err(AppError::Note)?;
                if !SOURCE_ORDER.contains(&s.as_str()) {
                    return Err(AppError::Note(format!(
                        "未知のソースです: '{s}' ({})",
                        SOURCE_ORDER.join(" / ")
                    )));
                }
                sources.push(s);
            }
            "--kind" => {
                let k = require_val(args, &mut i, "--kind").map_err(AppError::Note)?;
                if !matches!(k.as_str(), "memory" | "summary" | "session" | "note") {
                    return Err(AppError::Note(format!(
                        "未知の種別です: '{k}' (memory / summary / session / note)"
                    )));
                }
                kinds.push(k);
            }
            "--on-conflict" => {
                let v = require_val(args, &mut i, "--on-conflict").map_err(AppError::Note)?;
                conflict = ConflictPolicy::parse_str(&v)?;
            }
            "--secret-policy" => {
                let v = require_val(args, &mut i, "--secret-policy").map_err(AppError::Note)?;
                secret_policy = ImportSecretPolicy::parse_str(&v)?;
            }
            "--dry-run" => dry_run = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "usage: agent-memory import-agents [--from-dir PATH] [--format auto|claude|codex|opencode|antigravity|markdown|home] [--source SRC]... [--kind memory|summary|session]... [--on-conflict skip|overwrite|rename] [--secret-policy redact|skip] [--dry-run] [--json]"
                );
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
        i += 1;
    }

    let scan = if let Some(ref dir) = from_dir {
        scan_directory_agent_memories(paths, Path::new(dir), format)?
    } else {
        scan_local_agent_memories(paths)?
    };

    let eff_kinds = if kinds.is_empty() {
        if scan.is_shared_archive {
            vec!["note".to_string()]
        } else {
            vec!["memory".to_string(), "summary".to_string()]
        }
    } else {
        kinds
    };

    let opts = AgentImportOptions {
        sources,
        kinds: eff_kinds,
        selected_doc_ids: None,
        conflict,
        secret_policy,
        dry_run,
        reindex: true,
    };
    let report = import_agent_memories(paths, &scan, &opts)?;
    if !dry_run && (report.added + report.overwritten + report.renamed > 0) {
        github::trigger_auto_backup(paths, "agent-import", "既存AI記憶の一括取り込み");
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "origin": scan.origin_label,
                "scanned_total": scan.candidates.len(),
                "report": report,
            }))
            .unwrap_or_else(|_| "{}".into())
        );
    } else {
        let heading = if report.dry_run {
            "AI 記憶取り込み予定 (dry-run・書き込みなし):"
        } else {
            "AI 記憶取り込み完了:"
        };
        println!("{heading}");
        println!("  スキャン元: {} (候補 {} 件)", scan.origin_label, scan.candidates.len());
        println!(
            "  結果: 追加 {} / 上書き {} / 別名 {} / 同一 {} / 競合スキップ {} / 秘密スキップ {} / 伏せ字 {}",
            report.added,
            report.overwritten,
            report.renamed,
            report.unchanged,
            report.skipped_conflict,
            report.skipped_secret,
            report.redacted,
        );
        for (orig, alt) in &report.renamed_notes {
            println!("  別名保存: {orig} -> {alt}");
        }
        if let Some(total) = report.indexed_total {
            println!("  索引合計: {total} 件");
        }
    }
    Ok(0)
}

fn print_storage_help() {
    println!(
        "usage: agent-memory storage <subcommand> [options]\n\n\
         共有記憶の保存先ディレクトリを確認・変更します（索引 index.sqlite はローカルキャッシュに保持）\n\n\
         subcommands:\n\
           show       現在の保存先と件数を表示\n\
           set-dir    保存先ディレクトリを変更・移行\n\
           reset-dir  既定ディレクトリ (~/.local/share/agent-memory) へ戻す"
    );
}

fn cmd_storage(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let Some(sub) = args.first().map(String::as_str) else {
        print_storage_help();
        return Ok(0);
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" => {
            print_storage_help();
            Ok(0)
        }
        "show" => {
            let mut as_json = false;
            for a in rest {
                match a.as_str() {
                    "--json" => as_json = true,
                    "-h" | "--help" => {
                        println!("usage: agent-memory storage show [--json]");
                        return Ok(0);
                    }
                    other => return Err(AppError::Config(format!("未知の引数です: {other}"))),
                }
            }
            let info = get_storage_info(paths);
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!("現在の保存先: {}", info.current_data_dir);
                println!("既定の保存先: {}", info.default_data_dir);
                println!("索引キャッシュ: {}", info.cache_dir);
                println!("設定ファイル: {}", info.storage_config_path);
                if info.overridden_by_env {
                    println!("注意: 環境変数 AGENT_MEMORY_HOME により上書きされています");
                }
                println!(
                    "保存データ: 共有ノート {} / 変更履歴 {} / ゴミ箱 {} / バックアップ {}",
                    info.counts.notes, info.counts.history, info.counts.trash, info.counts.backups
                );
                println!(
                    "登録済み外部ソース: {} 件 (有効 {} 件)",
                    info.custom_sources_count, info.enabled_custom_sources_count
                );
            }
            Ok(0)
        }
        "set-dir" | "reset-dir" => {
            let is_reset = sub == "reset-dir";
            let mut target: Option<String> = None;
            let mut mode = StorageMigrationMode::Move;
            let mut overwrite = false;
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--mode" => {
                        let v = require_val(rest, &mut i, "--mode").map_err(AppError::Config)?;
                        mode = StorageMigrationMode::parse_str(&v)?;
                    }
                    "--overwrite" => overwrite = true,
                    "--json" => as_json = true,
                    "-h" | "--help" => {
                        if is_reset {
                            println!("usage: agent-memory storage reset-dir [--mode move|copy|switch] [--overwrite] [--json]");
                        } else {
                            println!("usage: agent-memory storage set-dir PATH [--mode move|copy|switch] [--overwrite] [--json]");
                        }
                        return Ok(0);
                    }
                    other if other.starts_with('-') => {
                        return Err(AppError::Config(format!("未知の引数です: {other}")));
                    }
                    other => {
                        if is_reset || target.is_some() {
                            return Err(AppError::Config(format!("不要な引数です: {other}")));
                        }
                        target = Some(other.to_string());
                    }
                }
                i += 1;
            }
            if !is_reset && target.is_none() {
                return Err(AppError::Config("移行先ディレクトリを指定してください".into()));
            }
            let target_path = target.as_deref().map(Path::new);
            let (_new_paths, rep) = change_data_dir(paths, target_path, mode, overwrite)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!(
                    "保存先を変更しました: {} -> {} (モード: {}, 移行: {} 件, スキップ: {} 件, 元削除: {} 件)",
                    rep.old_data_dir,
                    rep.new_data_dir,
                    rep.mode.as_str(),
                    rep.migrated_files,
                    rep.skipped_existing,
                    rep.removed_source_files,
                );
                if rep.overridden_by_env {
                    println!("注意: 現在のプロセスでは AGENT_MEMORY_HOME が優先されています");
                }
            }
            Ok(0)
        }
        other => Err(AppError::Config(format!("未知のサブコマンドです: {other}"))),
    }
}

fn print_source_help() {
    println!(
        "usage: agent-memory source <subcommand> [options]\n\n\
         外部・カスタム AI 記憶ディレクトリを登録し、複製せずに検索・参照対象へ追加します\n\n\
         subcommands:\n\
           list     登録済み外部記憶ディレクトリを一覧表示\n\
           add      ディレクトリを登録して索引を更新\n\
           remove   登録を解除して索引を更新\n\
           enable   登録済みディレクトリを有効化\n\
           disable  登録済みディレクトリを無効化"
    );
}

fn cmd_source(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let Some(sub) = args.first().map(String::as_str) else {
        print_source_help();
        return Ok(0);
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" => {
            print_source_help();
            Ok(0)
        }
        "list" => {
            let mut as_json = false;
            for a in rest {
                match a.as_str() {
                    "--json" => as_json = true,
                    "-h" | "--help" => {
                        println!("usage: agent-memory source list [--json]");
                        return Ok(0);
                    }
                    other => return Err(AppError::Config(format!("未知の引数です: {other}"))),
                }
            }
            let list = list_custom_sources(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into())
                );
            } else if list.is_empty() {
                println!("登録済みの外部記憶ディレクトリはありません。");
            } else {
                for cs in list {
                    let st = if cs.enabled { "有効" } else { "無効" };
                    let ex = if Path::new(&cs.path).is_dir() {
                        ""
                    } else {
                        " [ディレクトリ不在]"
                    };
                    println!(
                        "- [{}] {} ({}, {}): {}{}",
                        cs.id,
                        cs.label,
                        cs.format.as_str(),
                        st,
                        cs.path,
                        ex
                    );
                }
            }
            Ok(0)
        }
        "add" => {
            let mut path_arg: Option<String> = None;
            let mut label = String::new();
            let mut format = CustomSourceFormat::Auto;
            let mut project = String::new();
            let mut as_json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--label" => label = require_val(rest, &mut i, "--label").map_err(AppError::Config)?,
                    "--format" => {
                        let v = require_val(rest, &mut i, "--format").map_err(AppError::Config)?;
                        format = CustomSourceFormat::parse_str(&v)?;
                    }
                    "--project" => {
                        project = require_val(rest, &mut i, "--project").map_err(AppError::Config)?;
                    }
                    "--json" => as_json = true,
                    "-h" | "--help" => {
                        println!("usage: agent-memory source add PATH [--label NAME] [--format auto|claude|codex|opencode|antigravity|markdown|home] [--project PATH] [--json]");
                        return Ok(0);
                    }
                    other if other.starts_with('-') => {
                        return Err(AppError::Config(format!("未知の引数です: {other}")));
                    }
                    other => {
                        if path_arg.is_some() {
                            return Err(AppError::Config("ディレクトリは 1 つだけ指定してください".into()));
                        }
                        path_arg = Some(other.to_string());
                    }
                }
                i += 1;
            }
            let Some(raw_p) = path_arg else {
                return Err(AppError::Config("追加するディレクトリパスを指定してください".into()));
            };
            let added = add_custom_source(paths, Path::new(&raw_p), &label, format, &project)?;
            let idx = Index::open(paths)?;
            idx.refresh(false, true)?;
            let total = idx.stats().total;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "added": added,
                        "indexed_total": total,
                    }))
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!(
                    "登録しました: [{}] {} ({}) -> {} (索引 {total} 件)",
                    added.id,
                    added.label,
                    added.format.as_str(),
                    added.path
                );
            }
            Ok(0)
        }
        "remove" | "enable" | "disable" => {
            let mut target: Option<String> = None;
            let mut as_json = false;
            for a in rest {
                match a.as_str() {
                    "--json" => as_json = true,
                    "-h" | "--help" => {
                        println!("usage: agent-memory source {sub} ID_OR_PATH [--json]");
                        return Ok(0);
                    }
                    other if other.starts_with('-') => {
                        return Err(AppError::Config(format!("未知の引数です: {other}")));
                    }
                    other => {
                        if target.is_some() {
                            return Err(AppError::Config("対象は 1 つだけ指定してください".into()));
                        }
                        target = Some(other.to_string());
                    }
                }
            }
            let Some(id_or_path) = target else {
                return Err(AppError::Config("登録 ID またはパスを指定してください".into()));
            };
            let item = match sub {
                "remove" => remove_custom_source(paths, &id_or_path)?,
                "enable" => set_custom_source_enabled(paths, &id_or_path, true)?,
                _ => set_custom_source_enabled(paths, &id_or_path, false)?,
            };
            let idx = Index::open(paths)?;
            idx.refresh(false, true)?;
            let total = idx.stats().total;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "action": sub,
                        "source": item,
                        "indexed_total": total,
                    }))
                    .unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!(
                    "{}しました: [{}] {} (索引 {total} 件)",
                    match sub {
                        "remove" => "解除",
                        "enable" => "有効化",
                        _ => "無効化",
                    },
                    item.id,
                    item.label
                );
            }
            Ok(0)
        }
        other => Err(AppError::Config(format!("未知のサブコマンドです: {other}"))),
    }
}

fn print_github_help() {
    println!(
        "usage: agent-memory github <subcommand> [options]\n\n\
         AI 共有記憶と編集可能なツール記憶を GitHub へ自動バックアップ・復元します\n\n\
         subcommands:\n\
           status    設定・認証・同期状態を表示\n\
           setup     連携設定を保存し初回バックアップを実行\n\
           sync      今すぐバックアップ (コミット・プッシュ)\n\
           restore   GitHub バックアップから記憶を復元\n\
           enable    自動バックアップを再開\n\
           disable   自動バックアップを停止 (--remove で設定削除)\n\
           log       同期ログを表示\n\
           watch     ファイル変更を監視して自動バックアップ (systemd 用)"
    );
}

fn is_default_user_paths() -> bool {
    std::env::var_os("AGENT_MEMORY_HOME").is_none_or(|v| v.is_empty())
        && std::env::var_os("AGENT_MEMORY_CACHE").is_none_or(|v| v.is_empty())
        && std::env::var_os("AGENT_MEMORY_SOURCES_HOME").is_none_or(|v| v.is_empty())
        && std::env::var_os("AGENT_MEMORY_DISABLE_SYSTEMD").is_none_or(|v| v.is_empty())
}

fn maybe_control_watcher_service(start: bool) {
    if !is_default_user_paths() {
        return;
    }
    let verb = if start { "start" } else { "stop" };
    let _ = std::process::Command::new("systemctl")
        .args(["--user", verb, "agent-memory-github-backup.service"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

fn cmd_github_status(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut as_json = false;
    for a in args {
        match a.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("usage: agent-memory github status [--json]");
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
    }
    let configured = paths.github_config().is_file();
    let cfg = github::load_github_config(paths)?;
    let st = github::read_github_status(paths);
    let env_info = github::check_github_env(paths, Some(&cfg));

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "configured": configured,
                "config_path": paths.github_config().to_string_lossy(),
                "config": cfg,
                "status": st,
                "env": env_info,
            }))
            .unwrap_or_else(|_| "{}".into())
        );
        return Ok(0);
    }

    println!(
        "設定ファイル: {} ({})",
        paths.github_config().display(),
        if configured { "あり" } else { "未作成" }
    );
    println!("有効:         {}", if cfg.enabled { "はい" } else { "いいえ" });
    println!("自動同期:     {}", if cfg.auto_backup { "有効" } else { "無効" });
    println!(
        "リポジトリ:   {}",
        if cfg.repo.is_empty() { "未設定" } else { &cfg.repo }
    );
    if !env_info.repo_resolved_url.is_empty() {
        println!("リモート URL: {}", env_info.repo_resolved_url);
    }
    if let Some(priv_flag) = env_info.repo_is_private {
        println!(
            "公開範囲:     {}",
            if priv_flag { "Private" } else { "Public (注意)" }
        );
    }
    if let Some(warn) = env_info.warning {
        println!("警告:         {warn}");
    }
    println!("ブランチ:     {}", cfg.branch);
    println!(
        "対象:         共有ノート={} / 履歴={} / ゴミ箱={} / 設定={} / Claude={} / Codex={} / Antigravity={}",
        cfg.include_shared_notes,
        cfg.include_history,
        cfg.include_trash,
        cfg.include_config,
        cfg.include_claude_md,
        cfg.include_codex_md,
        cfg.include_antigravity_md,
    );
    println!(
        "秘密情報方針: {} (ツール記憶)",
        cfg.tool_secret_policy.as_str()
    );
    println!(
        "Git/gh 環境:  git={} / gh={}",
        if env_info.git_available {
            &env_info.git_version
        } else {
            "なし"
        },
        if env_info.gh_authenticated {
            format!("認証済み ({})", env_info.gh_user)
        } else if env_info.gh_available {
            "未認証".into()
        } else {
            "なし".into()
        }
    );
    let st_label = if st.last_status.is_empty() {
        "未実行"
    } else {
        &st.last_status
    };
    println!(
        "最終状態:     {} (試行: {}, 成功: {}, 未送信: {})",
        st_label,
        if st.last_attempt_at.is_empty() { "—" } else { &st.last_attempt_at },
        if st.last_success_at.is_empty() { "—" } else { &st.last_success_at },
        st.pending_commits
    );
    if !st.last_commit.is_empty() {
        println!("最終コミット: {}", st.last_commit);
    }
    if !st.last_error.is_empty() {
        println!("直近エラー:   {}", st.last_error);
    }
    Ok(0)
}

fn cmd_github_setup(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut cfg = github::load_github_config(paths).unwrap_or_default();
    cfg.enabled = true;
    let mut repo_arg: Option<String> = None;
    let mut create_private = false;
    let mut description = "AI shared memory automatic backup (agent-memory)".to_string();
    let mut no_sync = false;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" => repo_arg = Some(require_val(args, &mut i, "--repo").map_err(AppError::Note)?),
            "--branch" => cfg.branch = require_val(args, &mut i, "--branch").map_err(AppError::Note)?,
            "--create-private" => create_private = true,
            "--description" => {
                description = require_val(args, &mut i, "--description").map_err(AppError::Note)?;
            }
            "--no-auto" => cfg.auto_backup = false,
            "--auto" => cfg.auto_backup = true,
            "--shared-only" => {
                cfg.include_claude_md = false;
                cfg.include_codex_md = false;
                cfg.include_antigravity_md = false;
            }
            "--no-history" => cfg.include_history = false,
            "--no-trash" => cfg.include_trash = false,
            "--no-config" => cfg.include_config = false,
            "--no-claude" => cfg.include_claude_md = false,
            "--no-codex" => cfg.include_codex_md = false,
            "--no-antigravity" => cfg.include_antigravity_md = false,
            "--secret-policy" => {
                let v = require_val(args, &mut i, "--secret-policy").map_err(AppError::Config)?;
                cfg.tool_secret_policy = ToolSecretPolicy::parse_str(&v)?;
            }
            "--debounce" => {
                let v = require_val(args, &mut i, "--debounce").map_err(AppError::Config)?;
                cfg.watch_debounce_secs = v
                    .parse::<u64>()
                    .map_err(|_| AppError::Config(format!("--debounce が不正です: {v}")))?;
            }
            "--no-sync" => no_sync = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "usage: agent-memory github setup --repo OWNER/REPO|URL [--branch main] [--create-private] [--description TEXT] [--no-auto] [--shared-only] [--no-history] [--no-trash] [--no-config] [--no-claude] [--no-codex] [--no-antigravity] [--secret-policy redact|abort] [--debounce SECS] [--no-sync] [--json]"
                );
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
        i += 1;
    }

    let raw_repo = match repo_arg {
        Some(r) => r,
        None if !cfg.repo.is_empty() => cfg.repo.clone(),
        None => return Err(AppError::Config("--repo を指定してください".into())),
    };

    if create_private {
        let (nwo, _url) = github::create_private_repo(&raw_repo, &description)?;
        cfg.repo = nwo;
    } else {
        cfg.repo = raw_repo;
    }

    let saved = github::save_github_config(paths, &cfg)?;
    let env_info = github::check_github_env(paths, Some(&saved));
    if !as_json {
        if let Some(ref w) = env_info.warning {
            eprintln!("{w}");
        }
    }

    let sync_rep = if no_sync {
        None
    } else {
        Some(github::sync_with_lock(
            paths,
            &SyncOptions {
                push: true,
                background: false,
                trigger: "setup".to_string(),
                reason: "初回バックアップ".to_string(),
            },
        )?)
    };

    maybe_control_watcher_service(saved.enabled && saved.auto_backup);

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "config": saved,
                "env": env_info,
                "sync": sync_rep,
            }))
            .unwrap_or_else(|_| "{}".into())
        );
    } else {
        println!(
            "GitHub バックアップを設定しました: {} ({})",
            saved.repo, saved.branch
        );
        if let Some(rep) = sync_rep {
            println!(
                "初回同期: コミット={} / プッシュ={} / ファイル={} 件 (伏せ字={} 件)",
                if rep.committed { "あり" } else { "変更なし" },
                if rep.pushed { "完了" } else { "なし" },
                rep.counts.total_files,
                rep.redacted_files,
            );
        }
    }
    Ok(0)
}

fn cmd_github_sync(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut opts = SyncOptions::default();
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--no-push" => opts.push = false,
            "--background" => opts.background = true,
            "--trigger" => {
                opts.trigger = require_val(args, &mut i, "--trigger").map_err(AppError::Note)?;
            }
            "--reason" => {
                opts.reason = require_val(args, &mut i, "--reason").map_err(AppError::Note)?;
            }
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "usage: agent-memory github sync [--no-push] [--background] [--trigger T] [--reason R] [--json]"
                );
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
        i += 1;
    }

    let rep = github::sync_with_lock(paths, &opts)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())
        );
    } else if rep.deferred {
        println!("先行するバックアップ同期が実行中のため保留しました。");
    } else {
        println!(
            "同期完了: コミット={} / プッシュ={} / 対象 {} 件 (変更 {} 件 / 伏せ字 {} 件)",
            if rep.committed {
                rep.commit_sha.as_deref().unwrap_or("あり")
            } else {
                "変更なし"
            },
            if rep.pushed { "完了" } else { "なし" },
            rep.counts.total_files,
            rep.changed_files,
            rep.redacted_files,
        );
    }
    Ok(0)
}

fn cmd_github_restore(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut opts = RestoreOptions::default();
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--on-conflict" => {
                let v = require_val(args, &mut i, "--on-conflict").map_err(AppError::Note)?;
                opts.conflict = ConflictPolicy::parse_str(&v)?;
            }
            "--shared-only" => {
                opts.include_claude_md = false;
                opts.include_codex_md = false;
                opts.include_antigravity_md = false;
            }
            "--no-history" => opts.include_history = false,
            "--no-trash" => opts.include_trash = false,
            "--no-config" => opts.include_config = false,
            "--no-claude" => opts.include_claude_md = false,
            "--no-codex" => opts.include_codex_md = false,
            "--no-antigravity" => opts.include_antigravity_md = false,
            "--dry-run" => opts.dry_run = true,
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "usage: agent-memory github restore [--on-conflict skip|overwrite|rename] [--shared-only] [--no-history] [--no-trash] [--no-config] [--no-claude] [--no-codex] [--no-antigravity] [--dry-run] [--json]"
                );
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
        i += 1;
    }

    let rep = github::restore_from_github(paths, &opts)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())
        );
    } else {
        let heading = if rep.dry_run {
            "GitHub からの復元予定 (dry-run・書き込みなし):"
        } else {
            "GitHub からの復元完了:"
        };
        println!("{heading}");
        println!("  共有ノート:  {}", format_cat_counts(&rep.shared_notes));
        println!("  変更履歴:    {}", format_cat_counts(&rep.history));
        println!("  ゴミ箱:      {}", format_cat_counts(&rep.trash));
        println!("  除外設定:    {}", format_config_status(rep.config));
        println!("  Claude MD:   {}", format_cat_counts(&rep.claude));
        println!("  Codex MD:    {}", format_cat_counts(&rep.codex));
        println!("  Antigravity: {}", format_cat_counts(&rep.antigravity));
        for (orig, new_stem) in &rep.renamed_notes {
            println!("  別名保存: {orig} -> {new_stem}");
        }
        if let Some(total) = rep.indexed_total {
            println!("  索引合計:    {total} 件");
        }
    }
    Ok(0)
}

fn cmd_github_enable(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut no_sync = false;
    for a in args {
        match a.as_str() {
            "--no-sync" => no_sync = true,
            "-h" | "--help" => {
                println!("usage: agent-memory github enable [--no-sync]");
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
    }
    let mut cfg = github::load_github_config(paths)?;
    cfg.enabled = true;
    cfg.auto_backup = true;
    let saved = github::save_github_config(paths, &cfg)?;
    if !no_sync {
        let _ = github::sync_with_lock(
            paths,
            &SyncOptions {
                push: true,
                background: false,
                trigger: "enable".to_string(),
                reason: "自動バックアップ再開".to_string(),
            },
        )?;
    }
    maybe_control_watcher_service(true);
    println!("GitHub 自動バックアップを有効化しました: {}", saved.repo);
    Ok(0)
}

fn cmd_github_disable(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut remove = false;
    for a in args {
        match a.as_str() {
            "--remove" => remove = true,
            "-h" | "--help" => {
                println!("usage: agent-memory github disable [--remove]");
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
    }
    maybe_control_watcher_service(false);
    if remove {
        github::remove_github_config(paths)?;
        println!("GitHub バックアップ設定を削除しました。");
    } else if paths.github_config().is_file() {
        let mut cfg = github::load_github_config(paths)?;
        cfg.enabled = false;
        github::save_github_config(paths, &cfg)?;
        println!("GitHub 自動バックアップを無効化しました。");
    } else {
        println!("GitHub バックアップは未設定です。");
    }
    Ok(0)
}

fn cmd_github_log(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut limit = 50usize;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" => {
                let v = require_val(args, &mut i, "--limit").map_err(AppError::Note)?;
                limit = v
                    .parse::<usize>()
                    .map_err(|_| AppError::Note(format!("--limit が不正です: {v}")))?
                    .clamp(1, 500);
            }
            "-h" | "--help" => {
                println!("usage: agent-memory github log [--limit N]");
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
        i += 1;
    }
    let lines = github::read_github_log(paths, limit);
    if lines.is_empty() {
        println!("GitHub バックアップのログはまだありません。");
    } else {
        for line in lines {
            println!("{line}");
        }
    }
    Ok(0)
}

fn cmd_github(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let Some(sub) = args.first().map(String::as_str) else {
        print_github_help();
        return Ok(2);
    };
    let rest = &args[1..];
    match sub {
        "-h" | "--help" => {
            print_github_help();
            Ok(0)
        }
        "status" => cmd_github_status(rest, paths),
        "setup" => cmd_github_setup(rest, paths),
        "sync" => cmd_github_sync(rest, paths),
        "restore" => cmd_github_restore(rest, paths),
        "enable" => cmd_github_enable(rest, paths),
        "disable" => cmd_github_disable(rest, paths),
        "log" => cmd_github_log(rest, paths),
        "watch" => github::watch_and_backup(paths),
        other => {
            eprintln!("未知の github サブコマンドです: {other}");
            print_github_help();
            Ok(2)
        }
    }
}

fn cmd_graph(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut opts = GraphBuildOptions::default();
    let mut as_json = false;
    let mut center: Option<String> = None;
    let mut depth: usize = 2;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--no-related" => opts.include_related = false,
            "--include-unresolved" => opts.include_unresolved = true,
            "--include-projects" => opts.include_projects = true,
            "--center" => {
                center = Some(require_val(args, &mut i, "--center").map_err(AppError::Note)?);
            }
            "--depth" => {
                let v = require_val(args, &mut i, "--depth").map_err(AppError::Note)?;
                depth = v
                    .parse::<usize>()
                    .map_err(|_| AppError::Note(format!("--depth が不正です: {v}")))?
                    .clamp(1, 8);
            }
            "-h" | "--help" => {
                println!(
                    "usage: agent-memory graph [--json] [--no-related] [--include-unresolved] [--include-projects] [--center ID] [--depth N]"
                );
                return Ok(0);
            }
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
        i += 1;
    }

    let idx = Index::open(paths)?;
    idx.refresh(false, true)?;
    let graph = GraphData::build_from_index(&idx, &opts)?;

    if let Some(cid) = center {
        let Some(cidx) = graph.index_of(&cid) else {
            return Err(AppError::Note(format!("ノードが見つかりません: {cid}")));
        };
        let sub = graph.local_subgraph(cidx, depth, true, true, |_| true);
        if as_json {
            let mut old_to_new = std::collections::HashMap::new();
            let mut nodes: Vec<GraphNode> = Vec::new();
            for (old_i, n) in graph.nodes.iter().enumerate() {
                if sub.contains(&old_i) {
                    old_to_new.insert(old_i, nodes.len());
                    nodes.push(n.clone());
                }
            }
            let edges: Vec<GraphEdge> = graph
                .edges
                .iter()
                .filter_map(|e| {
                    let s = *old_to_new.get(&e.source)?;
                    let t = *old_to_new.get(&e.target)?;
                    Some(GraphEdge {
                        source: s,
                        target: t,
                        kind: e.kind,
                        weight: e.weight,
                    })
                })
                .collect();
            let sub_graph = GraphData { nodes, edges };
            println!(
                "{}",
                serde_json::to_string_pretty(&sub_graph).unwrap_or_else(|_| "{}".into())
            );
        } else {
            let cnode = &graph.nodes[cidx];
            let (out_links, in_links) = graph.neighbors(cidx);
            println!(
                "中心: {} ({})  [深さ {} / 部分グラフ {} ノード]",
                cnode.id,
                cnode.title,
                depth,
                sub.len()
            );
            println!("  発リンク ({}):", out_links.len());
            for (ti, kind, w) in out_links {
                let tn = &graph.nodes[ti];
                println!(
                    "    -> [{}] {} ({}) w={:.2}",
                    kind.as_str(),
                    tn.id,
                    tn.title,
                    w
                );
            }
            println!("  被リンク ({}):", in_links.len());
            for (si, kind, w) in in_links {
                let sn = &graph.nodes[si];
                println!(
                    "    <- [{}] {} ({}) w={:.2}",
                    kind.as_str(),
                    sn.id,
                    sn.title,
                    w
                );
            }
        }
        return Ok(0);
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&graph).unwrap_or_else(|_| "{}".into())
        );
    } else {
        let st = graph.stats();
        println!(
            "ノード: {} 件 / リンク: {} 件 / 孤立: {} 件 / 連結成分: {}",
            st.total_nodes, st.total_edges, st.isolated_nodes, st.connected_components
        );
        if !st.edges_by_kind.is_empty() {
            println!("リンク内訳:");
            for (k, v) in &st.edges_by_kind {
                println!("  {k}: {v}");
            }
        }
        if !st.top_hubs.is_empty() {
            println!("ハブ上位:");
            for (id, title, deg) in &st.top_hubs {
                println!("  {deg:>3}  {id} ({title})");
            }
        }
    }
    Ok(0)
}

fn cmd_stats(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let as_json = args.iter().any(|a| a == "--json");
    let idx = Index::open(paths)?;
    idx.refresh(false, true)?;
    let st = idx.stats();
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "total": st.total,
                "by_source": st.by_source,
                "by_kind": st.by_kind,
                "index_path": st.index_path,
            }))
            .unwrap()
        );
    } else {
        println!("合計: {} 件 ({})", st.total, st.index_path);
        for (src, cnt) in &st.by_source {
            println!("  {src}: {cnt}");
        }
    }
    Ok(0)
}

fn cmd_reindex(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let force = args.iter().any(|a| a == "--force");
    let idx = Index::open(paths)?;
    let res = idx.refresh(force, true)?;
    let st = idx.stats();
    println!(
        "更新: {} 件 / 削除: {} 件 / 合計: {} 件",
        res.changed, res.removed, st.total
    );
    Ok(0)
}

fn cmd_recall(args: &[String], paths: &Paths) -> Result<i32, AppError> {
    let mut agent: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--agent" => agent = Some(require_val(args, &mut i, "--agent").map_err(AppError::Note)?),
            "--cwd" => cwd = Some(require_val(args, &mut i, "--cwd").map_err(AppError::Note)?),
            other => return Err(AppError::Note(format!("未知の引数です: {other}"))),
        }
        i += 1;
    }
    let Some(agent) = agent else {
        return Err(AppError::Note("--agent が必要です".into()));
    };
    let cwd_str = cwd.unwrap_or_else(|| {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    let mut prompt = String::new();
    let _ = io::stdin().read_to_string(&mut prompt);
    let disabled = std::env::var_os("AGENT_MEMORY_DISABLE").is_some_and(|v| !v.is_empty());
    if recall::should_skip(&prompt, &cwd_str, disabled) {
        return Ok(0);
    }
    let idx = Index::open(paths)?;
    let home = paths.home.to_string_lossy();
    let hits = recall::recall(
        &idx,
        &prompt,
        &agent,
        &cwd_str,
        &home,
        recall::MAX_INJECT,
        true,
    );
    let text = recall::format_recall(&hits);
    if !text.is_empty() {
        println!("{text}");
    }
    Ok(0)
}

fn cmd_install(args: &[String], paths: &Paths) -> i32 {
    let mut selected = Vec::new();
    let mut cmd_path: Option<String> = None;
    let mut dry_run = false;
    let mut hooks: Option<bool> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--agent" => match require_val(args, &mut i, "--agent") {
                Ok(a) => selected.push(a),
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            },
            "--command" => match require_val(args, &mut i, "--command") {
                Ok(c) => cmd_path = Some(c),
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            },
            "--dry-run" => dry_run = true,
            "--hooks" => hooks = Some(true),
            "--no-hooks" => hooks = Some(false),
            other => {
                eprintln!("未知の引数です: {other}");
                return 2;
            }
        }
        i += 1;
    }

    let target_agents: Vec<String> = if selected.is_empty() {
        AGENTS.iter().map(|s| (*s).to_string()).collect()
    } else {
        selected
    };
    let wiring = Wiring::with_options(paths, cmd_path, dry_run);
    let mut code = 0;
    for agent in &target_agents {
        match wiring.install(agent, hooks) {
            Ok(actions) if !actions.is_empty() => {
                for line in actions {
                    println!("{line}");
                }
            }
            Ok(_) => println!("{agent}: 変更なし"),
            Err(e) => {
                eprintln!("{agent}: {e}");
                code = 1;
            }
        }
    }

    if !dry_run {
        match Index::open(paths).and_then(|idx| {
            idx.refresh(false, true)?;
            Ok(idx.stats())
        }) {
            Ok(st) => println!("索引: {} 件", st.total),
            Err(e) => eprintln!("索引の更新に失敗しました: {e}"),
        }
    }

    println!(
        "注意: 索引に入った記憶 (OpenCode の会話の全文を含む) は 4 つのエージェントを通じて\
各社のサービスへ渡り、渡した後は取り消せません。\
外すものは {} の exclude_sources と exclude_projects で決めます。",
        paths.config().display()
    );
    code
}

fn cmd_uninstall(args: &[String], paths: &Paths) -> i32 {
    let mut selected = Vec::new();
    let mut dry_run = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--agent" => match require_val(args, &mut i, "--agent") {
                Ok(a) => selected.push(a),
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            },
            "--dry-run" => dry_run = true,
            other => {
                eprintln!("未知の引数です: {other}");
                return 2;
            }
        }
        i += 1;
    }
    let target_agents: Vec<String> = if selected.is_empty() {
        AGENTS.iter().map(|s| (*s).to_string()).collect()
    } else {
        selected
    };
    let wiring = Wiring::with_options(paths, None, dry_run);
    let mut code = 0;
    for agent in &target_agents {
        match wiring.uninstall(agent) {
            Ok(actions) if !actions.is_empty() => {
                for line in actions {
                    println!("{line}");
                }
            }
            Ok(_) => println!("{agent}: 変更なし"),
            Err(e) => {
                eprintln!("{agent}: {e}");
                code = 1;
            }
        }
    }
    code
}

fn cmd_doctor(paths: &Paths) -> i32 {
    let wiring = Wiring::new(paths);
    let mut ok = true;
    for agent in AGENTS {
        match wiring.status(agent) {
            Ok(st) => {
                let r_mark = if st.rule { "○" } else { "×" };
                let m_mark = if st.mcp { "○" } else { "×" };
                let h_mark = if st.hook { "○" } else { "×" };
                println!("{agent}: 規則 {r_mark} / MCP {m_mark} / フック {h_mark}");
                for note in st.notes {
                    println!("  {note}");
                }
                if !st.rule || !st.mcp {
                    ok = false;
                }
            }
            Err(e) => {
                println!("{agent}: × {e}");
                ok = false;
            }
        }
    }

    let cfg = match load_config(paths) {
        Ok(c) => {
            println!("設定: ○");
            c
        }
        Err(e) => {
            println!("設定: × {e}");
            return 1;
        }
    };

    let sinfo = get_storage_info(paths);
    let dir_state = if sinfo.overridden_by_env {
        "環境変数 AGENT_MEMORY_HOME で上書き"
    } else if sinfo.is_custom {
        "カスタム"
    } else {
        "既定"
    };
    println!("共有記憶ディレクトリ: {} ({dir_state})", sinfo.current_data_dir);
    if let Some(err) = sinfo.config_error {
        println!("保存先設定: × {err}");
        ok = false;
    } else if let Ok(customs) = list_custom_sources(paths) {
        if !customs.is_empty() {
            println!("外部記憶ディレクトリ: {} 件", customs.len());
            for cs in customs {
                let exists = Path::new(&cs.path).is_dir();
                let st = if !cs.enabled {
                    "停止"
                } else if exists {
                    "○"
                } else {
                    "× 不在"
                };
                println!(
                    "  [{}] {} ({}) : {} [{st}]",
                    cs.id,
                    cs.label,
                    cs.format.as_str(),
                    cs.path
                );
            }
        }
    }

    let idx = match Index::open(paths) {
        Ok(i) => i,
        Err(e) => {
            println!("索引: × {e}");
            return 1;
        }
    };
    let res = match idx.refresh(false, true) {
        Ok(r) => r,
        Err(e) => {
            println!("索引: × {e}");
            return 1;
        }
    };
    let stats = idx.stats();
    println!("索引: {} 件 ({})", stats.total, stats.index_path);
    if !res.unavailable.is_empty() {
        println!("  読み取り不可: {}", res.unavailable.join(", "));
    }
    if !res.failed.is_empty() {
        println!("  失敗: {}", res.failed.join(", "));
    }
    for source in adapters::SOURCE_ORDER {
        if cfg.exclude_sources.contains(source) {
            continue;
        }
        let cnt = stats.by_source.get(source).copied().unwrap_or(0);
        println!("  {source}: {cnt} 件");
        if cnt == 0 && store_exists(source, paths) {
            println!("  {source}: ストアはあるのに 0 件です (ツールの更新で形式が変わった可能性)");
        }
    }
    if !paths.github_config().is_file() {
        println!("GitHub バックアップ: 未設定");
    } else {
        match github::load_github_config(paths) {
            Ok(gcfg) => {
                if !gcfg.enabled {
                    println!("GitHub バックアップ: 無効 ({})", gcfg.repo);
                } else {
                    let st = github::read_github_status(paths);
                    let st_lbl = if st.last_status.is_empty() {
                        "未実行"
                    } else {
                        &st.last_status
                    };
                    println!(
                        "GitHub バックアップ: ○ ({} @ {}, 自動={}) [最終状態: {}, 未送信: {}]",
                        gcfg.repo,
                        gcfg.branch,
                        if gcfg.auto_backup { "ON" } else { "OFF" },
                        st_lbl,
                        st.pending_commits
                    );
                    if st.last_status == "error" && !st.last_error.is_empty() {
                        println!("  注意 (直近エラー): {}", st.last_error);
                    }
                }
            }
            Err(e) => {
                println!("GitHub バックアップ: × {e}");
            }
        }
    }
    if ok {
        0
    } else {
        1
    }
}

fn parse_agent_only(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i + 1 < args.len() {
        if args[i] == "--agent" {
            return Some(args[i + 1].clone());
        }
        i += 1;
    }
    None
}

fn run(args: &[String]) -> i32 {
    let Some(cmd) = args.first() else {
        print_help();
        return 1;
    };
    match cmd.as_str() {
        "--version" | "-V" => {
            println!("agent-memory {}", mcp::VERSION);
            return 0;
        }
        "--help" | "-h" => {
            print_help();
            return 0;
        }
        _ => {}
    }

    let paths = Paths::resolve();
    let rest = &args[1..];
    match cmd.as_str() {
        "hook" => {
            let Some(agent) = parse_agent_only(rest) else {
                eprintln!("hook: --agent が必要です");
                return 2;
            };
            hook::cmd_hook(&agent, &paths)
        }
        "mcp" => {
            let Some(agent) = parse_agent_only(rest) else {
                eprintln!("mcp: --agent が必要です");
                return 2;
            };
            mcp::serve(&paths, &agent)
        }
        "install" => cmd_install(rest, &paths),
        "uninstall" => cmd_uninstall(rest, &paths),
        "doctor" => cmd_doctor(&paths),
        _ => {
            let res = match cmd.as_str() {
                "search" => cmd_search(rest, &paths),
                "show" => cmd_show(rest, &paths),
                "list" => cmd_list(rest, &paths),
                "save" => cmd_save(rest, &paths),
                "forget" => cmd_forget(rest, &paths),
                "export" => cmd_export(rest, &paths),
                "import" => cmd_import(rest, &paths),
                "import-agents" => cmd_import_agents(rest, &paths),
                "storage" => cmd_storage(rest, &paths),
                "source" => cmd_source(rest, &paths),
                "github" => cmd_github(rest, &paths),
                "graph" => cmd_graph(rest, &paths),
                "stats" => cmd_stats(rest, &paths),
                "reindex" => cmd_reindex(rest, &paths),
                "recall" => cmd_recall(rest, &paths),
                other => {
                    eprintln!("未知のコマンドです: {other}");
                    print_help();
                    return 2;
                }
            };
            match res {
                Ok(code) => code,
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    ExitCode::from(code.clamp(0, 255) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn make_paths() -> (tempfile::TempDir, Paths) {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        fs::create_dir_all(base.join("home")).unwrap();
        let paths = Paths {
            home: base.join("home"),
            data: base.join("data"),
            cache: base.join("cache"),
        };
        (tmp, paths)
    }

    #[test]
    fn cli_export_and_import_flow_and_errors() {
        let (_t1, src) = make_paths();
        let (_t2, dst) = make_paths();
        let (tmp_out, _) = make_paths();

        notes::save_note(
            &src,
            "cli-note",
            "CLI エクスポートテスト",
            "テスト本文です。",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();

        let export_file = tmp_out.path().join("cli-export.json");
        let export_str = export_file.to_string_lossy().into_owned();

        // 両方指定はエラー
        assert!(cmd_export(
            &["-o".into(), export_str.clone(), export_str.clone()],
            &src
        )
        .is_err());

        // 未知フラグはエラー
        assert!(cmd_export(&["--unknown-flag".into()], &src).is_err());
        assert!(cmd_import(&["--on-conflict".into(), "bogus".into(), export_str.clone()], &dst).is_err());
        assert!(cmd_import(&[], &dst).is_err());

        // --notes-only + --json エクスポート
        let rc = cmd_export(
            &[
                "--notes-only".into(),
                "--json".into(),
                "-o".into(),
                export_str.clone(),
            ],
            &src,
        )
        .unwrap();
        assert_eq!(rc, 0);
        assert!(export_file.is_file());

        // --dry-run は何も書かない
        let rc = cmd_import(&["--dry-run".into(), "--json".into(), export_str.clone()], &dst).unwrap();
        assert_eq!(rc, 0);
        assert!(!dst.notes().exists());

        // 本番インポート
        let rc = cmd_import(&[export_str.clone()], &dst).unwrap();
        assert_eq!(rc, 0);
        assert!(dst.notes().join("cli-note.md").is_file());

        // 競合する別内容を用意して --on-conflict rename
        notes::save_note(
            &dst,
            "cli-note",
            "ローカル上書き",
            "別の本文です。",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();
        let rc = cmd_import(
            &["--on-conflict".into(), "rename".into(), export_str],
            &dst,
        )
        .unwrap();
        assert_eq!(rc, 0);
        assert!(dst.notes().join("cli-note-imported.md").is_file());
    }

    #[test]
    fn cli_graph_builds_summary_json_and_center() {
        let (_t, paths) = make_paths();
        notes::save_note(
            &paths,
            "node-a",
            "Node A",
            "References [[node-b]]",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();
        notes::save_note(
            &paths,
            "node-b",
            "Node B",
            "Target body",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();

        assert_eq!(cmd_graph(&[], &paths).unwrap(), 0);
        assert_eq!(cmd_graph(&["--json".into()], &paths).unwrap(), 0);
        assert_eq!(
            cmd_graph(
                &[
                    "--center".into(),
                    "shared:node-a".into(),
                    "--depth".into(),
                    "1".into(),
                    "--json".into(),
                ],
                &paths,
            )
            .unwrap(),
            0
        );
        assert!(cmd_graph(&["--unknown-flag".into()], &paths).is_err());
    }

    struct SyncBackupEnvGuard;
    impl Drop for SyncBackupEnvGuard {
        fn drop(&mut self) {
            std::env::remove_var("AGENT_MEMORY_SYNC_BACKUP");
        }
    }

    #[test]
    fn cli_github_setup_sync_restore_and_auto_backup() {
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap();
        std::env::set_var("AGENT_MEMORY_SYNC_BACKUP", "1");
        let _env_reset = SyncBackupEnvGuard;

        let (t_remote, _) = make_paths();
        let bare = t_remote.path().join("remote.git");
        fs::create_dir_all(&bare).unwrap();
        let st = std::process::Command::new("git")
            .current_dir(&bare)
            .args(["init", "--bare", "-b", "main"])
            .status()
            .unwrap();
        assert!(st.success());

        let (_t1, src) = make_paths();
        let (_t2, dst) = make_paths();

        let claude_mem = src.home.join(".claude/projects/-etc-nixos/memory");
        fs::create_dir_all(&claude_mem).unwrap();
        fs::write(claude_mem.join("tip.md"), "# Tip\n\nBody\n").unwrap();

        let bare_str = bare.to_string_lossy().into_owned();
        assert_eq!(
            cmd_github(
                &["setup".into(), "--repo".into(), bare_str.clone(), "--branch".into(), "main".into()],
                &src
            )
            .unwrap(),
            0
        );
        assert_eq!(cmd_github(&["status".into(), "--json".into()], &src).unwrap(), 0);
        assert_eq!(cmd_github(&["log".into(), "--limit".into(), "10".into()], &src).unwrap(), 0);

        // save で自動バックアップが発火しリモートコミット数が増える
        let cnt1 = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["--git-dir", &bare_str, "rev-list", "--count", "main"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .parse::<usize>()
        .unwrap();

        assert_eq!(
            cmd_save(
                &[
                    "--name".into(),
                    "auto-cli-note".into(),
                    "--description".into(),
                    "CLI 自動バックアップ".into(),
                    "--project".into(),
                    "/etc/nixos".into(),
                    "--agent".into(),
                    "codex".into(),
                    "--body".into(),
                    "自動同期テスト本文".into(),
                ],
                &src,
            )
            .unwrap(),
            0
        );
        let cnt2 = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["--git-dir", &bare_str, "rev-list", "--count", "main"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .parse::<usize>()
        .unwrap();
        assert!(cnt2 > cnt1);

        // disable -> save では同期しない -> enable で追いつく
        assert_eq!(cmd_github(&["disable".into()], &src).unwrap(), 0);
        assert_eq!(
            cmd_save(
                &[
                    "--name".into(),
                    "offline-note".into(),
                    "--description".into(),
                    "無効中の保存".into(),
                    "--project".into(),
                    "/etc/nixos".into(),
                    "--agent".into(),
                    "user".into(),
                    "--body".into(),
                    "後から再開時に送信される".into(),
                ],
                &src,
            )
            .unwrap(),
            0
        );
        let tree_disabled = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["--git-dir", &bare_str, "ls-tree", "-r", "--name-only", "main"])
                .output()
                .unwrap()
                .stdout,
        )
        .into_owned();
        assert!(!tree_disabled.contains("offline-note.md"));

        assert_eq!(cmd_github(&["enable".into()], &src).unwrap(), 0);
        let tree_enabled = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["--git-dir", &bare_str, "ls-tree", "-r", "--name-only", "main"])
                .output()
                .unwrap()
                .stdout,
        )
        .into_owned();
        assert!(tree_enabled.contains("shared/notes/offline-note.md"));

        // 別環境へ restore
        assert_eq!(
            cmd_github(
                &[
                    "setup".into(),
                    "--repo".into(),
                    bare_str,
                    "--branch".into(),
                    "main".into(),
                    "--no-sync".into(),
                ],
                &dst,
            )
            .unwrap(),
            0
        );
        assert_eq!(
            cmd_github(
                &["restore".into(), "--on-conflict".into(), "overwrite".into()],
                &dst
            )
            .unwrap(),
            0
        );
        assert!(dst.notes().join("auto-cli-note.md").is_file());
        assert!(dst.home.join(".claude/projects/-etc-nixos/memory/tip.md").is_file());
    }

    #[test]
    fn cli_storage_source_and_import_agents_flow() {
        let (tmp, paths) = make_paths();
        notes::save_note(
            &paths,
            "cli-move",
            "保存先テスト",
            "移行テスト本文",
            "project",
            "/etc/nixos",
            "user",
            &[],
        )
        .unwrap();

        let moved_dir = tmp.path().join("moved-data");
        assert_eq!(
            cmd_storage(
                &[
                    "set-dir".into(),
                    moved_dir.to_string_lossy().into_owned(),
                    "--mode".into(),
                    "move".into(),
                ],
                &paths
            )
            .unwrap(),
            0
        );
        assert!(moved_dir.join("notes/cli-move.md").is_file());
        let paths_moved = Paths {
            home: paths.home.clone(),
            data: moved_dir,
            cache: paths.cache.clone(),
        };
        assert_eq!(
            cmd_storage(&["reset-dir".into(), "--mode".into(), "move".into()], &paths_moved)
                .unwrap(),
            0
        );
        assert!(paths
            .default_data_dir()
            .join("notes/cli-move.md")
            .is_file());

        // 外部ディレクトリ登録＆検索
        let ext_dir = tmp.path().join("ext-md");
        fs::create_dir_all(&ext_dir).unwrap();
        fs::write(ext_dir.join("guide.md"), "# 外部ガイド\n\nカスタムディレクトリ内容\n")
            .unwrap();
        assert_eq!(
            cmd_source(
                &[
                    "add".into(),
                    ext_dir.to_string_lossy().into_owned(),
                    "--label".into(),
                    "外部ガイド".into(),
                ],
                &paths
            )
            .unwrap(),
            0
        );
        let idx = Index::open(&paths).unwrap();
        idx.refresh(false, true).unwrap();
        assert!(!idx
            .search("カスタムディレクトリ", 5, Some(&["external"]), &[], &[])
            .is_empty());

        // Claude 記憶を共有ノートへ取り込み
        let claude_mem = paths.home.join(".claude/projects/-etc-nixos/memory");
        fs::create_dir_all(&claude_mem).unwrap();
        fs::write(
            claude_mem.join("cli-claude-tip.md"),
            "---\nname: cli-claude-tip\ndescription: CLI取り込み試験\n---\n\nClaude 記憶本文\n",
        )
        .unwrap();
        let default_paths = Paths {
            home: paths.home.clone(),
            data: paths.default_data_dir(),
            cache: paths.cache.clone(),
        };
        assert_eq!(
            cmd_import_agents(&["--source".into(), "claude".into()], &default_paths).unwrap(),
            0
        );
        assert!(default_paths
            .notes()
            .join("claude-cli-claude-tip.md")
            .is_file());
    }
}
