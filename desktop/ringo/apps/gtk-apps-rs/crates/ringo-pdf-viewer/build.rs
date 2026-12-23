fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    pkg_config::Config::new()
        .probe("poppler-glib")
        .expect("poppler-glib pkg-config library is required");
}
