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
const BACKUP_UUID_FILE: &str = "/etc/ringo/backup-uuid";

fn resolve_expected_uuid_from(env_val: Option<&str>, file_path: &Path) -> io::Result<String> {
    if let Some(raw) = env_val {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if let Ok(raw) = fs::read_to_string(file_path) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    Err(io::Error::other(format!(
        "backup UUID is not configured (set GOOGLEBOOK_BACKUP_UUID or {BACKUP_UUID_FILE})"
    )))
}

fn resolve_expected_uuid() -> io::Result<String> {
    let env_val = env::var("GOOGLEBOOK_BACKUP_UUID").ok();
    resolve_expected_uuid_from(env_val.as_deref(), Path::new(BACKUP_UUID_FILE))
}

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
    let expected_uuid = resolve_expected_uuid()?;
    let uuid = Command::new(util_linux("findmnt"))
        .args(["--noheadings", "--mountpoint", SHARE, "--output", "UUID"])
        .stderr(Stdio::inherit())
        .output()?;
    if uuid.status.success() && uuid.stdout.trim_ascii_end() == expected_uuid.as_bytes() {
        let block = fs::metadata(Path::new("/dev/disk/by-uuid").join(&expected_uuid))?;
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

    #[test]
    fn resolves_backup_uuid_from_env_or_file_and_fails_closed() {
        let unique = format!(
            "ringo-serve-backup-uuid-test-{}",
            std::process::id()
        );
        let dir = env::temp_dir().join(unique);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("backup-uuid");

        // Missing file and no env fails closed.
        assert!(resolve_expected_uuid_from(None, &file).is_err());

        // Blank file and blank env also fails closed.
        fs::write(&file, "  \n").unwrap();
        assert!(resolve_expected_uuid_from(Some("   "), &file).is_err());

        // File fallback succeeds when non-empty.
        fs::write(&file, "11111111-2222-3333-4444-555555555555\n").unwrap();
        assert_eq!(
            resolve_expected_uuid_from(None, &file).unwrap(),
            "11111111-2222-3333-4444-555555555555"
        );

        // Env overrides file when provided.
        assert_eq!(
            resolve_expected_uuid_from(Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"), &file)
                .unwrap(),
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
