//! Native `strata-setup` launcher registering runtime GC roots and delegating to `setup.sh`.

use std::env;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use strata_cli::paths::{strata_data_dir, strata_source_dir, xdg_state_home};

fn normalize_setup_source(mut source: PathBuf) -> PathBuf {
    if source.file_name().and_then(|n| n.to_str()) == Some("terminal")
        && source.join("setup.py").is_file()
        && source.parent().is_some_and(|p| p.join("setup.sh").is_file())
        && let Some(parent) = source.parent()
    {
        source = parent.to_path_buf();
    }
    source
}

fn runtime_store_path(runtime_bin: &str) -> PathBuf {
    let p = Path::new(runtime_bin);
    // Strip trailing `/bin/strata-runtime` if present.
    if p.file_name().and_then(|n| n.to_str()) == Some("strata-runtime")
        && let Some(bin_dir) = p.parent()
        && bin_dir.file_name().and_then(|n| n.to_str()) == Some("bin")
        && let Some(store_root) = bin_dir.parent()
    {
        return store_root.to_path_buf();
    }
    p.to_path_buf()
}

fn main() {
    let extra_args: Vec<String> = env::args().skip(1).collect();
    let source = normalize_setup_source(strata_source_dir());
    let setup_sh = source.join("setup.sh");
    if !setup_sh.is_file() {
        eprintln!("Strataのソースが見つかりません: {}", source.display());
        process::exit(1);
    }

    let runtime_bin = env::var("STRATA_RUNTIME_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            eprintln!("strata-setup: STRATA_RUNTIME_BIN is not set");
            process::exit(1);
        });

    let runtime_store = runtime_store_path(&runtime_bin);
    if runtime_store.starts_with("/nix/store/") {
        let build_roots = xdg_state_home().join("strata/build-runtimes");
        if let Err(e) = fs::create_dir_all(&build_roots) {
            eprintln!("failed to create {}: {e}", build_roots.display());
            process::exit(1);
        }
        if let Some(base) = runtime_store.file_name() {
            let root_link = build_roots.join(base);
            let status = Command::new("nix-store")
                .args(["--add-root"])
                .arg(&root_link)
                .args(["--indirect", "--realise"])
                .arg(&runtime_store)
                .stdout(Stdio::null())
                .status();
            if let Ok(st) = status
                && !st.success()
            {
                process::exit(st.code().unwrap_or(1));
            }
        }
    }

    if let Err(e) = env::set_current_dir(&source) {
        eprintln!("strata-setup: cannot chdir to {}: {e}", source.display());
        process::exit(1);
    }

    let data_dir = strata_data_dir();
    let err = Command::new(&runtime_bin)
        .arg("bash")
        .arg(&setup_sh)
        .arg("--data-dir")
        .arg(&data_dir)
        .args(&extra_args)
        .exec();
    eprintln!("strata-setup: failed to exec {runtime_bin}: {err}");
    process::exit(127);
}
