//! Native Rust port of `desktop/ringo/extensions/ringo-desktop/tests/runtime/run-dock-panel.py`.

use std::fs::{self, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::verify::file_uri;

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

fn print_help() {
    println!(
        "\
Usage: ringo-verify dock-panel-runtime [OPTIONS]

Options:
  --source DIR         Extension source directory (default: desktop/ringo/extensions/ringo-desktop)
  --schemas DIR        Directory containing compiled extension schemas
  --monitors 2|3       Number of virtual 1920x1080 monitors (default: 2)
  --script NAME        Scenario JS module in <source>/tests/runtime/ (default: dock-panel.js)
  --output-parent DIR  Parent directory for retained artifacts (default: TMPDIR)
  --runtime-dir DIR    Directory containing scenario JS files (default: <source>/tests/runtime)
  --inside             Internal flag used inside dbus-run-session"
    );
}

fn make_temp_dir(parent: &Path, prefix: &str) -> Result<PathBuf, String> {
    let pid = std::process::id();
    for _ in 0..1024 {
        let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = parent.join(format!("{prefix}{pid}-{seq}"));
        match fs::create_dir(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create_dir {}: {e}", p.display())),
        }
    }
    Err("could not allocate temp artifact dir".to_string())
}

fn terminate_shell(child: &mut std::process::Child) {
    let pid = child.id() as libc::pid_t;
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn run_inside() -> Result<i32, String> {
    let run = PathBuf::from(
        std::env::var("REGRESSION_RUN").map_err(|_| "REGRESSION_RUN missing".to_string())?,
    );
    let runtime_dir = PathBuf::from(
        std::env::var("REGRESSION_RUNTIME_DIR")
            .map_err(|_| "REGRESSION_RUNTIME_DIR missing".to_string())?,
    );
    let script =
        std::env::var("REGRESSION_SCRIPT").map_err(|_| "REGRESSION_SCRIPT missing".to_string())?;
    let monitors: usize = std::env::var("REGRESSION_MONITORS")
        .unwrap_or_else(|_| "2".to_string())
        .parse()
        .map_err(|e| format!("invalid REGRESSION_MONITORS: {e}"))?;

    for (schema, key, value) in [
        ("org.gnome.shell", "enabled-extensions", "['regression-harness@local']"),
        (
            "org.gnome.shell",
            "favorite-apps",
            "['org.gnome.Nautilus.desktop', 'org.gnome.Console.desktop']",
        ),
        ("org.gnome.shell", "welcome-dialog-last-shown-version", "'51.0'"),
    ] {
        let status = Command::new("gsettings")
            .args(["set", schema, key, value])
            .status()
            .map_err(|e| format!("spawn gsettings: {e}"))?;
        if !status.success() {
            return Err(format!("gsettings set {schema} {key} failed"));
        }
    }

    let log_file = File::create(run.join("shell.log"))
        .map_err(|e| format!("create shell.log: {e}"))?;
    let log_err = log_file
        .try_clone()
        .map_err(|e| format!("clone shell.log: {e}"))?;

    let mut cmd = Command::new("gnome-shell");
    cmd.args(["--headless", "--wayland", "--no-x11", "--force-animations"]);
    for _ in 0..monitors {
        cmd.args(["--virtual-monitor", "1920x1080"]);
    }
    cmd.stdout(Stdio::from(log_file)).stderr(Stdio::from(log_err));

    let mut shell = cmd.spawn().map_err(|e| format!("spawn gnome-shell: {e}"))?;

    let outcome = (|| -> Result<i32, String> {
        let ready = run.join("ready");
        let mut started = false;
        for _ in 0..240 {
            if ready.exists() {
                started = true;
                break;
            }
            if shell.try_wait().map_err(|e| e.to_string())?.is_some() {
                return Err(format!("Shell exited; see {}", run.join("shell.log").display()));
            }
            thread::sleep(Duration::from_millis(250));
        }
        if !started {
            return Err("Shell startup timed out".to_string());
        }

        let uri = file_uri(&runtime_dir.join(&script));
        let uri_json = serde_json::to_string(&uri).map_err(|e| e.to_string())?;
        let code = format!("import({uri_json}).then(m=>m.run()).catch(e=>logError(e)); 'queued'");
        let eval_out = Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.gnome.Shell",
                "--object-path",
                "/org/gnome/Shell",
                "--method",
                "org.gnome.Shell.Eval",
                &code,
            ])
            .output()
            .map_err(|e| format!("spawn gdbus: {e}"))?;
        if !eval_out.status.success() {
            return Err(format!(
                "gdbus eval failed: {}",
                String::from_utf8_lossy(&eval_out.stderr)
            ));
        }

        let results_path = run.join("results.json");
        let mut finished = false;
        for _ in 0..480 {
            if results_path.exists() {
                finished = true;
                break;
            }
            if shell.try_wait().map_err(|e| e.to_string())?.is_some() {
                return Err("Shell exited during tests".to_string());
            }
            thread::sleep(Duration::from_millis(250));
        }
        if !finished {
            return Err("Runtime tests timed out".to_string());
        }

        let results_txt =
            fs::read_to_string(&results_path).map_err(|e| format!("read results.json: {e}"))?;
        let results: Vec<serde_json::Value> =
            serde_json::from_str(&results_txt).map_err(|e| format!("parse results.json: {e}"))?;
        let mut passed = 0usize;
        for r in &results {
            let ok = r["pass"].as_bool().unwrap_or(false);
            let name = r["name"].as_str().unwrap_or("?");
            println!("{}: {name}", if ok { "PASS" } else { "FAIL" });
            if ok {
                passed += 1;
            } else {
                println!("{}", serde_json::to_string(r).unwrap_or_default());
            }
        }
        println!("{passed}/{} passed; artifacts: {}", results.len(), run.display());
        Ok(if passed == results.len() { 0 } else { 1 })
    })();

    terminate_shell(&mut shell);
    outcome
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return 0;
    }
    if args.iter().any(|a| a == "--inside") {
        return match run_inside() {
            Ok(code) => code,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }

    let mut source = PathBuf::from("desktop/ringo/extensions/ringo-desktop");
    let mut schemas_opt: Option<PathBuf> = None;
    let mut monitors: usize = 2;
    let mut script = "dock-panel.js".to_string();
    let mut output_parent = std::env::temp_dir();
    let mut runtime_dir_opt: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let mut next = || -> Result<String, String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("missing value for {}", args[i - 1]))
        };
        let res = match flag {
            "--source" => next().map(|v| source = PathBuf::from(v)),
            "--schemas" => next().map(|v| schemas_opt = Some(PathBuf::from(v))),
            "--monitors" => next().and_then(|v| match v.parse::<usize>() {
                Ok(n @ (2 | 3)) => {
                    monitors = n;
                    Ok(())
                }
                _ => Err("--monitors must be 2 or 3".to_string()),
            }),
            "--script" => next().map(|v| script = v),
            "--output-parent" => next().map(|v| output_parent = PathBuf::from(v)),
            "--runtime-dir" => next().map(|v| runtime_dir_opt = Some(PathBuf::from(v))),
            other => Err(format!("unknown option: {other}")),
        };
        if let Err(e) = res {
            eprintln!("ringo-verify dock-panel-runtime: {e}");
            return 2;
        }
        i += 1;
    }

    let source = match fs::canonicalize(&source) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("invalid --source {}: {e}", source.display());
            return 2;
        }
    };
    let runtime_dir = match runtime_dir_opt {
        Some(p) => match fs::canonicalize(&p) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("invalid --runtime-dir {}: {e}", p.display());
                return 2;
            }
        },
        None => source.join("tests/runtime"),
    };
    if Path::new(&script).file_name().and_then(|n| n.to_str()) != Some(script.as_str())
        || !runtime_dir.join(&script).is_file()
    {
        eprintln!("No such scenario beside the runner: {script}");
        return 2;
    }

    let mut schemas = schemas_opt.unwrap_or_else(|| source.join("schemas"));
    if !schemas.join("gschemas.compiled").exists() {
        let installed =
            PathBuf::from("/run/current-system/sw/share/gnome-shell/extensions/desktop@ringo.local/schemas");
        if let Ok(rd) = fs::read_dir(source.join("schemas")) {
            for e in rd.filter_map(|x| x.ok()) {
                let p = e.path();
                if p.to_string_lossy().ends_with(".gschema.xml") {
                    let src_b = fs::read(&p).unwrap_or_default();
                    let inst_b = fs::read(installed.join(e.file_name())).unwrap_or_default();
                    if src_b != inst_b {
                        eprintln!(
                            "Source schemas differ from installed schemas; pass --schemas after compiling them"
                        );
                        return 2;
                    }
                }
            }
        }
        schemas = installed;
    }
    if !schemas.join("gschemas.compiled").exists() {
        eprintln!("Compiled schemas unavailable; pass --schemas");
        return 2;
    }
    let schemas = match fs::canonicalize(&schemas) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("invalid schemas dir {}: {e}", schemas.display());
            return 2;
        }
    };

    let run_dir = match make_temp_dir(&output_parent, "dock-panel-runtime-") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    for kind in ["config", "data", "cache", "state", "runtime"] {
        let d = run_dir.join(kind);
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        if let Err(e) = builder.create(&d) {
            eprintln!("mkdir {}: {e}", d.display());
            return 1;
        }
    }

    let ext = run_dir.join("data/gnome-shell/extensions/regression-harness@local");
    if let Err(e) = fs::create_dir_all(&ext) {
        eprintln!("mkdir {}: {e}", ext.display());
        return 1;
    }
    let metadata = serde_json::json!({
        "uuid": "regression-harness@local",
        "name": "Private regression harness",
        "description": "Temporary isolated runtime tests",
        "shell-version": ["51"],
    });
    if let Err(e) = fs::write(ext.join("metadata.json"), metadata.to_string()) {
        eprintln!("write metadata.json: {e}");
        return 1;
    }
    let ext_js = "import GLib from 'gi://GLib';\nimport {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';\nexport default class Harness extends Extension {\n enable() { global.context.unsafe_mode=true; global.regressionRun=GLib.getenv('REGRESSION_RUN'); GLib.file_set_contents(global.regressionRun+'/ready','ready'); }\n disable() {}\n}\n";
    if let Err(e) = fs::write(ext.join("extension.js"), ext_js) {
        eprintln!("write extension.js: {e}");
        return 1;
    }

    println!("Artifacts: {}", run_dir.display());
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("current_exe: {e}");
            return 1;
        }
    };
    let session_log = match File::create(run_dir.join("session.log")) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("create session.log: {e}");
            return 1;
        }
    };
    let session_err = match session_log.try_clone() {
        Ok(f) => f,
        Err(e) => {
            eprintln!("clone session.log: {e}");
            return 1;
        }
    };

    let status = Command::new("dbus-run-session")
        .arg("--")
        .arg(&exe)
        .args(["dock-panel-runtime", "--inside"])
        .env("REGRESSION_RUN", &run_dir)
        .env("REGRESSION_SOURCE", &source)
        .env("REGRESSION_SCHEMAS", &schemas)
        .env("REGRESSION_MONITORS", monitors.to_string())
        .env("REGRESSION_SCRIPT", &script)
        .env("REGRESSION_RUNTIME_DIR", &runtime_dir)
        .env("GSETTINGS_BACKEND", "keyfile")
        .env("NO_AT_BRIDGE", "1")
        .env("XDG_CONFIG_HOME", run_dir.join("config"))
        .env("XDG_DATA_HOME", run_dir.join("data"))
        .env("XDG_CACHE_HOME", run_dir.join("cache"))
        .env("XDG_STATE_HOME", run_dir.join("state"))
        .env("XDG_RUNTIME_DIR", run_dir.join("runtime"))
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdout(Stdio::from(session_log))
        .stderr(Stdio::from(session_err))
        .status();

    if let Ok(txt) = fs::read_to_string(run_dir.join("session.log")) {
        print!("{txt}");
    }
    match status {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("spawn dbus-run-session: {e}");
            1
        }
    }
}
