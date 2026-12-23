#[allow(dead_code)]
mod backend;

use std::process::ExitCode;

use backend::{state_to_json, Controller, ZoneTarget, MODES};

fn print_usage() {
    println!(
        "使い方: steel-legend-rgb-cli <status|set|save> [オプション]\n\n\
         コマンド:\n\
           status [--json] [--no-labels]\n\
           set    [--zone all|0..7] --mode MODE [--color RRGGBB] [--speed 0..100] [--brightness 0..100]\n\
           save\n"
    );
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_usage();
        return Ok(());
    }

    let command = args[0].as_str();
    let rest = &args[1..];

    match command {
        "status" => {
            let mut no_labels = false;
            for a in rest {
                match a.as_str() {
                    "--json" => {}
                    "--no-labels" => no_labels = true,
                    other => return Err(format!("不明な引数です: {other}")),
                }
            }
            let mut ctrl = Controller::open_default().map_err(|e| e.to_string())?;
            let state = ctrl.read_state().map_err(|e| e.to_string())?;
            let json_val = state_to_json(&state, !no_labels);
            println!(
                "{}",
                serde_json::to_string_pretty(&json_val).unwrap_or_else(|_| "{}".into())
            );
            Ok(())
        }
        "set" => {
            let mut zone_str = "all".to_string();
            let mut mode: Option<String> = None;
            let mut color = "FFFFFF".to_string();
            let mut speed: i32 = 50;
            let mut brightness: i32 = 100;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--zone" => {
                        i += 1;
                        zone_str = rest
                            .get(i)
                            .ok_or_else(|| "--zone の値がありません".to_string())?
                            .clone();
                    }
                    "--mode" => {
                        i += 1;
                        mode = Some(
                            rest.get(i)
                                .ok_or_else(|| "--mode の値がありません".to_string())?
                                .clone(),
                        );
                    }
                    "--color" => {
                        i += 1;
                        color = rest
                            .get(i)
                            .ok_or_else(|| "--color の値がありません".to_string())?
                            .clone();
                    }
                    "--speed" => {
                        i += 1;
                        speed = rest
                            .get(i)
                            .ok_or_else(|| "--speed の値がありません".to_string())?
                            .parse()
                            .map_err(|_| "--speed は整数で指定してください".to_string())?;
                    }
                    "--brightness" => {
                        i += 1;
                        brightness = rest
                            .get(i)
                            .ok_or_else(|| "--brightness の値がありません".to_string())?
                            .parse()
                            .map_err(|_| "--brightness は整数で指定してください".to_string())?;
                    }
                    other => return Err(format!("不明な引数です: {other}")),
                }
                i += 1;
            }
            let mode = mode.ok_or_else(|| "--mode が必要です".to_string())?;
            if !MODES.iter().any(|m| m.key == mode) {
                return Err(format!("未対応のモードです: {mode}"));
            }
            let zone = if zone_str == "all" {
                ZoneTarget::All
            } else {
                let z: u8 = zone_str
                    .parse()
                    .map_err(|_| "不正なゾーン指定です".to_string())?;
                if z > 7 {
                    return Err("不正なゾーン指定です".into());
                }
                ZoneTarget::One(z)
            };
            let mut ctrl = Controller::open_default().map_err(|e| e.to_string())?;
            ctrl.apply(zone, &mode, &color, speed, brightness)
                .map_err(|e| e.to_string())?;
            Ok(())
        }
        "save" => {
            if !rest.is_empty() {
                return Err(format!("不明な引数です: {}", rest[0]));
            }
            let mut ctrl = Controller::open_default().map_err(|e| e.to_string())?;
            let ack = ctrl.save().map_err(|e| e.to_string())?;
            println!("{}", serde_json::json!({ "ack": ack }));
            Ok(())
        }
        other => Err(format!("未知のコマンドです: {other}")),
    }
}

fn main() -> ExitCode {
    if let Err(err) = run() {
        eprintln!("エラー: {err}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
