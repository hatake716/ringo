//! Chromium app-mode launcher for Google Photos (`org.nixos.GooglePhotos`).

use std::ffi::OsString;
use std::process::ExitCode;

use web_launchers_rs::{StandardAppSpec, run_standard_app};

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    run_standard_app(
        StandardAppSpec {
            prog: "google-photos",
            version: "1.1.0",
            app_name: "nixos-google-photos",
            app_class: "org.nixos.GooglePhotos",
            app_url: "https://photos.google.com/login",
            window_size: "1280,840",
            chromium_env: "CHROMIUM_BIN",
            chromium_fallback: "@chromium@",
            extra_args: vec!["--disable-extensions".to_string()],
            retire_legacy_ext: true,
            refuse_symlinks: false,
        },
        &args,
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use web_launchers_rs::{StandardAppSpec, build_standard_command};

    #[test]
    fn google_photos_command_flags_match_contract() {
        let spec = StandardAppSpec {
            prog: "google-photos",
            version: "1.1.0",
            app_name: "nixos-google-photos",
            app_class: "org.nixos.GooglePhotos",
            app_url: "https://photos.google.com/login",
            window_size: "1280,840",
            chromium_env: "CHROMIUM_BIN",
            chromium_fallback: "@chromium@",
            extra_args: vec!["--disable-extensions".to_string()],
            retire_legacy_ext: true,
            refuse_symlinks: false,
        };
        let cmd = build_standard_command(&spec, "/bin/chromium", Path::new("/tmp/profile"));
        assert!(cmd.contains(&"--app=https://photos.google.com/login".to_string()));
        assert!(cmd.contains(&"--class=org.nixos.GooglePhotos".to_string()));
        assert!(cmd.contains(&"--disable-extensions".to_string()));
    }
}
