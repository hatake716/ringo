fn main() {
    pkg_config::Config::new()
        .probe("libnautilus-extension-4")
        .expect("libnautilus-extension-4 pkg-config library must be installed");
}
