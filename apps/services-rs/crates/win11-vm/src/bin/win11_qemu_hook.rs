//! libvirt invokes this hook synchronously with the domain XML on stdin.
use std::env;
use std::fs;
use std::io;
use std::process::{Command, ExitCode, ExitStatus};
use win11_vm::{gpu_lifecycle::PathsConfig, DOMAIN};

const SHM_ARGS: &[&str] = &["--create", "--prefix=/dev/shm/looking-glass-win11"];
const RETURN_ARGS: &[&str] = &["start", "--no-block", "win11-gpu-return.service"];

#[derive(Debug)]
enum HookError {
    Io(io::Error),
    Child(ExitStatus),
}

impl From<io::Error> for HookError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn dispatch(
    args: &[String],
    paths: &PathsConfig,
    mut run: impl FnMut(&str, &[&str]) -> Result<(), HookError>,
) -> Result<(), HookError> {
    if args.first().map(String::as_str) != Some(DOMAIN) {
        return Ok(());
    }
    let [_, operation, stage, ..] = args else {
        return Err(io::Error::other("libvirt operation and phase are required").into());
    };
    match (operation.as_str(), stage.as_str()) {
        ("prepare", "begin") => {
            run("systemd-tmpfiles", SHM_ARGS)?;
            run("win11-gpu", &["preflight"])?;
        }
        ("start", "begin") => {
            // QEMU can use the GPU even if the subsequent startup fails.
            fs::File::create(&paths.vm_used)?;
        }
        ("started", "begin") => {
            match fs::remove_file(&paths.reboot) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                result => result?,
            }
            run("systemd-tmpfiles", SHM_ARGS)?;
        }
        ("release", "end") => {
            // Returning a GPU in the synchronous hook would block libvirtd.
            if paths.vm_used.try_exists()? || paths.prepared.try_exists()? {
                run("systemctl", RETURN_ARGS)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    let result = dispatch(&args, &PathsConfig::default(), |program, args| {
        // Inherit stdin for preflight and stderr for libvirt's startup diagnostic.
        let status = Command::new(program).args(args).status()?;
        if status.success() {
            Ok(())
        } else {
            Err(HookError::Child(status))
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        // The launcher displays the last stderr line, including the reason preflight refused.
        Err(HookError::Child(status)) => ExitCode::from(status.code().unwrap_or(1) as u8),
        Err(HookError::Io(e)) => {
            eprintln!("win11-qemu-hook: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn event(domain: &str, operation: &str, stage: &str) -> Vec<String> {
        [domain, operation, stage, "-"].map(String::from).to_vec()
    }

    #[test]
    fn qemu_hook_dispatches_only_win11_lifecycle_events() {
        let dir = tempdir().unwrap();
        let paths = PathsConfig {
            vm_used: dir.path().join("used"),
            prepared: dir.path().join("prepared"),
            reboot: dir.path().join("reboot"),
            ..PathsConfig::default()
        };
        let calls = |domain, operation, stage| {
            let mut invoked = Vec::new();
            dispatch(&event(domain, operation, stage), &paths, |program, args| {
                invoked.push(format!("{program} {}", args.join(" ")));
                Ok(())
            })
            .unwrap();
            invoked
        };

        let tmpfiles = "systemd-tmpfiles --create --prefix=/dev/shm/looking-glass-win11";
        let enqueue = "systemctl start --no-block win11-gpu-return.service";
        assert!(calls("other", "start", "begin").is_empty());
        assert!(!paths.vm_used.exists());
        assert!(calls(DOMAIN, "release", "end").is_empty());
        assert_eq!(
            calls(DOMAIN, "prepare", "begin"),
            [tmpfiles, "win11-gpu preflight"]
        );
        fs::write(&paths.prepared, "").unwrap();
        assert_eq!(calls(DOMAIN, "release", "end"), [enqueue]);
        fs::remove_file(&paths.prepared).unwrap();
        assert!(calls(DOMAIN, "start", "begin").is_empty());
        assert!(paths.vm_used.exists());
        fs::write(&paths.reboot, "").unwrap();
        assert_eq!(calls(DOMAIN, "started", "begin"), [tmpfiles]);
        assert!(!paths.reboot.exists());
        assert_eq!(calls(DOMAIN, "started", "begin"), [tmpfiles]);
        assert!(calls(DOMAIN, "stopped", "end").is_empty());
        assert_eq!(calls(DOMAIN, "release", "end"), [enqueue]);
    }

    #[test]
    fn qemu_hook_aborts_before_preflight_if_shared_memory_setup_fails() {
        let mut commands = Vec::new();
        let result = dispatch(
            &event(DOMAIN, "prepare", "begin"),
            &PathsConfig::default(),
            |cmd, _| {
                commands.push(cmd.to_owned());
                Err(io::Error::other("tmpfiles failed").into())
            },
        );
        assert!(result.is_err());
        assert_eq!(commands, ["systemd-tmpfiles"]);
    }
}
