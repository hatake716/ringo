use std::env;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, io};

use tempfile::Builder;

const DEFAULT_HOOK_PATH: &str = "/var/lib/libvirt/hooks/qemu.d/win11-vfio";
const DEFAULT_RULES_DEST: &str = "/run/udev/rules.d/71-win11-gpu.rules";

pub fn known_old_hook(observed: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|candidate| candidate == observed)
}

pub fn run_args(args: &[String]) -> Result<i32, (i32, String)> {
    if args.first().map(String::as_str) == Some("--check") {
        if args.len() < 3 {
            return Err((2, String::new()));
        }
        let observed = &args[1];
        let allowed = &args[2..];
        return Ok(if known_old_hook(observed, allowed) {
            0
        } else {
            1
        });
    }

    if args.len() < 2 {
        return Err((
            2,
            "使用方法: win11-gpu-hook-upgrade 旧フック 新フック [追加の旧フック...]".to_string(),
        ));
    }

    let rules_src = PathBuf::from(env::var_os("WIN11_GPU_RULES").unwrap_or_default());
    let udevadm = env::var("WIN11_UDEVADM").unwrap_or_default();

    let mut allowed = vec![args[0].clone()];
    allowed.extend_from_slice(&args[2..]);

    upgrade_hook(
        Path::new(DEFAULT_HOOK_PATH),
        &allowed,
        Path::new(&args[1]),
        &rules_src,
        Path::new(DEFAULT_RULES_DEST),
        &udevadm,
    )
    .map(|()| 0)
    .map_err(|e| (1, e))
}

pub fn upgrade_hook(
    hook_path: &Path,
    allowed_old: &[String],
    new_hook: &Path,
    rules_src: &Path,
    rules_dest: &Path,
    udevadm_bin: &str,
) -> Result<(), String> {
    let meta = match fs::symlink_metadata(hook_path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("フックの確認に失敗: {e}")),
    };
    if !meta.file_type().is_symlink() {
        return Ok(());
    }
    let observed = fs::canonicalize(hook_path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| {
            fs::read_link(hook_path)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
    if !known_old_hook(&observed, allowed_old) {
        return Ok(());
    }

    if rules_src.as_os_str().is_empty() || udevadm_bin.is_empty() {
        return Err("WIN11_GPU_RULES と WIN11_UDEVADM を設定してください".into());
    }
    let parent = rules_dest
        .parent()
        .ok_or("udev rules の親ディレクトリがありません")?;
    fs::create_dir_all(parent).map_err(|e| format!("udev rules dir 作成失敗: {e}"))?;
    let mut staged_rules = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| format!("udev rules 一時ファイル作成失敗: {e}"))?;
    let mut source =
        fs::File::open(rules_src).map_err(|e| format!("udev rules 読み込み失敗: {e}"))?;
    io::copy(&mut source, staged_rules.as_file_mut())
        .map_err(|e| format!("udev rules コピー失敗: {e}"))?;
    staged_rules
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("udev rules 権限設定失敗: {e}"))?;
    staged_rules
        .persist(rules_dest)
        .map_err(|e| format!("udev rules 配置失敗: {e}"))?;

    let status = Command::new(udevadm_bin)
        .args(["control", "--reload-rules"])
        .status()
        .map_err(|e| format!("udevadm 実行失敗: {e}"))?;
    if !status.success() {
        return Err("udevadm control --reload-rules が失敗しました".to_string());
    }

    let hook_dir = hook_path
        .parent()
        .ok_or_else(|| "フックの親ディレクトリがありません".to_string())?;
    let temp = Builder::new()
        .prefix(".win11-upgrade.")
        .tempdir_in(hook_dir)
        .map_err(|e| format!("一時ディレクトリ作成失敗: {e}"))?;
    let staged = temp.path().join("hook");
    symlink(new_hook, &staged).map_err(|e| format!("シンボリックリンク作成失敗: {e}"))?;
    fs::rename(&staged, hook_path).map_err(|e| format!("フック差し替え失敗: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_mode_matches_exact_strings_only() {
        assert_eq!(
            run_args(&[
                "--check".into(),
                "/old/original".into(),
                "/old/original".into(),
                "/old/intermediate".into()
            ]),
            Ok(0)
        );
        assert_eq!(
            run_args(&[
                "--check".into(),
                "/old/intermediate".into(),
                "/old/original".into(),
                "/old/intermediate".into()
            ]),
            Ok(0)
        );
        assert_eq!(
            run_args(&[
                "--check".into(),
                "/future/fixed".into(),
                "/old/original".into(),
                "/old/intermediate".into()
            ]),
            Ok(1)
        );
        assert_eq!(
            run_args(&[
                "--check".into(),
                "/old/original-custom".into(),
                "/old/original".into()
            ]),
            Ok(1)
        );
        assert_eq!(run_args(&["--check".into(), "/a".into()]).unwrap_err().0, 2);
    }

    #[test]
    fn upgrade_replaces_only_known_old_hook_symlink() {
        let dir = tempfile::TempDir::new().unwrap();
        let old_target = dir.path().join("old-hook");
        let new_target = dir.path().join("new-hook");
        let rules_src = dir.path().join("src.rules");
        let rules_dest = dir.path().join("run/udev/rules.d/71-win11-gpu.rules");
        fs::write(&old_target, "old").unwrap();
        fs::write(&new_target, "new").unwrap();
        fs::write(&rules_src, "ACTION==\"add\"\n").unwrap();

        let hook_dir = dir.path().join("hooks/qemu.d");
        fs::create_dir_all(&hook_dir).unwrap();
        let hook_path = hook_dir.join("win11-vfio");
        symlink(&old_target, &hook_path).unwrap();

        let mock_udev = dir.path().join("udevadm");
        fs::write(&mock_udev, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&mock_udev, fs::Permissions::from_mode(0o755)).unwrap();

        // Unknown hook must stay untouched
        upgrade_hook(
            &hook_path,
            &["/other/hook".into()],
            &new_target,
            &rules_src,
            &rules_dest,
            mock_udev.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(
            fs::canonicalize(&hook_path).unwrap(),
            fs::canonicalize(&old_target).unwrap()
        );
        assert!(!rules_dest.exists());

        // Reinstalling replaces the rule symlink itself.
        let stale_rules = dir.path().join("old.rules");
        fs::write(&stale_rules, "unchanged").unwrap();
        fs::create_dir_all(rules_dest.parent().unwrap()).unwrap();
        symlink(&stale_rules, &rules_dest).unwrap();

        // Known old hook is atomically replaced
        let old_canon = fs::canonicalize(&old_target)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        upgrade_hook(
            &hook_path,
            &[old_canon],
            &new_target,
            &rules_src,
            &rules_dest,
            mock_udev.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(
            fs::canonicalize(&hook_path).unwrap(),
            fs::canonicalize(&new_target).unwrap()
        );
        assert_eq!(
            fs::read_to_string(&rules_dest).unwrap(),
            "ACTION==\"add\"\n"
        );
        assert_eq!(fs::read_to_string(stale_rules).unwrap(), "unchanged");
    }
}
