use cleanup_temp::cli::{parse_args, ParseOutcome};
use cleanup_temp::{print_list, run_with_io, Context};
use std::env;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process;

fn resolve_home() -> PathBuf {
    if let Some(h) = env::var_os("HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    PathBuf::from("/")
}

fn main() {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let arg_refs: Vec<&str> = raw_args.iter().map(String::as_str).collect();

    // Handle --help and --list before checking root EUID, matching cleanup-temp.py.
    match parse_args(&arg_refs) {
        Ok(parsed) if parsed.list => {
            let mut stdout = io::stdout().lock();
            print_list(&mut stdout);
            process::exit(0);
        }
        Err(ParseOutcome::Help(text)) => {
            print!("{text}");
            process::exit(0);
        }
        Err(ParseOutcome::Error(msg)) => {
            eprintln!("{msg}");
            process::exit(2);
        }
        Ok(_) => {}
    }

    // SAFETY: geteuid() is always safe on Linux.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "root では動かしません。自分のユーザーで実行してください (sudo が要る対象は途中で sudo を呼びます)。"
        );
        process::exit(2);
    }

    let stderr_is_tty = io::stderr().is_terminal();
    let stdin_is_tty = io::stdin().is_terminal();
    let mut ctx = Context::new(resolve_home());
    ctx.progress = stderr_is_tty;

    let stdin = io::stdin();
    let mut stdin_lock = stdin.lock();
    let stdout = io::stdout();
    let mut stdout_lock = stdout.lock();
    let stderr = io::stderr();
    let mut stderr_lock = stderr.lock();

    let rc = run_with_io(
        &arg_refs,
        &mut ctx,
        &mut stdin_lock,
        stdin_is_tty,
        &mut stdout_lock,
        &mut stderr_lock,
    );
    process::exit(rc);
}
