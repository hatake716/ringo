//! Native Rust host MCP tools and launcher for Strata (`strata-agent`).

pub mod launcher;
pub mod server;
pub mod supervise;
pub mod workspace;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    use tempfile::TempDir;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn call_ok(ws: &workspace::Workspace, name: &str, args: Value) -> Value {
        let cancel = AtomicBool::new(false);
        let resp = ws.call(name, &args, &cancel).unwrap();
        assert_eq!(resp["isError"], false, "{resp}");
        let txt = resp["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(txt).unwrap()
    }

    #[test]
    fn write_read_edit_preserves_mode_and_rejects_accidental_overwrite() {
        let tmp = TempDir::new().unwrap();
        let ws = workspace::Workspace::new(tmp.path()).unwrap();
        call_ok(&ws, "write_file", json!({"path": "sub/example.txt", "content": "apple\npear\n"}));
        let err = ws
            .call(
                "write_file",
                &json!({"path": "sub/example.txt", "content": "oops"}),
                &AtomicBool::new(false),
            )
            .unwrap_err();
        assert!(err.contains("already exists"), "{err}");

        let target = tmp.path().join("sub/example.txt");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        let read_res = call_ok(
            &ws,
            "read_file",
            json!({"path": target.to_string_lossy(), "start_line": 2, "max_lines": 1}),
        );
        assert_eq!(read_res["content"], "2: pear");

        let edit_res = call_ok(
            &ws,
            "edit_file",
            json!({"path": "sub/example.txt", "old_text": "pear", "new_text": "桃"}),
        );
        assert_eq!(edit_res["replacements"], 1);
        assert_eq!(fs::read_to_string(&target).unwrap(), "apple\n桃\n");
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn repeated_edits_require_explicit_replace_all() {
        let tmp = TempDir::new().unwrap();
        let ws = workspace::Workspace::new(tmp.path()).unwrap();
        call_ok(&ws, "write_file", json!({"path": "file", "content": "apple apple"}));
        let err = ws
            .call(
                "edit_file",
                &json!({"path": "file", "old_text": "apple", "new_text": "pear"}),
                &AtomicBool::new(false),
            )
            .unwrap_err();
        assert!(err.contains("matched 2"), "{err}");

        call_ok(
            &ws,
            "edit_file",
            json!({"path": "file", "old_text": "apple", "new_text": "pear", "replace_all": true}),
        );
        assert_eq!(fs::read_to_string(tmp.path().join("file")).unwrap(), "pear pear");

        assert!(
            ws.call(
                "edit_file",
                &json!({"path": "file", "old_text": "", "new_text": "prefix"}),
                &AtomicBool::new(false),
            )
            .is_err()
        );
    }

    #[test]
    fn external_files_support_parent_absolute_and_symlink_paths() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("workspace");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let external_file = outside.join("fixture.txt");
        fs::write(&external_file, "before").unwrap();
        symlink(&outside, root.join("linked")).unwrap();
        symlink(&external_file, root.join("file-link")).unwrap();

        let ws = workspace::Workspace::new(&root).unwrap();
        for p in [
            "../outside/fixture.txt",
            external_file.to_str().unwrap(),
            "linked/fixture.txt",
            "file-link",
        ] {
            assert_eq!(call_ok(&ws, "read_file", json!({"path": p}))["content"], "1: before");
            assert!(
                ws.call(
                    "write_file",
                    &json!({"path": p, "content": "unintended"}),
                    &AtomicBool::new(false)
                )
                .is_err()
            );
            call_ok(&ws, "write_file", json!({"path": p, "content": "changed", "overwrite": true}));
            assert_eq!(fs::read_to_string(&external_file).unwrap(), "changed");
            let edit = call_ok(&ws, "edit_file", json!({"path": p, "old_text": "changed", "new_text": "before"}));
            assert_eq!(edit["path"], external_file.to_string_lossy().as_ref());
        }
        assert!(root.join("file-link").symlink_metadata().unwrap().file_type().is_symlink());
        call_ok(&ws, "write_file", json!({"path": "linked/new/subfile.txt", "content": "external creation"}));
        assert_eq!(fs::read_to_string(outside.join("new/subfile.txt")).unwrap(), "external creation");
    }

    #[test]
    fn limits_validation_and_bounded_listing() {
        let tmp = TempDir::new().unwrap();
        let ws = workspace::Workspace::new(tmp.path()).unwrap();
        let large = tmp.path().join("large");
        fs::File::create(&large)
            .unwrap()
            .set_len((workspace::MAX_FILE_BYTES + 1) as u64)
            .unwrap();
        assert!(
            ws.call("read_file", &json!({"path": "large"}), &AtomicBool::new(false))
                .is_err()
        );
        for i in 0..8 {
            fs::write(tmp.path().join(format!("file{i}")), "").unwrap();
        }
        let listing = call_ok(&ws, "list_files", json!({"max_entries": 3}));
        assert_eq!(listing["entries"].as_array().unwrap().len(), 3);
        assert_eq!(listing["truncated"], true);
        assert!(
            ws.call("workspace_info", &json!({"unexpected": true}), &AtomicBool::new(false))
                .is_err()
        );
    }

    #[test]
    fn host_environment_and_workspace_validation() {
        let _guard = ENV_LOCK.lock().unwrap();
        let prev: HashMap<String, String> = std::env::vars().collect();
        unsafe {
            std::env::set_var("PATH", "/custom/bin:/host/bin");
            std::env::set_var("DISPLAY", ":99");
            std::env::set_var("WAYLAND_DISPLAY", "wayland-test");
        }
        let env = launcher::host_environment(
            Path::new("/project"),
            Some("/provided/bin"),
            Some("/provided/bin/bash"),
            Some("/test/askpass"),
        );
        let segs: Vec<&str> = env["PATH"].split(':').collect();
        assert_eq!(&segs[..3], &["/provided/bin", "/custom/bin", "/host/bin"]);
        assert!(segs.contains(&"/run/wrappers/bin"));
        assert!(segs.contains(&"/run/current-system/sw/bin"));
        assert_eq!(env["STRATA_AGENT_WORKSPACE"], "/project");
        assert_eq!(env["SUDO_ASKPASS"], "/test/askpass");
        assert_eq!(env["DISPLAY"], ":99");
        assert_eq!(env["WAYLAND_DISPLAY"], "wayland-test");

        for (k, _) in std::env::vars() {
            if !prev.contains_key(&k) {
                unsafe { std::env::remove_var(&k) };
            }
        }
        for (k, v) in prev {
            unsafe { std::env::set_var(&k, v) };
        }

        assert!(launcher::validate_workspace("relative").is_err());
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("file");
        fs::write(&file, "x").unwrap();
        assert!(launcher::validate_workspace(file.to_str().unwrap()).is_err());
        symlink("/etc", tmp.path().join("alias")).unwrap();
        assert_eq!(
            launcher::validate_workspace(tmp.path().join("alias").to_str().unwrap()).unwrap(),
            PathBuf::from("/etc")
        );
    }
}
