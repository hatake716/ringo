fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    pkg_config::Config::new()
        .atleast_version("2.48")
        .probe("librsvg-2.0")
        .expect("librsvg-2.0 >= 2.48 is required");
}
