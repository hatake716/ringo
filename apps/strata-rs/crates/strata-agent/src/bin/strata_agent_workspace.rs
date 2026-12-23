//! `strata-agent-workspace`: show or atomically configure the default workspace for Strata agent.

use std::env;
use std::process;
use strata_agent::launcher::{read_config, selected_workspace, write_workspace};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("-h" | "--help")) {
        println!("Usage: strata-agent-workspace [PATH]");
        process::exit(0);
    }
    let target = args.first().filter(|s| !s.is_empty()).map(String::as_str);
    let mut config = match read_config() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("strata-agent: {e}");
            process::exit(1);
        }
    };
    let root = match selected_workspace(&config, target) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("strata-agent: {e}");
            process::exit(1);
        }
    };
    if target.is_some()
        && let Err(e) = write_workspace(&mut config, &root)
    {
        eprintln!("strata-agent: {e}");
        process::exit(1);
    }
    println!("{}", root.display());
}
