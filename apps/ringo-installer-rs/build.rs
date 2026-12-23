use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=RINGO_EMBLEM_GRID_PATH");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let src_path = match env::var("RINGO_EMBLEM_GRID_PATH") {
        Ok(p) if !p.is_empty() => PathBuf::from(p),
        _ => manifest_dir
            .join("../../desktop/ringo/shell/ringo-common/assets/ringo-emblem-grid.txt"),
    };

    println!("cargo:rerun-if-changed={}", src_path.display());

    let content = fs::read_to_string(&src_path).unwrap_or_else(|e| {
        panic!(
            "Failed to read Ringo emblem grid from {}: {e}",
            src_path.display()
        )
    });

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    fs::write(out_dir.join("ringo-emblem-grid.txt"), content)
        .expect("Failed to write emblem grid into OUT_DIR");
}
