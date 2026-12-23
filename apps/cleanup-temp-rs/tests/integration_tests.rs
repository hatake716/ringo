use cleanup_temp::util::which;
use cleanup_temp::{
    attribute_store, collect_app_cache, collect_profile_gens, collect_steam_shaders,
    current_generation, disp_width, docker_size, du_measure, git_local_work, human,
    load_store_graph_sqlite, parse_args, parse_nix_gc, parse_vdf, realpath_best_effort,
    run_with_io, wrap, CategoryGroup, Collected, Context, Item, NixState, ParseOutcome, ProcIndex,
    StoreGraph, VdfNode, CATEGORIES, DAY,
};
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::io::Cursor;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

const FILE_ONLY: &str = "codex-staging,stale-tmp,app-cache,steam-shaders,dev-cache,trash";

fn set_mtime_nofollow(path: &Path, secs: i64) {
    let cstr = CString::new(path.as_os_str().as_bytes()).expect("valid path");
    let times = [
        libc::timespec {
            tv_sec: secs,
            tv_nsec: 0,
        },
        libc::timespec {
            tv_sec: secs,
            tv_nsec: 0,
        },
    ];
    // SAFETY: cstr is NUL-terminated and times points to 2 timespecs.
    let rc = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            cstr.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    assert_eq!(rc, 0, "utimensat failed for {}", path.display());
}

fn make_old(path: &Path, days: f64) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let target = (now - days * DAY) as i64;
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        set_mtime_nofollow(path, target);
        return;
    }
    fn walk_postorder(dir: &Path, target: i64) {
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if let Ok(m) = entry.metadata() {
                    if m.file_type().is_dir() {
                        walk_postorder(&p, target);
                    } else {
                        set_mtime_nofollow(&p, target);
                    }
                }
            }
        }
        set_mtime_nofollow(dir, target);
    }
    walk_postorder(path, target);
}

fn write_file_str(path: &Path, data: &str) -> PathBuf {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    fs::write(path, data).expect("write file");
    path.to_path_buf()
}

fn write_default(path: &Path) -> PathBuf {
    let data = "x".repeat(5000);
    write_file_str(path, &data)
}

fn chromium_cache(path: &Path) -> PathBuf {
    let data = if path.file_name().and_then(|s| s.to_str()) == Some("Cache") {
        path.join("Cache_Data")
    } else {
        path.to_path_buf()
    };
    write_file_str(&data.join("index"), "i");
    write_file_str(&data.join("index-dir/the-real-index"), "r");
    write_default(&data.join("0123456789abcdef_0"));
    path.to_path_buf()
}

struct Sandbox {
    _guard: TempDir,
    tmp: PathBuf,
    home: PathBuf,
    var_tmp: PathBuf,
    mountinfo: PathBuf,
    ctx: Context,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        fn restore_perms(dir: &Path) {
            if let Ok(rd) = fs::read_dir(dir) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if let Ok(meta) = entry.metadata() {
                        if meta.file_type().is_dir() {
                            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
                            restore_perms(&p);
                        }
                    }
                }
            }
        }
        restore_perms(&self.tmp);
    }
}

impl Sandbox {
    fn new() -> Self {
        let guard = tempfile::Builder::new()
            .prefix("cleanup-temp-test-")
            .tempdir()
            .expect("create tempdir");
        let tmp = realpath_best_effort(guard.path());
        let home = tmp.join("home");
        let var_tmp = tmp.join("var_tmp");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&var_tmp).unwrap();
        let mountinfo = tmp.join("mountinfo");
        fs::write(&mountinfo, "1 0 0:1 / / rw - ext4 /dev/root rw\n").unwrap();

        let mut ctx = Context::new(home.clone());
        ctx.var_tmp = var_tmp.clone();
        ctx.mountinfo = mountinfo.clone();
        ctx.system_profiles = tmp.join("profiles");
        ctx.coredump_dir = tmp.join("coredump");
        ctx.nix_log_dir = tmp.join("nixlog");
        ctx.nix_db_path = tmp.join("nonexistent-db.sqlite");
        ctx.use_flatpak = false;
        ctx.include_journal_info = false;

        Self {
            _guard: guard,
            tmp,
            home,
            var_tmp,
            mountinfo,
            ctx,
        }
    }

    fn run(&mut self, argv: &[&str], stdin_data: &str, tty: bool) -> (i32, String, String) {
        let mut stdin = Cursor::new(stdin_data.as_bytes());
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let rc = run_with_io(argv, &mut self.ctx, &mut stdin, tty, &mut stdout, &mut stderr);
        (
            rc,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        )
    }

    fn staging(&self, name: &str, days: f64) -> PathBuf {
        let p = self
            .home
            .join(".codex/.tmp/bundled-marketplaces")
            .join(format!("openai-bundled.staging-{name}"));
        write_default(&p.join("plugins/a/plugin.json"));
        make_old(&p, days);
        p
    }
}

#[test]
fn test_report_deletes_nothing() {
    let mut sb = Sandbox::new();
    let staging = sb.staging("old", 3.0);
    let old_tmp = write_default(&sb.var_tmp.join("codex-old/f"));
    make_old(&sb.var_tmp.join("codex-old"), 30.0);
    let cache = chromium_cache(&sb.home.join(".config/SomeApp/Cache"));

    let (rc, out, _err) = sb.run(&["report", "--only", FILE_ONLY], "", false);
    assert_eq!(rc, 0);
    assert!(out.contains("集計のみ"));
    assert!(out.contains("codex-staging"));
    assert!(staging.exists());
    assert!(old_tmp.exists());
    assert!(cache.exists());
}

#[test]
fn test_list_and_unknown_name() {
    let mut sb = Sandbox::new();
    let (rc, out, _) = sb.run(&["--list"], "", false);
    assert_eq!(rc, 0);
    for cat in CATEGORIES {
        assert!(out.contains(cat.id), "missing {}", cat.id);
    }
    let err = parse_args(&["clean", "--with", "no-such-thing"]);
    assert!(matches!(err, Err(ParseOutcome::Error(_))));
}

#[test]
fn test_clean_without_tty_or_yes_aborts() {
    let mut sb = Sandbox::new();
    let staging = sb.staging("old", 3.0);
    let (rc, _out, _err) = sb.run(&["clean", "--only", "codex-staging"], "", false);
    assert_eq!(rc, 2);
    assert!(staging.exists());
}

#[test]
fn test_clean_asks_and_respects_the_answer() {
    let mut sb = Sandbox::new();
    let staging = sb.staging("old", 3.0);

    let (rc, out, _) = sb.run(&["clean", "--only", "codex-staging"], "n\n", true);
    assert_eq!(rc, 0);
    assert!(out.contains("中止しました"));
    assert!(staging.exists());

    let (rc, out, err) = sb.run(&["clean", "--only", "codex-staging"], "y\n", true);
    assert_eq!(rc, 0, "out={out}\nerr={err}");
    assert!(!staging.exists());
}

#[test]
fn test_old_staging_removed_recent_and_active_kept() {
    let mut sb = Sandbox::new();
    let old = sb.staging("old", 3.0);
    let recent = sb.staging("recent", 0.1);
    let active = sb.staging("active", 5.0);
    write_file_str(
        &sb.home.join(".codex/config.toml"),
        &format!("[marketplaces.openai-bundled]\nsource = \"{}\"\n", active.display()),
    );

    let (rc, out, _) = sb.run(&["clean", "--only", "codex-staging", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(!old.exists());
    assert!(recent.exists());
    assert!(active.exists());
}

#[test]
fn test_open_file_keeps_directory() {
    let mut sb = Sandbox::new();
    let old = sb.staging("busy", 3.0);
    let held = fs::File::open(old.join("plugins/a/plugin.json")).unwrap();
    make_old(&old, 3.0);

    let (rc, _, _) = sb.run(&["clean", "--only", "codex-staging", "--yes"], "", false);
    assert_eq!(rc, 0);
    assert!(old.exists());
    drop(held);
}

#[test]
fn test_not_owned_is_refused() {
    let mut sb = Sandbox::new();
    let old = sb.staging("theirs", 3.0);
    sb.ctx.uid += 12345;

    let (rc, out, _) = sb.run(&["clean", "--only", "codex-staging", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(old.exists());
}

#[test]
fn test_read_only_tree_is_removed() {
    let mut sb = Sandbox::new();
    let old = sb.staging("ro", 3.0);
    let ro = old.join("plugins/a");
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(old.join("plugins"), fs::Permissions::from_mode(0o555)).unwrap();
    make_old(&old, 3.0);

    let (rc, out, _) = sb.run(&["clean", "--only", "codex-staging", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(!old.exists());
}

#[test]
fn test_age_owner_kind_rules() {
    let mut sb = Sandbox::new();
    let old_dir = write_default(&sb.var_tmp.join("codex-old/f"))
        .parent()
        .unwrap()
        .to_path_buf();
    make_old(&old_dir, 30.0);
    let new_dir = write_default(&sb.var_tmp.join("codex-new/f"))
        .parent()
        .unwrap()
        .to_path_buf();
    let priv_dir = write_default(&sb.var_tmp.join("systemd-private-abc/f"))
        .parent()
        .unwrap()
        .to_path_buf();
    make_old(&priv_dir, 30.0);

    let sock_path = sb.var_tmp.join("s.fifo");
    let c_sock = CString::new(sock_path.as_os_str().as_bytes()).unwrap();
    // SAFETY: c_sock is NUL-terminated.
    let mk_rc = unsafe { libc::mkfifo(c_sock.as_ptr(), 0o600) };
    assert_eq!(mk_rc, 0);
    make_old(&sock_path, 30.0);

    let cache_codex = write_default(&sb.home.join(".cache/codex/task-20261001/f"))
        .parent()
        .unwrap()
        .to_path_buf();
    make_old(&cache_codex, 30.0);

    let (rc, out, _) = sb.run(&["clean", "--only", "stale-tmp", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(!old_dir.exists());
    assert!(!cache_codex.exists());
    assert!(new_dir.exists());
    assert!(priv_dir.exists());
    assert!(sock_path.exists());
}

#[test]
fn test_min_age_option() {
    let mut sb = Sandbox::new();
    let d = write_default(&sb.var_tmp.join("codex-3days/f"))
        .parent()
        .unwrap()
        .to_path_buf();
    make_old(&d, 3.0);

    sb.run(&["clean", "--only", "stale-tmp", "--yes"], "", false);
    assert!(d.exists());

    sb.run(
        &["clean", "--only", "stale-tmp", "--yes", "--min-age", "2"],
        "",
        false,
    );
    assert!(!d.exists());
}

#[test]
fn test_symlink_inside_is_not_followed() {
    let mut sb = Sandbox::new();
    let outside = write_default(&sb.tmp.join("precious/keep.txt"));
    let d = sb.var_tmp.join("codex-links");
    fs::create_dir_all(&d).unwrap();
    symlink(&outside, d.join("to-file")).unwrap();
    symlink(outside.parent().unwrap(), d.join("to-dir")).unwrap();
    make_old(&d, 30.0);

    let (rc, out, _) = sb.run(&["clean", "--only", "stale-tmp", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(!d.exists());
    assert!(outside.exists());
}

#[test]
fn test_mount_inside_is_refused() {
    let mut sb = Sandbox::new();
    let d = write_default(&sb.var_tmp.join("codex-mounted/mnt/f"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    make_old(&d, 30.0);
    let existing = fs::read_to_string(&sb.mountinfo).unwrap();
    fs::write(
        &sb.mountinfo,
        format!("{existing}2 1 0:2 / {}/mnt rw - tmpfs tmpfs rw\n", d.display()),
    )
    .unwrap();

    let (rc, out, _) = sb.run(&["clean", "--only", "stale-tmp", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(d.exists());
}

#[test]
fn test_git_with_local_work_is_kept() {
    if which("git").is_none() {
        return;
    }
    let mut sb = Sandbox::new();
    let repo = sb.var_tmp.join("codex-git/src");
    fs::create_dir_all(&repo).unwrap();
    let st = Command::new(which("git").unwrap())
        .args(["init", "-q"])
        .arg(&repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .status()
        .unwrap();
    assert!(st.success());
    write_default(&repo.join("work.txt"));
    make_old(repo.parent().unwrap(), 30.0);

    let (rc, out, _) = sb.run(&["clean", "--only", "stale-tmp", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(repo.join("work.txt").exists());
    assert!(git_local_work(repo.parent().unwrap()).is_some());

    // Committed but unpushed branch must also be preserved.
    let git_bin = which("git").unwrap();
    for args in [
        &["-C", repo.to_str().unwrap(), "config", "user.email", "t@example.com"][..],
        &["-C", repo.to_str().unwrap(), "config", "user.name", "Test"][..],
        &["-C", repo.to_str().unwrap(), "add", "work.txt"][..],
        &["-C", repo.to_str().unwrap(), "commit", "-q", "-m", "local"][..],
    ] {
        let s = Command::new(&git_bin)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .status()
            .unwrap();
        assert!(s.success());
    }
    make_old(repo.parent().unwrap(), 30.0);
    let (rc2, out2, _) = sb.run(&["clean", "--only", "stale-tmp", "--yes"], "", false);
    assert_eq!(rc2, 0, "{out2}");
    assert!(repo.join("work.txt").exists());
    assert!(git_local_work(repo.parent().unwrap()).is_some());
}

#[test]
fn test_detects_chromium_caches_and_skips_running_apps() {
    let mut sb = Sandbox::new();
    let idle = chromium_cache(&sb.home.join(".config/Idle/Partitions/p0/Cache"));
    let code = sb.home.join(".config/Idle/Code Cache");
    write_file_str(&code.join("js/index"), "i");
    write_file_str(&code.join("js/index-dir/the-real-index"), "r");
    let busy = chromium_cache(&sb.home.join(".config/Busy/Cache"));
    let held = fs::File::open(write_default(&sb.home.join(".config/Busy/Cookies"))).unwrap();
    let plain = write_default(&sb.home.join(".config/NotChromium/Cache/data.db"))
        .parent()
        .unwrap()
        .to_path_buf();
    let flat = chromium_cache(
        &sb.home
            .join(".var/app/org.example.App/cache/x/Default/Cache"),
    );

    let (rc, out, _) = sb.run(&["clean", "--only", "app-cache", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(!idle.exists());
    assert!(!code.exists());
    assert!(!flat.exists());
    assert!(busy.exists());
    assert!(plain.exists());
    assert!(sb.home.join(".config/Idle").exists());
    drop(held);
}

#[test]
fn test_flatpak_running_is_skipped() {
    let mut sb = Sandbox::new();
    let flat = chromium_cache(&sb.home.join(".var/app/org.example.App/cache/Cache"));
    sb.ctx
        .set_flatpak_running(HashSet::from(["org.example.App".to_string()]));
    let col = collect_app_cache(&sb.ctx);
    assert!(col.items.is_empty());
    let skipped_paths: Vec<PathBuf> = col.skipped.iter().filter_map(|i| i.path.clone()).collect();
    assert_eq!(skipped_paths, vec![flat]);
}

#[test]
fn test_only_uninstalled_shader_caches() {
    let mut sb = Sandbox::new();
    let lib = sb.tmp.join("SteamLibrary");
    let steamapps = sb.home.join(".local/share/Steam/steamapps");
    let vdf_content = format!(
        "\"libraryfolders\"\n{{\n \"0\"\n {{\n  \"path\" \"{}\"\n  \"apps\"\n  {{\n   \"30\" \"1\"\n  }}\n }}\n \"1\"\n {{\n  \"path\" \"/nowhere/SteamLibrary\"\n }}\n}}\n",
        lib.display()
    );
    write_file_str(&steamapps.join("libraryfolders.vdf"), &vdf_content);
    write_file_str(&lib.join("steamapps/appmanifest_10.acf"), "\"AppState\" {}");
    let sc = lib.join("steamapps/shadercache");
    for app in ["10", "20", "30", "3000000000", "0"] {
        write_default(&sc.join(app).join("fozpipelinesv6/steamapp_pipeline_cache.foz"));
    }
    write_default(&lib.join("steamapps/compatdata/20/pfx/user.reg"));
    make_old(&lib, 3.0);

    let col = collect_steam_shaders(&sb.ctx);
    let names: Vec<String> = col
        .items
        .iter()
        .filter_map(|i| i.path.as_ref()?.file_name()?.to_str().map(str::to_string))
        .collect();
    assert_eq!(names, vec!["20".to_string()]);
    assert!(col.info.iter().any(|l| l.contains("Proton")));
    assert!(col.notes.iter().any(|n| n.contains("/nowhere/SteamLibrary")));

    let (rc, out, _) = sb.run(&["clean", "--only", "steam-shaders", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(!sc.join("20").exists());
    for app in ["10", "30", "3000000000", "0"] {
        assert!(sc.join(app).exists(), "expected {app} to exist");
    }
    assert!(lib.join("steamapps/compatdata/20").exists());
}

#[test]
fn test_vdf_parser() {
    let data = parse_vdf("\"a\" { \"b\" \"c \\\"q\\\" d\" \"e\" { \"f\" \"C:\\\\\\\\x\" } }");
    let expected = BTreeMap::from([(
        "a".to_string(),
        VdfNode::Map(BTreeMap::from([
            ("b".to_string(), VdfNode::Str("c \"q\" d".to_string())),
            (
                "e".to_string(),
                VdfNode::Map(BTreeMap::from([(
                    "f".to_string(),
                    VdfNode::Str("C:\\\\x".to_string()),
                )])),
            ),
        ])),
    )]);
    assert_eq!(data, expected);
}

#[test]
fn test_symlinked_cache_dir_is_cleaned_in_place() {
    let mut sb = Sandbox::new();
    let target = sb.tmp.join("other-disk/.gradle");
    write_default(&target.join("caches/modules-2/files"));
    symlink(&target, sb.home.join(".gradle")).unwrap();
    let go = write_default(&sb.home.join(".cache/go-build/00/obj"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let (rc, out, _) = sb.run(&["clean", "--only", "dev-cache", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(!target.join("caches").exists());
    assert!(target.exists());
    assert!(fs::symlink_metadata(sb.home.join(".gradle"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(!go.exists());
}

#[test]
fn test_trash_and_its_info() {
    let mut sb = Sandbox::new();
    let trash = sb.home.join(".local/share/Trash");
    let f = write_default(&trash.join("files/old.txt"));
    let info = write_file_str(
        &trash.join("info/old.txt.trashinfo"),
        "[Trash Info]\nPath=/x/old.txt\n",
    );

    let (rc, out, _) = sb.run(&["clean", "--only", "trash", "--yes"], "", false);
    assert_eq!(rc, 0, "{out}");
    assert!(!f.exists());
    assert!(!info.exists());
    assert!(trash.join("files").is_dir());
}

#[test]
fn test_keeps_newest_and_current() {
    let mut sb = Sandbox::new();
    let pdir = sb.home.join(".local/state/nix/profiles");
    fs::create_dir_all(&pdir).unwrap();
    for n in 1..=15 {
        symlink(
            format!("/nix/store/fake-{n}"),
            pdir.join(format!("profile-{n}-link")),
        )
        .unwrap();
    }
    symlink("profile-3-link", pdir.join("profile")).unwrap();
    sb.ctx.keep_generations = 10;

    let col = collect_profile_gens(&sb.ctx);
    let mut nums: Vec<usize> = col
        .items
        .iter()
        .map(|i| i.label.split_whitespace().last().unwrap().parse().unwrap())
        .collect();
    nums.sort();
    assert_eq!(nums, vec![1, 2, 4, 5]);
    assert_eq!(current_generation(&pdir.join("profile")), Some(3));
}

fn sample_graph() -> StoreGraph {
    let keys = vec![
        "/nix/store/a".to_string(),
        "/nix/store/b".to_string(),
        "/nix/store/c".to_string(),
        "/nix/store/d".to_string(),
        "/nix/store/a.drv".to_string(),
        "/nix/store/src".to_string(),
    ];
    let sizes = vec![10, 20, 40, 80, 1, 160];
    let refs = vec![vec![1], vec![], vec![], vec![], vec![5], vec![]];
    let derivers = vec![4, -1, -1, -1, -1, -1];
    StoreGraph::from_parts(keys, sizes, refs, derivers)
}

#[test]
fn test_dead_and_removed_roots() {
    let roots = vec![
        (
            "/home/u/.cache/codex/t/result".to_string(),
            "/nix/store/a".to_string(),
        ),
        (
            "/home/u/.local/state/nix/profiles/profile-1-link".to_string(),
            "/nix/store/c".to_string(),
        ),
        ("{censored}".to_string(), "/nix/store/b".to_string()),
    ];
    let nix = NixState::new(sample_graph(), roots.clone(), true);
    let d0 = nix.dead(&[], &HashSet::new());
    assert_eq!((d0.count, d0.size), (1, 80));

    let after = nix.dead(&["/home/u/.cache/codex/t".to_string()], &HashSet::new());
    assert_eq!(after.size, 80 + 10 + 1 + 160);

    let both = nix.dead(
        &["/home/u/.cache/codex/t".to_string()],
        &HashSet::from(["/home/u/.local/state/nix/profiles/profile-1-link".to_string()]),
    );
    assert_eq!(both.size, after.size + 40);

    let no_drv = NixState::new(sample_graph(), roots, false);
    assert_eq!(no_drv.dead(&[], &HashSet::new()).size, 80 + 1 + 160);
}

#[test]
fn test_attribute_store_cumulative_and_separate() {
    let roots = vec![
        ("/v/t/result".to_string(), "/nix/store/a".to_string()),
        ("/p/profile-1-link".to_string(), "/nix/store/c".to_string()),
    ];
    let mut ctx = Context::new(PathBuf::from("/nonexistent"));
    ctx.set_nix_state(Arc::new(NixState::new(sample_graph(), roots, true)));

    let mut results = HashMap::new();
    results.insert(
        "nix-garbage",
        Collected {
            items: vec![Item::new("到達不能", 80, 0.0, None)],
            ..Collected::with_unit("個")
        },
    );
    results.insert(
        "stale-tmp",
        Collected {
            items: vec![Item::new("t", 5, 0.0, Some(PathBuf::from("/v/t")))],
            ..Collected::with_unit("件")
        },
    );
    results.insert(
        "profile-gens",
        Collected {
            items: vec![Item::new(
                "profile 1",
                0,
                0.0,
                Some(PathBuf::from("/p/profile-1-link")),
            )],
            ..Collected::with_unit("世代")
        },
    );

    attribute_store(
        &ctx,
        &mut results,
        &["stale-tmp"],
        &["profile-gens"],
        true,
    );
    assert_eq!(results["nix-garbage"].share, 10 + 20 + 1 + 160);
    assert_eq!(results["profile-gens"].share, 40);
}

#[test]
fn test_sqlite_store_graph_loader() {
    let sb = Sandbox::new();
    let db_path = sb.tmp.join("db.sqlite");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "
        CREATE TABLE ValidPaths (
            id integer primary key autoincrement not null,
            path text unique not null,
            hash text not null,
            registrationTime integer not null,
            deriver text,
            narSize integer
        );
        CREATE TABLE Refs (
            referrer integer not null,
            reference integer not null,
            primary key (referrer, reference)
        );
        INSERT INTO ValidPaths (id, path, hash, registrationTime, deriver, narSize) VALUES
            (1, '/nix/store/a', 'h1', 0, '/nix/store/a.drv', 10),
            (2, '/nix/store/b', 'h2', 0, NULL, 20),
            (3, '/nix/store/c', 'h3', 0, NULL, 40),
            (4, '/nix/store/d', 'h4', 0, NULL, 80),
            (5, '/nix/store/a.drv', 'h5', 0, NULL, 1),
            (6, '/nix/store/src', 'h6', 0, NULL, 160);
        INSERT INTO Refs (referrer, reference) VALUES (1, 2), (5, 6);
        ",
    )
    .unwrap();
    drop(conn);

    let graph = load_store_graph_sqlite(&db_path).expect("load sqlite graph");
    let roots = vec![
        ("/home/u/.cache/codex/t/result".to_string(), "/nix/store/a".to_string()),
        ("/home/u/.local/state/nix/profiles/profile-1-link".to_string(), "/nix/store/c".to_string()),
        ("{censored}".to_string(), "/nix/store/b".to_string()),
    ];
    let nix = NixState::new(graph, roots, true);
    let dead = nix.dead(&[], &HashSet::new());
    assert_eq!((dead.count, dead.size), (1, 80));
}

#[test]
fn test_hardlink_dedup_and_symlink_in_du_measure() {
    let sb = Sandbox::new();
    let dir_a = sb.tmp.join("a");
    let dir_b = sb.tmp.join("b");
    let outside = write_default(&sb.tmp.join("outside.bin"));
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();

    let f1 = write_default(&dir_a.join("shared.bin"));
    fs::hard_link(&f1, dir_b.join("shared.bin")).unwrap();
    // Symlink to large outside file inside dir_b must NOT follow outside.
    symlink(&outside, dir_b.join("sym.bin")).unwrap();

    let res = du_measure(&[dir_a.clone(), dir_b.clone()]);
    let (sz_a, _) = res[&dir_a];
    let (sz_b, _) = res[&dir_b];
    assert!(sz_a >= 4096, "first dir must include shared file blocks: {sz_a}");
    assert!(
        sz_b < sz_a,
        "second dir must not double count hardlink or follow symlink: sz_a={sz_a}, sz_b={sz_b}"
    );
}

#[test]
fn test_sizes_and_outputs() {
    assert_eq!(docker_size("2.976GB (19%)"), 2_976_000_000);
    assert_eq!(docker_size("217.8kB"), 217_800);
    assert_eq!(docker_size("0B"), 0);
    assert_eq!(
        parse_nix_gc("3747 store paths deleted, 1024.00 MiB freed"),
        (3747, 1024 * 1024 * 1024)
    );
    assert_eq!(human(0), "0 B");
    assert_eq!(human(1536 * 1024 * 1024), "1.5 GiB");
}

#[test]
fn test_wrap_keeps_ascii_words() {
    let text = "日本語の説明と ~/.codex/.tmp/bundled-marketplaces/*.staging-* が続く長い文".repeat(3);
    let lines = wrap(&text, 30);
    assert!(lines.iter().all(|l| disp_width(l) <= 60));
    assert!(lines
        .iter()
        .any(|l| l.contains("~/.codex/.tmp/bundled-marketplaces/*.staging-*")));

    // Check East Asian Width parity with Python: ambiguous symbols stay width 1.
    assert_eq!(disp_width("—…※→"), 4);
    assert_eq!(disp_width("あア漢（）"), 10);
    let _ = CategoryGroup::Default;
}

#[test]
fn test_proc_index_prefix_match() {
    let idx = ProcIndex::from_parts(
        vec![
            "/a/b-c/x".to_string(),
            "/a/bb".to_string(),
            "/a/b/file".to_string(),
        ],
        Vec::new(),
    );
    assert!(idx.in_use(Path::new("/a/b")));
    assert!(!idx.in_use(Path::new("/a/b-")));
    assert!(!idx.in_use(Path::new("/a/c")));
}
