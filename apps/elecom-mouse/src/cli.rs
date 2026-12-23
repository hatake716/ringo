#[allow(dead_code)]
mod backend;

use std::path::Path;
use std::process::ExitCode;

use backend::{
    action_label, discover, parse_buttons, save_json, select_device, Controller, MouseState,
    ACTIONS,
};

fn print_state(state: &MouseState, as_json: bool) {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(state).unwrap_or_else(|_| "{}".into())
        );
        return;
    }
    println!("モデル: {}", state.model);
    println!("ファームウェア: {}", state.firmware);
    println!("バッテリー: {}", state.battery);
    println!("プロファイル: {}", state.profile);
    println!("DPI: {}", state.dpi);
    for (index, action) in state.buttons.iter().enumerate() {
        let label = action_label(action).unwrap_or(action.as_str());
        println!("ボタン {}: {}", index + 1, label);
    }
}

fn print_usage() {
    println!(
        "使い方: elecom-mouse-cli [--json] <list|status|apply|backup> [オプション]\n\n\
         コマンド:\n\
           list                          レシーバーと登録済みコントローラーを一覧表示する\n\
           status [--device DEV] [--profile 1|2|3]\n\
           apply  [--device DEV] --profile 1|2|3 [--dpi DPI] [--button INDEX=ACTION]...\n\
           backup [--device DEV] --output FILE\n"
    );
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_usage();
        return Ok(());
    }

    let mut as_json = false;
    let mut cmd: Option<String> = None;
    let mut device: Option<String> = None;
    let mut profile: Option<u8> = None;
    let mut dpi: Option<u16> = None;
    let mut output: Option<String> = None;
    let mut buttons: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--device" => {
                i += 1;
                device = Some(
                    args.get(i)
                        .ok_or_else(|| "--device の値がありません".to_string())?
                        .clone(),
                );
            }
            "--profile" => {
                i += 1;
                let p: u8 = args
                    .get(i)
                    .ok_or_else(|| "--profile の値がありません".to_string())?
                    .parse()
                    .map_err(|_| "--profile は 1〜3 で指定してください".to_string())?;
                if !(1..=3).contains(&p) {
                    return Err("--profile は 1〜3 で指定してください".into());
                }
                profile = Some(p);
            }
            "--dpi" => {
                i += 1;
                let d: u16 = args
                    .get(i)
                    .ok_or_else(|| "--dpi の値がありません".to_string())?
                    .parse()
                    .map_err(|_| "--dpi は整数で指定してください".to_string())?;
                dpi = Some(d);
            }
            "--button" => {
                i += 1;
                buttons.push(
                    args.get(i)
                        .ok_or_else(|| "--button の値がありません".to_string())?
                        .clone(),
                );
            }
            "--output" => {
                i += 1;
                output = Some(
                    args.get(i)
                        .ok_or_else(|| "--output の値がありません".to_string())?
                        .clone(),
                );
            }
            arg if !arg.starts_with('-') && cmd.is_none() => {
                cmd = Some(arg.to_string());
            }
            other => {
                return Err(format!("不明な引数です: {other}"));
            }
        }
        i += 1;
    }

    let Some(command) = cmd else {
        let keys: Vec<&str> = ACTIONS.iter().map(|a| a.key).collect();
        return Err(format!("コマンドを指定してください ({})", keys.join(", ")));
    };

    if command == "list" {
        let records = discover();
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&records).unwrap_or_else(|_| "[]".into())
            );
        } else {
            for r in records {
                println!("{}", r.label);
                println!("  path: {}", r.path);
                if let Some(err) = r.error {
                    println!("  error: {err}");
                }
            }
        }
        return Ok(());
    }

    let token = select_device(device.as_deref()).map_err(|e| e.to_string())?;
    let mut ctrl = Controller::open_path(&token).map_err(|e| e.to_string())?;

    match command.as_str() {
        "status" => {
            let state = ctrl.read_state(profile).map_err(|e| e.to_string())?;
            print_state(&state, as_json);
        }
        "apply" => {
            let prof = profile.ok_or_else(|| "--profile が必要です".to_string())?;
            let old = ctrl.read_state(Some(prof)).map_err(|e| e.to_string())?;
            let new_buttons = parse_buttons(&buttons, &old.buttons).map_err(|e| e.to_string())?;
            let new_dpi = dpi.unwrap_or(old.dpi);
            let state = ctrl
                .apply(prof, new_dpi, &new_buttons, Some(&old))
                .map_err(|e| e.to_string())?;
            print_state(&state, as_json);
        }
        "backup" => {
            let out_path = output.ok_or_else(|| "--output が必要です".to_string())?;
            let snap = ctrl.snapshot().map_err(|e| e.to_string())?;
            save_json(Path::new(&out_path), &snap).map_err(|e| e.to_string())?;
            if as_json {
                println!(
                    "{}",
                    serde_json::json!({ "saved": out_path })
                );
            } else {
                println!("バックアップを保存しました: {out_path}");
            }
        }
        other => return Err(format!("未知のコマンドです: {other}")),
    }

    Ok(())
}

fn main() -> ExitCode {
    if let Err(err) = run() {
        eprintln!("エラー: {err}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
