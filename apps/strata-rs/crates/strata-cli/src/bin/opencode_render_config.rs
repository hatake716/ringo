//! OpenCode JSONC config renderer (`opencode-render-config`) replacing `render-config.py`.

use std::env;
use std::path::PathBuf;
use std::process;
use strata_cli::render::{Profile, RenderArgs, normalize_v1_base_url, run_render};

const DOC: &str = "\
opencode の設定を、テンプレートと Strata の設定から生成する。

既定では何も書かず、秘密を伏せた設定を標準出力に表示するだけ（dry run）。

  opencode-render-config --mcp-from ~/.config/strata/mcp.json
  opencode-render-config --mcp-from ~/.config/strata/mcp.json --out ~/.config/opencode/opencode.jsonc

--out を付けると権限 0600 で書く。
終了コード: 0 成功 / 2 既存ファイルを守って中止 / 3 入力の問題";

fn parse_args(argv: &[String]) -> Result<Option<RenderArgs>, i32> {
    let mut args = RenderArgs::default();
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "-h" | "--help" => {
                println!("{DOC}");
                return Ok(None);
            }
            "--template" => {
                i += 1;
                let v = argv.get(i).ok_or(2)?;
                args.template = PathBuf::from(v);
            }
            "--base-url" => {
                i += 1;
                let v = argv.get(i).ok_or(2)?;
                args.base_url = normalize_v1_base_url(v);
            }
            "--key-file" => {
                i += 1;
                args.key_file = argv.get(i).ok_or(2)?.clone();
            }
            "--profile" => {
                i += 1;
                let v = argv.get(i).ok_or(2)?;
                args.profile = Profile::parse(v).map_err(|e| {
                    eprintln!("{e}");
                    2
                })?;
            }
            "--instruction" => {
                i += 1;
                let v = argv.get(i).ok_or(2)?.clone();
                args.instructions.get_or_insert_with(Vec::new).push(v);
            }
            "--no-system-profile" => args.no_system_profile = true,
            "--full-system-profile" => args.full_system_profile = true,
            "--mcp-from" => {
                i += 1;
                args.mcp_from.push(argv.get(i).ok_or(2)?.clone());
            }
            "--mcp-skip" => {
                i += 1;
                args.mcp_skip = argv.get(i).ok_or(2)?.clone();
            }
            "--mcp-disable" => {
                i += 1;
                args.mcp_disable = argv.get(i).ok_or(2)?.clone();
            }
            "--live" => args.live = true,
            "--default-model" => {
                i += 1;
                args.default_model = Some(argv.get(i).ok_or(2)?.clone());
            }
            "--out" => {
                i += 1;
                args.out = Some(argv.get(i).ok_or(2)?.clone());
            }
            "--force" => args.force = true,
            unknown => {
                eprintln!("不明な引数: {unknown}");
                return Err(2);
            }
        }
        i += 1;
    }
    Ok(Some(args))
}

fn main() {
    let argv: Vec<String> = env::args().skip(1).collect();
    let code = match parse_args(&argv) {
        Ok(None) => 0,
        Ok(Some(args)) => run_render(&args),
        Err(c) => c,
    };
    process::exit(code);
}
