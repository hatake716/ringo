//! AI 共有記憶管理 (`agent-memory-manager`) のエントリポイント。

pub use agent_memory_core::{
    adapters, frontmatter, graph, index, install, notes, paths, query, scrub, transfer,
};
mod graph_sim;
mod graph_view;
mod store;
mod window;

use std::process::ExitCode;

use crate::store::MemoryStore;

const VERSION: &str = "1.0.0";

fn print_help() {
    println!(
        "usage: agent-memory-manager [--help] [--version] [--self-check] [--stats] [--smoke-test]\n\n\
         Claude Code・Codex・OpenCode・Antigravity の共有記憶と各ツールの記憶を閲覧・編集するデスクトップアプリ\n\n\
         options:\n\
           --help         このヘルプを表示して終了\n\
           --version      バージョンを表示して終了\n\
           --self-check   ウィンドウを開かずに CSS・アイコン・データ層の健全性を検査する\n\
           --stats        記憶データと索引の統計を JSON で出力して終了する\n\
           --smoke-test   全画面を構築・巡回して自動終了するスモークテストを実行する"
    );
}

fn run_self_check() -> i32 {
    if let Err(e) = gtk::init() {
        eprintln!("self-check: GTK initialization failed: {e}");
        return 1;
    }
    adw::init().ok();
    if let Err(e) = window::check_self_check() {
        eprintln!("self-check: {e}");
        return 1;
    }
    let store = MemoryStore::from_env();
    if let Err(e) = store.get_overview_stats(false) {
        eprintln!("self-check: 統計の取得に失敗しました: {e}");
        return 1;
    }
    println!("self-check: OK");
    0
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut smoke_test = false;

    for arg in &args {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return ExitCode::SUCCESS;
            }
            "--version" => {
                println!("agent-memory-manager {VERSION}");
                return ExitCode::SUCCESS;
            }
            "--self-check" => {
                return if run_self_check() == 0 {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                };
            }
            "--stats" => {
                let store = MemoryStore::from_env();
                match store.get_overview_stats(false) {
                    Ok(stats) => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&stats).unwrap_or_else(|_| "{}".into())
                        );
                        return ExitCode::SUCCESS;
                    }
                    Err(e) => {
                        eprintln!("stats error: {e}");
                        return ExitCode::from(1);
                    }
                }
            }
            "--smoke-test" => {
                smoke_test = true;
            }
            other => {
                eprintln!("unknown option: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let code = window::build_and_run(smoke_test);
    if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
