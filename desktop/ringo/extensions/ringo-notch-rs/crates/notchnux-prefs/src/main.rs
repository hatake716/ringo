//! Self-check CLI binary for `notchnux-prefs` used by Nix `installCheckPhase`.

use notchnux_core::config::{BLUR_PRESETS, FEATURE_DEFS, TAB_DEFS};

fn main() {
    if std::env::args().any(|a| a == "--self-check") {
        println!(
            "{{\"ok\":true,\"app\":\"notchnux-prefs\",\"tabs\":{},\"features\":{},\"blur_presets\":{}}}",
            TAB_DEFS.len(),
            FEATURE_DEFS.len(),
            BLUR_PRESETS.len()
        );
        return;
    }
    eprintln!("Usage: notchnux-prefs-check --self-check");
    std::process::exit(2);
}
