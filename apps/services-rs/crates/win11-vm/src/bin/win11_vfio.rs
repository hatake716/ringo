use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match win11_vm::vfio_guard::run_args(&args) {
        Ok(msg) => {
            println!("{msg}");
            ExitCode::SUCCESS
        }
        Err((code, msg)) => {
            if code == 2 {
                eprintln!("{msg}");
            } else {
                eprintln!("win11-vfio: {msg}");
            }
            ExitCode::from(code as u8)
        }
    }
}
