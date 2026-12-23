use std::env;
use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use googlebook_vm::{exec, report};

const URI: &str = "qemu:///session";
const VM: &str = "googlebook-os";

fn virsh(program: &Path, verb: &str) -> Command {
    let mut command = Command::new(program);
    command.env("LC_ALL", "C").args(["-c", URI, verb, VM]);
    command
}

fn has_state(program: &Path, state: &[u8]) -> io::Result<bool> {
    let output = virsh(program, "domstate")
        .stderr(Stdio::inherit())
        .output()?;
    Ok(output.status.success() && output.stdout.trim_ascii_end() == state)
}

fn start_if_off(program: &Path) -> io::Result<()> {
    if has_state(program, b"shut off")? {
        let started = virsh(program, "start").stdout(Stdio::null()).status()?;
        // A concurrent launcher may already have started the domain.
        if !started.success() && !has_state(program, b"running")? {
            return Err(io::Error::other("could not start googlebook-os"));
        }
    }
    Ok(())
}

fn viewer(program: &str, display: Option<&OsStr>) -> Command {
    let mut command = Command::new(program);
    if display.is_some_and(|value| !value.is_empty()) {
        command.env("GDK_BACKEND", "x11");
    }
    // SPICE GL uses EGL on Xwayland. Leave keyboard focus with the active app.
    command.env("SPICE_NOGRAB", "1").args([
        "--name=googlebook-os",
        "--class=googlebook-os",
        "--connect",
        URI,
        "--attach",
        "--wait",
        "--full-screen",
        VM,
    ]);
    command
}

fn run() -> io::Result<()> {
    start_if_off(Path::new(
        option_env!("GOOGLEBOOK_VIRSH").unwrap_or("virsh"),
    ))?;
    exec(&mut viewer(
        option_env!("GOOGLEBOOK_VIEWER").unwrap_or("virt-viewer"),
        env::var_os("DISPLAY").as_deref(),
    ))
}

fn main() -> ExitCode {
    report("open-googlebook-os", run())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn session_start_and_races() {
        let dir = env::temp_dir().join(format!("googlebook-virsh-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mock = dir.join("virsh");
        // Record each call without contacting libvirt.
        fs::write(&mock, r#"#!/bin/sh
set -eu
cd "${0%/*}"
[ "$LC_ALL" = C ] && [ "$1" = -c ] && [ "$2" = qemu:///session ] && [ "$4" = googlebook-os ] || exit 2
echo "$3" >> calls
case "$3" in
  domstate) cat state ;;
  start) cp next-state state; [ -f start-ok ] ;;
esac
"#).unwrap();
        fs::set_permissions(&mock, fs::Permissions::from_mode(0o755)).unwrap();
        for (state, started, next, expected_calls, ok) in [
            ("running", false, "", "domstate\n", true),
            ("paused", false, "", "domstate\n", true),
            ("shut off", true, "running", "domstate\nstart\n", true),
            (
                "shut off",
                false,
                "running",
                "domstate\nstart\ndomstate\n",
                true,
            ),
            (
                "shut off",
                false,
                "shut off",
                "domstate\nstart\ndomstate\n",
                false,
            ),
        ] {
            fs::write(dir.join("calls"), "").unwrap();
            fs::write(dir.join("state"), state).unwrap();
            fs::write(dir.join("next-state"), next).unwrap();
            if started {
                fs::write(dir.join("start-ok"), "").unwrap();
            } else if dir.join("start-ok").exists() {
                fs::remove_file(dir.join("start-ok")).unwrap();
            }
            assert_eq!(start_if_off(&mock).is_ok(), ok);
            assert_eq!(
                fs::read_to_string(dir.join("calls")).unwrap(),
                expected_calls
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn viewer_keeps_focus_and_uses_x11_only_with_display() {
        for display in [None, Some(OsStr::new("")), Some(OsStr::new(":0"))] {
            let command = viewer("virt-viewer", display);
            let env: std::collections::HashMap<_, _> = command.get_envs().collect();
            assert_eq!(
                env.get(OsStr::new("SPICE_NOGRAB")),
                Some(&Some(OsStr::new("1")))
            );
            assert_eq!(
                env.get(OsStr::new("GDK_BACKEND")).copied().flatten(),
                display.filter(|s| !s.is_empty()).map(|_| OsStr::new("x11"))
            );
            assert_eq!(
                command.get_args().collect::<Vec<_>>(),
                [
                    "--name=googlebook-os",
                    "--class=googlebook-os",
                    "--connect",
                    URI,
                    "--attach",
                    "--wait",
                    "--full-screen",
                    VM
                ]
            );
        }
    }
}
