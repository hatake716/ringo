use std::env;
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match win11_vm::looking_glass::run(&args) {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("win11-looking-glass: {err}");
            let _ = Command::new("notify-send")
                .args(["-u", "critical", "Windows 11 / Looking Glass", &err])
                .status();
            ExitCode::from(1)
        }
    }
}
