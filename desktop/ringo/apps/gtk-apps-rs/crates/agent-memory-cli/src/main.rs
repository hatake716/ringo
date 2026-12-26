//! `agent-memory` コマンドライン入口 (Rust 製、非 GTK)。

mod hook;
mod mcp;

use std::io::{self, Read};
use std::path::Path;
use std::process::ExitCode;

use agent_memory_core::adapters::{self, project_key, SOURCE_ORDER};
use agent_memory_core::graph::{GraphBuildOptions, GraphData, GraphEdge, GraphNode};
use agent_memory_core::index::{load_config, Index};
use agent_memory_core::install::{Wiring, AGENTS};
use agent_memory_core::notes;
use agent_memory_core::paths::{AppError, Paths};
use agent_memory_core::recall;
use agent_memory_core::transfer::{self, ConflictPolicy, ExportOptions, ImportOptions};

fn print_help() {
    println!(
        "usage: agent-memory [-h] [--version] {{search,show,list,save,forget,export,import,graph,stats,reindex,mcp,hook,recall,install,uninstall,doctor}} ...\n\n\
         このPCのエージェント間で記憶を共有する道具\n\n\
         commands:\n\
           search      記憶を検索する\n\
           show        記憶の全文を表示する\n\
           list        最近の記憶を一覧表示する\n\
           save        共有ノートを保存する\n\
           forget      共有ノートを取り消す\n\
           export      共有記憶を JSON ファイルへエクスポートする\n\
           import      エクスポートした記憶データをインポートする\n\
           graph       記憶の関連グラフを表示・出力する\n\
           stats       索引の統計を表示する\n\
           reindex     索引を更新する\n\
           mcp         MCP サーバーを起動する\n\
           hook        フックを実行する\n\
           recall      発言から関連する記憶を選ぶ\n\
           install     各エージェントの設定へ接続する\n\
           uninstall   各エージェントの設定から接続を外す\n\
           doctor      接続と索引の状態を点検する"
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
}
