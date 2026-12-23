//! Live Strata diagnostic checker CLI (`strata-check`) replacing `check-strata.py`.

use std::env;
use std::process;
use strata_cli::check::{CheckArgs, run_check};

fn print_help() {
    println!(
        "\
稼働中の Strata を調べる。API キーは表示しない。

  strata-check                  /health と /strata/models を読むだけ（推論しない）
  strata-check --chat           加えて、ごく短い推論を 1 回行い、速度と所要時間を表示する
  strata-check --prefix-test    加えて、先頭が共通の 2 要求でプレフィックスキャッシュの命中を確かめる"
    );
}

fn main() {
    let mut base_url = env::var("STRATA_BASE_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:8080".to_string());
    let mut key_file = "~/.config/strata/opencode.key".to_string();
    let mut chat = false;
    let mut prefix_test = false;

    let argv: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "-h" | "--help" => {
                print_help();
                return;
            }
            "--base-url" => {
                i += 1;
                let Some(v) = argv.get(i) else {
                    eprintln!("--base-url requires a value");
                    process::exit(2);
                };
                base_url = v.clone();
            }
            "--key-file" => {
                i += 1;
                let Some(v) = argv.get(i) else {
                    eprintln!("--key-file requires a value");
                    process::exit(2);
                };
                key_file = v.clone();
            }
            "--chat" => chat = true,
            "--prefix-test" => prefix_test = true,
            other => {
                eprintln!("unknown option: {other}");
                process::exit(2);
            }
        }
        i += 1;
    }

    process::exit(run_check(&CheckArgs {
        base_url,
        key_file,
        chat,
        prefix_test,
    }));
}
