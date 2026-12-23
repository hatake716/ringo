use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let code = win11_vm::gpu_lifecycle::run(&args);
    ExitCode::from(code as u8)
}
