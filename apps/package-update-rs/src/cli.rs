use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Validate,
    List {
        json: bool,
    },
    Check {
        names: Vec<String>,
        jobs: usize,
        json: bool,
    },
    Update {
        names: Vec<String>,
        all: bool,
        jobs: usize,
        version: Option<String>,
        build: bool,
    },
    Build {
        names: Vec<String>,
    },
    FlakeDiff {
        old_lock: PathBuf,
        new_lock: PathBuf,
    },
    SyncRingo {
        repo: Option<String>,
        branch: Option<String>,
        check: bool,
        force: bool,
        keep_flake_lock: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCli {
    pub root: Option<PathBuf>,
    pub command: Command,
}

pub enum ParseOutcome {
    Help(String),
    Parsed(ParsedCli),
}

const HELP_TEXT: &str = "\
usage: package-update [--root DIR] {validate|list|check|update|build|flake-diff|sync-ringo} ...

Inspect and update custom package source locks without activating the system.

commands:
  list [--json]                             List custom recipes and update policies (offline)
  validate                                  Validate update metadata (offline)
  check [NAME...] [--jobs N] [--json]       Check upstream candidates in parallel
  update {NAME...|--all} [--jobs N] [--version V] [--build]
                                            Update source locks and optionally build
  build NAME...                             Build selected packages without activating
  flake-diff OLD_LOCK NEW_LOCK              Show nixpkgs / home-manager revision changes
  sync-ringo [--repo URL] [--branch B] [--check] [--force] [--keep-flake-lock]
                                            Sync Ringo custom packages, custom kernel boot config (modules/boot.nix), and upstream flake.lock from GitHub (hatake716/ringo)
";

fn parse_jobs(raw: &str) -> Result<usize, String> {
    let number: usize = raw
        .parse()
        .map_err(|_| format!("invalid --jobs value: {raw:?}"))?;
    if !(1..=16).contains(&number) {
        return Err("jobs must be between 1 and 16".to_string());
    }
    Ok(number)
}

fn next_value<'a>(args: &'a [String], idx: &mut usize, flag: &str) -> Result<&'a str, String> {
    if *idx + 1 >= args.len() {
        return Err(format!("option {flag} requires an argument"));
    }
    *idx += 1;
    Ok(&args[*idx])
}

pub fn parse_args(args: &[String]) -> Result<ParseOutcome, String> {
    let mut root: Option<PathBuf> = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if rest.is_empty() && (arg == "-h" || arg == "--help") {
            return Ok(ParseOutcome::Help(HELP_TEXT.to_string()));
        } else if rest.is_empty() && arg == "--root" {
            let val = next_value(args, &mut i, "--root")?;
            root = Some(PathBuf::from(val));
        } else if rest.is_empty() && arg.starts_with("--root=") {
            let val = arg.split_once('=').expect("prefix").1;
            root = Some(PathBuf::from(val));
        } else if rest.is_empty() && arg.starts_with('-') {
            return Err(format!("unrecognized arguments: {arg}"));
        } else {
            rest.push(arg.clone());
        }
        i += 1;
    }

    if rest.is_empty() {
        return Err("the following arguments are required: command".to_string());
    }

    let sub = rest[0].as_str();
    let sub_args = &rest[1..];
    match sub {
        "validate" => {
            if sub_args.iter().any(|a| a == "-h" || a == "--help") {
                return Ok(ParseOutcome::Help(HELP_TEXT.to_string()));
            }
            if !sub_args.is_empty() {
                return Err(format!("unrecognized arguments: {}", sub_args.join(" ")));
            }
            Ok(ParseOutcome::Parsed(ParsedCli {
                root,
                command: Command::Validate,
            }))
        }
        "list" => {
            let mut json = false;
            for arg in sub_args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(ParseOutcome::Help(HELP_TEXT.to_string())),
                    "--json" => json = true,
                    other => return Err(format!("unrecognized arguments: {other}")),
                }
            }
            Ok(ParseOutcome::Parsed(ParsedCli {
                root,
                command: Command::List { json },
            }))
        }
        "check" => {
            let mut names = Vec::new();
            let mut jobs = 4usize;
            let mut json = false;
            let mut j = 0;
            while j < sub_args.len() {
                let arg = &sub_args[j];
                match arg.as_str() {
                    "-h" | "--help" => return Ok(ParseOutcome::Help(HELP_TEXT.to_string())),
                    "--json" => json = true,
                    "--jobs" => {
                        let v = next_value(sub_args, &mut j, "--jobs")?;
                        jobs = parse_jobs(v)?;
                    }
                    _ if arg.starts_with("--jobs=") => {
                        jobs = parse_jobs(arg.split_once('=').expect("prefix").1)?;
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unrecognized arguments: {arg}"));
                    }
                    _ => names.push(arg.clone()),
                }
                j += 1;
            }
            Ok(ParseOutcome::Parsed(ParsedCli {
                root,
                command: Command::Check { names, jobs, json },
            }))
        }
        "update" => {
            let mut names = Vec::new();
            let mut all = false;
            let mut jobs = 4usize;
            let mut version = None;
            let mut build = false;
            let mut j = 0;
            while j < sub_args.len() {
                let arg = &sub_args[j];
                match arg.as_str() {
                    "-h" | "--help" => return Ok(ParseOutcome::Help(HELP_TEXT.to_string())),
                    "--all" => all = true,
                    "--build" => build = true,
                    "--jobs" => {
                        let v = next_value(sub_args, &mut j, "--jobs")?;
                        jobs = parse_jobs(v)?;
                    }
                    _ if arg.starts_with("--jobs=") => {
                        jobs = parse_jobs(arg.split_once('=').expect("prefix").1)?;
                    }
                    "--version" => {
                        let v = next_value(sub_args, &mut j, "--version")?;
                        version = Some(v.to_string());
                    }
                    _ if arg.starts_with("--version=") => {
                        version = Some(arg.split_once('=').expect("prefix").1.to_string());
                    }
                    _ if arg.starts_with('-') => {
                        return Err(format!("unrecognized arguments: {arg}"));
                    }
                    _ => names.push(arg.clone()),
                }
                j += 1;
            }
            if all && !names.is_empty() {
                return Err("--all cannot be combined with explicit package names".to_string());
            }
            if all && version.is_some() {
                return Err("--all cannot be combined with --version".to_string());
            }
            if !all && names.is_empty() {
                return Err("the following arguments are required: names (or --all)".to_string());
            }
            Ok(ParseOutcome::Parsed(ParsedCli {
                root,
                command: Command::Update {
                    names,
                    all,
                    jobs,
                    version,
                    build,
                },
            }))
        }
        "build" => {
            let mut names = Vec::new();
            for arg in sub_args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(ParseOutcome::Help(HELP_TEXT.to_string())),
                    _ if arg.starts_with('-') => return Err(format!("unrecognized arguments: {arg}")),
                    _ => names.push(arg.clone()),
                }
            }
            if names.is_empty() {
                return Err("the following arguments are required: names".to_string());
            }
            Ok(ParseOutcome::Parsed(ParsedCli {
                root,
                command: Command::Build { names },
            }))
        }
        "flake-diff" => {
            let mut pos = Vec::new();
            for arg in sub_args {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(ParseOutcome::Help(HELP_TEXT.to_string())),
                    _ if arg.starts_with('-') => return Err(format!("unrecognized arguments: {arg}")),
                    _ => pos.push(arg.clone()),
                }
            }
            if pos.len() != 2 {
                return Err("flake-diff requires OLD_LOCK and NEW_LOCK".to_string());
            }
            Ok(ParseOutcome::Parsed(ParsedCli {
                root,
                command: Command::FlakeDiff {
                    old_lock: PathBuf::from(&pos[0]),
                    new_lock: PathBuf::from(&pos[1]),
                },
            }))
        }
        "sync-ringo" => {
            let mut repo = None;
            let mut branch = None;
            let mut check = false;
            let mut force = false;
            let mut keep_flake_lock = false;
            let mut j = 0;
            while j < sub_args.len() {
                let arg = &sub_args[j];
                match arg.as_str() {
                    "-h" | "--help" => return Ok(ParseOutcome::Help(HELP_TEXT.to_string())),
                    "--check" => check = true,
                    "--force" => force = true,
                    "--keep-flake-lock" => keep_flake_lock = true,
                    "--repo" => {
                        let v = next_value(sub_args, &mut j, "--repo")?;
                        repo = Some(v.to_string());
                    }
                    _ if arg.starts_with("--repo=") => {
                        repo = Some(arg.split_once('=').expect("prefix").1.to_string());
                    }
                    "--branch" => {
                        let v = next_value(sub_args, &mut j, "--branch")?;
                        branch = Some(v.to_string());
                    }
                    _ if arg.starts_with("--branch=") => {
                        branch = Some(arg.split_once('=').expect("prefix").1.to_string());
                    }
                    other => return Err(format!("unrecognized arguments: {other}")),
                }
                j += 1;
            }
            Ok(ParseOutcome::Parsed(ParsedCli {
                root,
                command: Command::SyncRingo {
                    repo,
                    branch,
                    check,
                    force,
                    keep_flake_lock,
                },
            }))
        }
        other => Err(format!("invalid choice: {other:?}")),
    }
}

pub fn resolve_root(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }
    if let Some(env_dir) = std::env::var_os("PACKAGE_UPDATE_ROOT").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_dir);
    }
    if Path::new("pkgs/update-config.json").is_file() {
        if let Ok(cwd) = std::env::current_dir() {
            return cwd;
        }
    }
    PathBuf::from("/etc/nixos")
}
