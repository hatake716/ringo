//! Integration tests for RNIX Step 3 compatibility:
//! - Full Nix 2.3+ minimal builtins parity (`eval-okay-minimal-2.3-builtins.nix`)
//! - `builtins.fetchGit` (clean repo, dirty working tree, metadata fields, `.git` stripped)
//! - `builtins.parseFlakeRef` / `builtins.flakeRefToString`
//! - `builtins.fetchTree` (`path:` and `git`)
//! - `builtins.getFlake` & `flakes::eval_flake` (multi-flake graph, `flake.lock` v7, `follows`, `flake = false`, lazy `self`)
//! - Symlink traversal in `SnixStoreIO::open` and `SnixStoreIO::read_dir`
//! - Virtual `/__corepkgs__` (`<nix/fetchurl.nix>`, `<nix/unpack-channel.nix>`, `<nix/buildenv.nix>`, `<nix/config.nix>`)

use std::io::Read;
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;

use clap::Parser;
use snix_build::buildservice::DummyBuildService;
use snix_eval::{EvalIO, EvaluationResult, FileType};
use snix_glue::builtins::{add_derivation_builtins, add_fetcher_builtins, add_import_builtins};
use snix_glue::configure_nix_path;
use snix_glue::flakes::{FlakeEvalOptions, eval_flake};
use snix_glue::snix_io::SnixIO;
use snix_glue::snix_store_io::SnixStoreIO;
use snix_store::utils::{ServiceUrlsMemory, construct_services};

struct TestEnv {
    runtime: tokio::runtime::Runtime,
    store_io: Rc<SnixStoreIO>,
}

impl TestEnv {
    fn new() -> Self {
        let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
        let (
            _blob_store,
            _chunk_store,
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
        ) = runtime
            .block_on(async {
                construct_services(ServiceUrlsMemory::parse_from(std::iter::empty::<&str>())).await
            })
            .expect("construct memory services");

        let store_io = Rc::new(SnixStoreIO::new(
            blob_engine,
            directory_service,
            path_info_service,
            nar_calculation_service,
            Arc::<DummyBuildService>::default(),
            runtime.handle().clone(),
            Vec::new(),
        ));

        Self { runtime, store_io }
    }

    fn eval(&self, code: &str, nix_path: Option<String>) -> EvaluationResult {
        let io = Rc::new(SnixIO::new(Rc::clone(&self.store_io) as Rc<dyn EvalIO>)) as Rc<dyn EvalIO>;
        let mut eval_builder = snix_eval::Evaluation::builder(io)
            .enable_import()
            .add_builtins(snix_eval::builtins::impure_builtins())
            .mode(snix_eval::EvalMode::Strict);
        eval_builder = configure_nix_path(eval_builder, &nix_path);
        eval_builder = add_derivation_builtins(eval_builder, Rc::clone(&self.store_io));
        eval_builder = add_fetcher_builtins(eval_builder, Rc::clone(&self.store_io));
        eval_builder = add_import_builtins(eval_builder, Rc::clone(&self.store_io));
        eval_builder.build().evaluate(code, None)
    }
}

fn run_git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "RNIX Test")
        .env("GIT_AUTHOR_EMAIL", "test@rnix.invalid")
        .env("GIT_COMMITTER_NAME", "RNIX Test")
        .env("GIT_COMMITTER_EMAIL", "test@rnix.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .expect("git command should run");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn test_minimal_2_3_builtins_parity() {
    let env = TestEnv::new();
    let code = include_str!("../../eval/src/tests/snix_tests/notyetpassing/eval-okay-minimal-2.3-builtins.nix");
    let expected = include_str!("../../eval/src/tests/snix_tests/notyetpassing/eval-okay-minimal-2.3-builtins.exp").trim();

    let res = env.eval(code, None);
    assert!(
        res.errors.is_empty(),
        "eval errors: {:?}",
        res.errors
    );
    let val = res.value.expect("must return value");
    assert_eq!(val.to_string(), expected);
}

#[test]
fn test_corepkgs_virtual_files() {
    let env = TestEnv::new();
    let res = env.eval(
        r#"
        let
          entries = builtins.readDir /__corepkgs__;
          cfg = import <nix/config.nix>;
          fetchurlFn = import <nix/fetchurl.nix>;
          unpackFn = import <nix/unpack-channel.nix>;
          buildenvFn = import <nix/buildenv.nix>;
        in {
          hasFetchurl = entries ? "fetchurl.nix";
          hasUnpack = entries ? "unpack-channel.nix";
          hasBuildenv = entries ? "buildenv.nix";
          hasConfig = entries ? "config.nix";
          nixStore = cfg.nixStore;
          isFns = builtins.isFunction fetchurlFn && builtins.isFunction unpackFn && builtins.isFunction buildenvFn;
        }
        "#,
        None,
    );
    assert!(res.errors.is_empty(), "errors: {:?}", res.errors);
    let val = res.value.unwrap().to_string();
    assert!(val.contains("hasFetchurl = true"), "got {val}");
    assert!(val.contains("hasUnpack = true"), "got {val}");
    assert!(val.contains("hasBuildenv = true"), "got {val}");
    assert!(val.contains("hasConfig = true"), "got {val}");
    assert!(val.contains("isFns = true"), "got {val}");
    assert!(val.contains("nixStore = \"/nix/store\""), "got {val}");
}

#[test]
fn test_fetch_git_clean_and_dirty_repo() {
    let env = TestEnv::new();
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();

    run_git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("hello.txt"), "hello rnix\n").unwrap();
    run_git(repo, &["add", "hello.txt"]);
    run_git(repo, &["commit", "-m", "initial"]);
    let rev = run_git(repo, &["rev-parse", "HEAD"]);

    // Clean git fetch via builtins.fetchGit
    let expr = format!(
        r#"
        let
          g = builtins.fetchGit {{ url = "file://{}"; }};
        in {{
          rev = g.rev;
          shortRev = g.shortRev;
          revCount = g.revCount;
          lastModified = g.lastModified;
          hasNarHash = builtins.isString g.narHash;
          content = builtins.readFile "${{g.outPath}}/hello.txt";
          hasGitDir = builtins.pathExists "${{g.outPath}}/.git";
        }}
        "#,
        repo.display()
    );

    let res = env.eval(&expr, None);
    assert!(res.errors.is_empty(), "clean fetchGit errors: {:?}", res.errors);
    let out = res.value.unwrap().to_string();
    assert!(out.contains(&format!("rev = \"{rev}\"")), "got {out}");
    assert!(out.contains("revCount = 1"), "got {out}");
    assert!(out.contains("lastModified = 1700000000"), "got {out}");
    assert!(out.contains("hasNarHash = true"), "got {out}");
    assert!(out.contains("content = \"hello rnix\\n\""), "got {out}");
    assert!(out.contains("hasGitDir = false"), "got {out}");

    // Dirty working tree fetch (path literal without rev)
    std::fs::write(repo.join("hello.txt"), "dirty rnix\n").unwrap();
    let dirty_expr = format!(
        r#"
        let
          g = builtins.fetchGit {};
        in {{
          rev = g.rev;
          content = builtins.readFile "${{g.outPath}}/hello.txt";
        }}
        "#,
        repo.display()
    );
    let dirty_res = env.eval(&dirty_expr, None);
    assert!(dirty_res.errors.is_empty(), "dirty fetchGit errors: {:?}", dirty_res.errors);
    let dirty_out = dirty_res.value.unwrap().to_string();
    assert!(
        dirty_out.contains("rev = \"0000000000000000000000000000000000000000\""),
        "expected dirty rev, got {dirty_out}"
    );
    assert!(dirty_out.contains("content = \"dirty rnix\\n\""), "got {dirty_out}");
}

#[test]
fn test_parse_flake_ref_and_to_string_roundtrip() {
    let env = TestEnv::new();
    let res = env.eval(
        r#"
        let
          p1 = builtins.parseFlakeRef "github:NixOS/nixpkgs/nixos-24.11?dir=lib";
          s1 = builtins.flakeRefToString p1;
          p2 = builtins.parseFlakeRef "path:/tmp/myflake?narHash=sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
          s2 = builtins.flakeRefToString p2;
          p3 = builtins.parseFlakeRef "git+https://example.com/repo.git?ref=main&submodules=1";
          s3 = builtins.flakeRefToString p3;
        in {
          inherit p1 s1 p2 s2 p3 s3;
        }
        "#,
        None,
    );
    assert!(res.errors.is_empty(), "errors: {:?}", res.errors);
    let out = res.value.unwrap().to_string();
    assert!(out.contains("owner = \"NixOS\""), "got {out}");
    assert!(out.contains("repo = \"nixpkgs\""), "got {out}");
    assert!(out.contains("ref = \"nixos-24.11\""), "got {out}");
    assert!(out.contains("dir = \"lib\""), "got {out}");
    assert!(out.contains("s1 = \"github:NixOS/nixpkgs/nixos-24.11?dir=lib\""), "got {out}");
    assert!(out.contains("type = \"path\""), "got {out}");
    assert!(out.contains("submodules = true"), "got {out}");
    assert!(out.contains("s3 = \"git+https://example.com/repo.git?"), "got {out}");
}

#[test]
fn test_fetch_tree_path_and_multi_flake_with_lock_and_follows() {
    let env = TestEnv::new();
    let tmp = tempfile::tempdir().unwrap();

    // Create base input flake (leaf)
    let leaf_dir = tmp.path().join("leaf");
    std::fs::create_dir_all(&leaf_dir).unwrap();
    std::fs::write(
        leaf_dir.join("flake.nix"),
        r#"{
          description = "Leaf flake";
          outputs = { self }: {
            greeting = "hello-from-leaf";
            selfHasOutPath = builtins.isString self.outPath;
          };
        }"#,
    )
    .unwrap();

    // Create non-flake input
    let raw_dir = tmp.path().join("rawdata");
    std::fs::create_dir_all(&raw_dir).unwrap();
    std::fs::write(raw_dir.join("data.txt"), "raw-payload").unwrap();

    // Create middle flake with an input that will be overridden via `follows`
    let mid_dir = tmp.path().join("mid");
    std::fs::create_dir_all(&mid_dir).unwrap();
    std::fs::write(
        mid_dir.join("flake.nix"),
        format!(
            r#"{{
              description = "Middle flake";
              inputs.base.url = "path:{}";
              outputs = {{ self, base }}: {{
                combined = "${{base.greeting}}+mid";
              }};
            }}"#,
            leaf_dir.display()
        ),
    )
    .unwrap();

    // Create root flake using leaf, mid (with follows), raw (flake = false), and lazy `self`
    let root_dir = tmp.path().join("root");
    std::fs::create_dir_all(&root_dir).unwrap();
    std::fs::write(
        root_dir.join("flake.nix"),
        format!(
            r#"{{
              description = "Root RNIX flake";
              inputs = {{
                leaf.url = "path:{}";
                mid = {{
                  url = "path:{}";
                  inputs.base.follows = "leaf";
                }};
                raw = {{
                  url = "path:{}";
                  flake = false;
                }};
              }};
              outputs = {{ self, leaf, mid, raw }}: {{
                answer = "${{mid.combined}}+${{builtins.readFile "${{raw}}/data.txt"}}";
                selfCheck = self.selfHelper;
                selfHelper = "lazy-self-ok";
                leafCheck = leaf.selfHasOutPath;
              }};
            }}"#,
            leaf_dir.display(),
            mid_dir.display(),
            raw_dir.display(),
        ),
    )
    .unwrap();

    // 1. Evaluate root flake via `eval_flake` (writes flake.lock v7)
    let evaluated = eval_flake(
        Rc::clone(&env.store_io),
        &format!("path:{}", root_dir.display()),
        &FlakeEvalOptions {
            write_lock_file: true,
            ..Default::default()
        },
    )
    .expect("eval_flake should succeed");

    assert_eq!(evaluated.description.as_deref(), Some("Root RNIX flake"));
    assert_eq!(evaluated.lock_file.version, 7);
    assert!(root_dir.join("flake.lock").exists(), "flake.lock must be written");

    // 2. Evaluate via `builtins.getFlake` and check outputs & lazy self & follows & flake=false
    let expr = format!(
        r#"
        let
          f = builtins.getFlake "path:{}";
          t = builtins.fetchTree "path:{}";
        in {{
          answer = f.outputs.answer;
          selfCheck = f.outputs.selfCheck;
          leafCheck = f.outputs.leafCheck;
          topAnswer = f.answer;
          hasNarHash = builtins.isString f.narHash;
          treeData = builtins.readFile "${{t.outPath}}/data.txt";
        }}
        "#,
        root_dir.display(),
        raw_dir.display()
    );
    let res = env.eval(&expr, None);
    assert!(res.errors.is_empty(), "getFlake/fetchTree errors: {:?}", res.errors);
    let out = res.value.unwrap().to_string();
    assert!(
        out.contains("answer = \"hello-from-leaf+mid+raw-payload\""),
        "got {out}"
    );
    assert!(out.contains("selfCheck = \"lazy-self-ok\""), "got {out}");
    assert!(out.contains("leafCheck = true"), "got {out}");
    assert!(
        out.contains("topAnswer = \"hello-from-leaf+mid+raw-payload\""),
        "got {out}"
    );
    assert!(out.contains("hasNarHash = true"), "got {out}");
    assert!(out.contains("treeData = \"raw-payload\""), "got {out}");
}

#[test]
fn test_snix_store_io_follows_symlinks_for_open_and_read_dir() {
    let env = TestEnv::new();
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("tree");
    std::fs::create_dir_all(src.join("real_dir")).unwrap();
    std::fs::write(src.join("real_dir/target.txt"), "symlink-target-ok").unwrap();
    std::os::unix::fs::symlink("real_dir/target.txt", src.join("link_file")).unwrap();
    std::os::unix::fs::symlink("real_dir", src.join("link_dir")).unwrap();
    std::os::unix::fs::symlink("../real_dir/target.txt", src.join("real_dir/rel_link")).unwrap();

    // Import into the in-memory store via builtins.path
    let res = env.eval(
        &format!(
            r#"
            let
              p = builtins.path {{ path = {}; name = "symtest"; }};
            in {{
              storePath = "${{p}}";
              viaFileLink = builtins.readFile "${{p}}/link_file";
              viaDirLink = builtins.readFile "${{p}}/link_dir/target.txt";
              viaRelLink = builtins.readFile "${{p}}/real_dir/rel_link";
              dirEntries = builtins.attrNames (builtins.readDir "${{p}}/link_dir");
            }}
            "#,
            src.display()
        ),
        None,
    );
    assert!(res.errors.is_empty(), "symlink eval errors: {:?}", res.errors);
    let out = res.value.unwrap().to_string();
    assert!(out.contains("viaFileLink = \"symlink-target-ok\""), "got {out}");
    assert!(out.contains("viaDirLink = \"symlink-target-ok\""), "got {out}");
    assert!(out.contains("viaRelLink = \"symlink-target-ok\""), "got {out}");
    assert!(out.contains("dirEntries = [ \"rel_link\" \"target.txt\" ]"), "got {out}");

    // Also verify direct EvalIO::open and EvalIO::file_type directly on store_io
    let store_path_str = out
        .split("storePath = \"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let link_path = std::path::PathBuf::from(store_path_str).join("link_file");
    assert!(matches!(
        env.store_io.file_type(&link_path).unwrap(),
        FileType::Symlink
    ));
    let mut buf = String::new();
    env.store_io
        .open(&link_path)
        .unwrap()
        .read_to_string(&mut buf)
        .unwrap();
    assert_eq!(buf, "symlink-target-ok");

    drop(env.runtime);
}
