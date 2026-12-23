//! Release an idle Strata worker before libvirt assigns the shared GPU to Windows.

use std::process;
use strata_cli::release::run_default_release;

fn main() {
    if let Err(err) = run_default_release() {
        eprintln!("{err}");
        process::exit(1);
    }
}
