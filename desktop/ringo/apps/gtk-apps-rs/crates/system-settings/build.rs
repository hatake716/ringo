fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    pkg_config::Config::new()
        .atleast_version("3.50")
        .probe("goa-1.0")
        .expect("goa-1.0 >= 3.50 is required");
    pkg_config::Config::new()
        .atleast_version("3.50")
        .probe("goa-backend-1.0")
        .expect("goa-backend-1.0 >= 3.50 is required");
}
