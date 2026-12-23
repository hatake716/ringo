use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use googlebook_vm::{asset, exec, report, util_linux};

const SHARE: &str = "/mnt/backup";
const UUID: &str = "00000000-0000-0000-0000-000000000000";

fn is_probe(first: Option<&OsString>) -> bool {
    matches!(
        first.map(|arg| arg.as_bytes()),
        Some(b"--print-capabilities" | b"--version" | b"--help")
    )
}

fn pinned_args(args: Vec<OsString>) -> io::Result<Vec<OsString>> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected --shared-dir /mnt/backup",
        )
    };
    let mut found = false;
    let mut output = Vec::with_capacity(args.len());
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--shared-dir" {
            if args.next().as_deref() != Some(OsStr::new(SHARE)) {
                return Err(invalid());
            }
            output.extend([arg, ".".into()]);
            found = true;
        } else if let Some(path) = arg.as_bytes().strip_prefix(b"--shared-dir=") {
            if path != SHARE.as_bytes() {
                return Err(invalid());
            }
            output.push("--shared-dir=.".into());
            found = true;
        } else {
            output.push(arg);
        }
    }
    if !found {
        return Err(invalid());
    }
    Ok(output)
}

fn verify_mount() -> io::Result<()> {
    let uuid = Command::new(util_linux("findmnt"))
        .args(["--noheadings", "--mountpoint", SHARE, "--output", "UUID"])
        .stderr(Stdio::inherit())
        .output()?;
    if uuid.status.success() && uuid.stdout.trim_ascii_end() == UUID.as_bytes() {
        let block = fs::metadata(Path::new("/dev/disk/by-uuid").join(UUID))?;
        if block.file_type().is_block_device() && fs::metadata(".")?.dev() == block.rdev() {
            return Ok(());
        }
    }
    Err(io::Error::other(format!(
        "the backup filesystem is not mounted at {SHARE}"
    )))
}

fn run() -> io::Result<()> {
    let daemon = asset(
        option_env!("GOOGLEBOOK_VIRTIOFSD"),
        "virtiofsd-package/bin/virtiofsd",
    )?;
    let mut command = Command::new(daemon);
    command.env("PATH", "/run/current-system/sw/bin");
    let args: Vec<_> = env::args_os().skip(1).collect();
    if is_probe(args.first()) {
        return exec(command.args(args));
    }
    let args = pinned_args(args)?;
    // Pin the mounted directory across validation, exec and a lazy unmount.
    env::set_current_dir(SHARE)?;
    verify_mount()?;
    exec(command.args(args))
}

fn main() -> ExitCode {
    report("Googlebook OS backup", run())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn preserves_daemon_options_and_pins_both_spellings() {
        let opaque = OsString::from_vec(vec![0xff]);
        let mut original = args(&["--fd=7", "--shared-dir", SHARE]);
        original.push(opaque.clone());
        let mut expected = args(&["--fd=7", "--shared-dir", "."]);
        expected.push(opaque);
        assert_eq!(pinned_args(original).unwrap(), expected);
        assert_eq!(
            pinned_args(args(&["--shared-dir=/mnt/backup"])).unwrap(),
            args(&["--shared-dir=."])
        );
    }

    #[test]
    fn requires_exact_share_and_rejects_conflicting_options() {
        for invalid in [
            &[][..],
            &["--shared-dir"][..],
            &["--shared-dir", "/home"][..],
            &["--shared-dir=/mnt/backup/"][..],
            &["--shared-dir=/mnt/backup", "--shared-dir=/"][..],
        ] {
            assert!(pinned_args(args(invalid)).is_err());
        }
    }

    #[test]
    fn allows_libvirt_capability_queries_without_mount() {
        for arg in ["--print-capabilities", "--version", "--help"] {
            assert!(is_probe(Some(&arg.into())));
        }
        assert!(!is_probe(None));
        assert!(!is_probe(Some(&"--fd=7".into())));
    }
}
