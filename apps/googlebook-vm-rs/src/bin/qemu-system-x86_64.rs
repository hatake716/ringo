use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, FileTypeExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use googlebook_vm::{asset, exec, report, util_linux};

const PRIVATE: &str = "--googlebook-private-dri";
const DRI: &str = "/dev/dri";
const PCI: &str = "pci-0000:06:00.0";

fn node_name<'a>(node: &'a Path, prefix: &str) -> Option<&'a OsStr> {
    let name = node.file_name()?;
    let suffix = name.as_bytes().strip_prefix(prefix.as_bytes())?;
    (node.parent() == Some(Path::new(DRI))
        && !suffix.is_empty()
        && suffix.iter().all(u8::is_ascii_digit))
    .then_some(name)
}

fn device(kind: &str, prefix: &str) -> io::Result<(PathBuf, OsString)> {
    let link = Path::new(DRI).join("by-path").join(format!("{PCI}-{kind}"));
    let node = fs::canonicalize(&link)?;
    let name = node_name(&node, prefix)
        .filter(|_| fs::metadata(&node).is_ok_and(|metadata| metadata.file_type().is_char_device()))
        .ok_or_else(|| io::Error::other(format!("unexpected DRM device {}", node.display())))?;
    Ok((link, name.to_owned()))
}

fn mount(args: &[&OsStr], stdin: Stdio) -> io::Result<()> {
    let status = Command::new(util_linux("mount"))
        .arg("--no-mtab")
        .args(args)
        .stdin(stdin)
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("mount failed ({status})")));
    }
    Ok(())
}

fn isolate_gpu() -> io::Result<()> {
    let devices = [device("render", "renderD")?, device("card", "card")?];
    let host_dri = File::open(DRI)?;
    mount(
        &[
            "-t".as_ref(),
            "tmpfs".as_ref(),
            "-o".as_ref(),
            "size=64k,mode=0755,nosuid,nodev,noexec".as_ref(),
            "tmpfs".as_ref(),
            DRI.as_ref(),
        ],
        Stdio::inherit(),
    )?;
    fs::create_dir(Path::new(DRI).join("by-path"))?;
    for (link, name) in devices {
        let target = Path::new(DRI).join(&name);
        File::create_new(&target)?;
        // Pass the original directory as the mount helper's fd 0. This lets
        // the helper bind the host node after tmpfs has hidden /dev/dri.
        let source = Path::new("/proc/self/fd/0").join(&name);
        mount(
            &[
                "--no-canonicalize".as_ref(),
                "--bind".as_ref(),
                source.as_os_str(),
                target.as_os_str(),
            ],
            host_dri.try_clone()?.into(),
        )?;
        symlink(Path::new("..").join(name), link)?;
    }
    Ok(())
}

fn run() -> io::Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    if args.peek().is_none_or(|arg| arg != PRIVATE) {
        return exec(
            Command::new(util_linux("unshare"))
                .args([
                    "--user",
                    "--map-current-user",
                    "--mount",
                    "--propagation",
                    "private",
                    "--keep-caps",
                ])
                .arg(env::current_exe()?)
                .arg(PRIVATE)
                .args(args),
        );
    }
    args.next();
    isolate_gpu()?;
    let renderer = asset(
        option_env!("GOOGLEBOOK_RENDERER"),
        "../../graphics/virglrenderer/lib/libvirglrenderer.so.1",
    )?;
    let mut preload = OsString::from("LD_PRELOAD=");
    preload.push(renderer);
    let mut path = OsString::from("/run/current-system/sw/bin:");
    path.push(
        env::var_os("PATH")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin".into()),
    );
    exec(
        Command::new(util_linux("setpriv"))
            .env("PATH", path)
            .args([
                "--no-new-privs",
                "--bounding-set=-all",
                "--ambient-caps=-all",
                "--inh-caps=-all",
            ])
            .arg(option_env!("GOOGLEBOOK_ENV").unwrap_or("/run/current-system/sw/bin/env"))
            .arg(preload)
            .arg(
                option_env!("GOOGLEBOOK_QEMU")
                    .unwrap_or("/run/current-system/sw/bin/qemu-system-x86_64"),
            )
            .args(args),
    )
}

fn main() -> ExitCode {
    report("Googlebook OS QEMU", run())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_matching_drm_nodes_directly_under_dev_dri() {
        for (path, prefix, valid) in [
            ("/dev/dri/renderD128", "renderD", true),
            ("/dev/dri/card10", "card", true),
            ("/dev/dri/card1", "renderD", false),
            ("/dev/dri/renderD", "renderD", false),
            ("/dev/dri/renderD128extra", "renderD", false),
            ("/dev/dri/by-path/card1", "card", false),
            ("/tmp/card1", "card", false),
        ] {
            assert_eq!(
                node_name(Path::new(path), prefix).is_some(),
                valid,
                "{path}"
            );
        }
    }
}
