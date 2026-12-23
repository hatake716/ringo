//! Chromium app-mode launcher for Google Calendar (`org.nixos.GoogleCalendar`).

use std::ffi::OsString;
use std::process::ExitCode;

use web_launchers_rs::{StandardAppSpec, run_standard_app};

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    run_standard_app(
        StandardAppSpec {
            prog: "google-calendar",
            version: "1.0.0",
            app_name: "nixos-google-calendar",
            app_class: "org.nixos.GoogleCalendar",
            app_url: "https://calendar.google.com/?hl=ja",
            window_size: "1280,840",
            chromium_env: "CHROMIUM_BIN",
            chromium_fallback: "@chromium@",
            extra_args: vec!["--disable-extensions".to_string()],
            retire_legacy_ext: false,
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
    fn google_calendar_command_flags_match_contract() {
        let spec = StandardAppSpec {
            prog: "google-calendar",
            version: "1.0.0",
            app_name: "nixos-google-calendar",
            app_class: "org.nixos.GoogleCalendar",
            app_url: "https://calendar.google.com/?hl=ja",
            window_size: "1280,840",
            chromium_env: "CHROMIUM_BIN",
            chromium_fallback: "@chromium@",
            extra_args: vec!["--disable-extensions".to_string()],
            retire_legacy_ext: false,
            refuse_symlinks: false,
        };
        let cmd = build_standard_command(&spec, "/bin/chromium", Path::new("/tmp/profile"));
        assert!(cmd.contains(&"--app=https://calendar.google.com/?hl=ja".to_string()));
        assert!(cmd.contains(&"--class=org.nixos.GoogleCalendar".to_string()));
        assert!(cmd.contains(&"--user-data-dir=/tmp/profile".to_string()));
        assert!(cmd.contains(&"--disable-extensions".to_string()));
        assert!(cmd.contains(&"--render-node-override=/dev/dri/by-path/pci-0000:06:00.0-render".to_string()));
    }
}
