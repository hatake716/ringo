//! End-to-end integration tests exercising the compiled `rnix` multi-call binary
//! across all drop-in Nix classic, Nix 2.x Flakes, NixOS (`nixos-rebuild`/`nixos-version`),
//! binary cache signing/substitution, and live Unix-socket `nix-daemon` workflows.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::Value as JsonValue;

fn rnix_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_rnix"))
}

fn host_system() -> &'static str {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => "x86_64-linux",
        ("aarch64", "linux") => "aarch64-linux",
        ("x86_64", "macos") => "x86_64-darwin",
        ("aarch64", "macos") => "aarch64-darwin",
        _ => "x86_64-linux",
    }
}

fn run_cmd(exe: &Path, args: &[&str], cwd: &Path, envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(exe);
    cmd.args(args).current_dir(cwd);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("failed to spawn command");
    if !out.status.success() {
        panic!(
            "command failed: {} {:?}\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
            exe.display(),
            args,
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    out
}

fn install_all_symlinks(bin_dir: &Path) {
    let out = run_cmd(
        &rnix_bin(),
        &["install-symlinks", bin_dir.to_str().unwrap()],
        bin_dir,
        &[],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("15 RNIX drop-in symlinks"), "stdout: {stdout}");
    for applet in [
        "nix",
        "nix-build",
        "nix-instantiate",
        "nix-store",
        "nix-hash",
        "nix-env",
        "nix-shell",
        "nix-prefetch-url",
        "nix-copy-closure",
        "nix-collect-garbage",
        "nix-channel",
        "nix-daemon",
        "nixos-rebuild",
        "nixos-option",
        "nixos-version",
    ] {
        assert!(
            bin_dir.join(applet).symlink_metadata().is_ok(),
            "missing symlink {applet}"
        );
    }
}

#[test]
fn test_e2e_classic_eval_instantiate_build_and_store_queries() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let store_root = tmp.path().join("root");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    install_all_symlinks(&bin_dir);

    let store_str = store_root.to_str().unwrap();

    // 1. nix-instantiate --eval --strict with --arg, --argstr, RFC 148 pipes, and builtins.convertHash
    let eval_file = work.join("autoargs.nix");
    std::fs::write(
        &eval_file,
        r#"{ greeting ? "hi", n, who }:
let
  msg = "${greeting}, ${who}! (${toString (n |> (x: x * 2))})";
  sri = builtins.convertHash {
    hash = "0000000000000000000000000000000000000000000000000000000000000000";
    hashAlgo = "sha256";
    toHashFormat = "sri";
  };
in { inherit msg sri; ver = builtins.nixVersion; }
"#,
    )
    .unwrap();

    let eval_out = run_cmd(
        &bin_dir.join("nix-instantiate"),
        &[
            "--store",
            store_str,
            "--eval",
            "--strict",
            "--json",
            "--arg",
            "n",
            "21",
            "--argstr",
            "who",
            "RNIX",
            eval_file.to_str().unwrap(),
        ],
        &work,
        &[],
    );
    let parsed: JsonValue = serde_json::from_slice(&eval_out.stdout).unwrap();
    assert_eq!(parsed["msg"], "hi, RNIX! (42)");
    assert_eq!(
        parsed["sri"],
        "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
    );
    assert_eq!(parsed["ver"], "2.28.0-rnix");

    // 2. Real chained derivation via nix-instantiate + nix-store -r + nix-store -q
    let sys = host_system();
    let drv_nix = work.join("default.nix");
    std::fs::write(
        &drv_nix,
        format!(
            r#"let
  base = derivation {{
    name = "base-part";
    system = "{sys}";
    builder = "/bin/sh";
    args = [ "-c" "echo 'BASE_DATA' > $out" ];
  }};
in derivation {{
  name = "top-pkg";
  system = "{sys}";
  builder = "/bin/sh";
  args = [ "-c" "mkdir -p $out/bin; cat ${{base}} > $out/data.txt; printf '#!/bin/sh\necho TOP_OK\n' > $out/bin/top; chmod +x $out/bin/top" ];
}}
"#
        ),
    )
    .unwrap();

    let inst_out = run_cmd(
        &bin_dir.join("nix-instantiate"),
        &["--store", store_str, drv_nix.to_str().unwrap()],
        &work,
        &[],
    );
    let drv_path = String::from_utf8_lossy(&inst_out.stdout).trim().to_string();
    assert!(drv_path.ends_with("-top-pkg.drv"), "got drv: {drv_path}");

    // nix derivation show
    let drv_show = run_cmd(
        &bin_dir.join("nix"),
        &["--store", store_str, "derivation", "show", &drv_path],
        &work,
        &[],
    );
    let drv_json: JsonValue = serde_json::from_slice(&drv_show.stdout).unwrap();
    assert_eq!(drv_json[&drv_path]["name"], "top-pkg");
    assert_eq!(drv_json[&drv_path]["system"], sys);

    // Realize via nix-store -r
    let real_out = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "-r", &drv_path],
        &work,
        &[],
    );
    let out_path = String::from_utf8_lossy(&real_out.stdout).trim().to_string();
    assert!(out_path.ends_with("-top-pkg"), "got out: {out_path}");

    // Verify materialized file contents on disk inside diverted store
    let real_on_disk = store_root.join(out_path.trim_start_matches('/'));
    assert_eq!(
        std::fs::read_to_string(real_on_disk.join("data.txt")).unwrap(),
        "BASE_DATA\n"
    );

    // nix-build creating ./result GC root symlink
    let build_out = run_cmd(
        &bin_dir.join("nix-build"),
        &["--store", store_str, drv_nix.to_str().unwrap()],
        &work,
        &[],
    );
    assert_eq!(
        String::from_utf8_lossy(&build_out.stdout).trim(),
        out_path
    );
    assert!(work.join("result").symlink_metadata().is_ok());

    // nix-store queries (--outputs, --hash, --size, --deriver, --roots)
    let q_outs = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "-q", "--outputs", &drv_path],
        &work,
        &[],
    );
    assert_eq!(String::from_utf8_lossy(&q_outs.stdout).trim(), out_path);

    let q_hash = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "-q", "--hash", &out_path],
        &work,
        &[],
    );
    assert!(String::from_utf8_lossy(&q_hash.stdout).starts_with("sha256:"));

    let q_roots = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "-q", "--roots"],
        &work,
        &[],
    );
    assert!(
        String::from_utf8_lossy(&q_roots.stdout).contains(&out_path),
        "roots: {}",
        String::from_utf8_lossy(&q_roots.stdout)
    );

    // nix path-info --json -S
    let pi_out = run_cmd(
        &bin_dir.join("nix"),
        &["--store", store_str, "path-info", "--json", "-S", &out_path],
        &work,
        &[],
    );
    let pi_json: JsonValue = serde_json::from_slice(&pi_out.stdout).unwrap();
    assert!(pi_json[&out_path]["narSize"].as_u64().unwrap() > 0);
    assert!(pi_json[&out_path]["closureSize"].as_u64().unwrap() > 0);
    assert!(
        pi_json[&out_path]["narHash"]
            .as_str()
            .unwrap()
            .starts_with("sha256-")
    );

    // nix store verify, optimise, gc
    run_cmd(
        &bin_dir.join("nix"),
        &["--store", store_str, "store", "verify", "--all"],
        &work,
        &[],
    );
    run_cmd(
        &bin_dir.join("nix"),
        &["--store", store_str, "store", "optimise"],
        &work,
        &[],
    );
    run_cmd(
        &bin_dir.join("nix"),
        &["--store", store_str, "store", "gc"],
        &work,
        &[],
    );

    // nix hash path + nix hash convert
    let h_sri = run_cmd(
        &bin_dir.join("nix"),
        &["hash", "path", real_on_disk.to_str().unwrap()],
        &work,
        &[],
    );
    let h_sri_str = String::from_utf8_lossy(&h_sri.stdout).trim().to_string();
    assert_eq!(h_sri_str, pi_json[&out_path]["narHash"].as_str().unwrap());

    let h_b32 = run_cmd(
        &bin_dir.join("nix"),
        &["hash", "convert", "--to", "base32", &h_sri_str],
        &work,
        &[],
    );
    let h_b32_str = String::from_utf8_lossy(&h_b32.stdout).trim().to_string();
    assert_eq!(
        format!("sha256:{h_b32_str}"),
        String::from_utf8_lossy(&q_hash.stdout).trim()
    );
}

#[test]
fn test_e2e_flakes_lock_show_eval_build_and_signed_binary_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let store1 = tmp.path().join("store1");
    let store2 = tmp.path().join("store2");
    let cache_dir = tmp.path().join("cache");
    let lib_dir = tmp.path().join("lib-flake");
    let app_dir = tmp.path().join("app-flake");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&lib_dir).unwrap();
    std::fs::create_dir_all(&app_dir).unwrap();
    install_all_symlinks(&bin_dir);

    let sys = host_system();
    std::fs::write(
        lib_dir.join("flake.nix"),
        r#"{
  description = "RNIX test library flake";
  outputs = { self }: {
    lib.banner = name: "Welcome to ${name}!";
  };
}
"#,
    )
    .unwrap();

    std::fs::write(
        app_dir.join("flake.nix"),
        format!(
            r#"{{
  description = "RNIX test application flake";
  inputs.mylib.url = "path:{}";
  outputs = {{ self, mylib }}: {{
    greeting = mylib.lib.banner "RNIX-Flakes";
    packages.{sys}.default = derivation {{
      name = "rnix-flake-app";
      system = "{sys}";
      builder = "/bin/sh";
      args = [ "-c" "mkdir -p $out/bin; printf '#!/bin/sh\necho \"%s\"\n' '${{mylib.lib.banner "RNIX-Flakes"}}' > $out/bin/hello; chmod +x $out/bin/hello" ];
    }};
    checks.{sys}.smoke = derivation {{
      name = "rnix-smoke-check";
      system = "{sys}";
      builder = "/bin/sh";
      args = [ "-c" "echo CHECK_PASSED > $out" ];
    }};
  }};
}}
"#,
            lib_dir.display()
        ),
    )
    .unwrap();

    let s1 = store1.to_str().unwrap();

    // 1. nix flake lock -> writes flake.lock v7
    run_cmd(
        &bin_dir.join("nix"),
        &["--store", s1, "flake", "lock"],
        &app_dir,
        &[],
    );
    let lock_json: JsonValue =
        serde_json::from_str(&std::fs::read_to_string(app_dir.join("flake.lock")).unwrap())
            .unwrap();
    assert_eq!(lock_json["version"], 7);
    assert!(lock_json["nodes"]["mylib"]["locked"]["narHash"].is_string());

    // 2. nix flake metadata --json & nix flake show --json
    let meta = run_cmd(
        &bin_dir.join("nix"),
        &["--store", s1, "flake", "metadata", "--json"],
        &app_dir,
        &[],
    );
    let meta_json: JsonValue = serde_json::from_slice(&meta.stdout).unwrap();
    assert_eq!(meta_json["description"], "RNIX test application flake");

    let show = run_cmd(
        &bin_dir.join("nix"),
        &["--store", s1, "flake", "show", "--json"],
        &app_dir,
        &[],
    );
    let show_json: JsonValue = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(show_json["packages"][sys]["default"]["type"], "derivation");

    // 3. nix eval .#greeting --raw
    let ev = run_cmd(
        &bin_dir.join("nix"),
        &["--store", s1, "eval", ".#greeting", "--raw"],
        &app_dir,
        &[],
    );
    assert_eq!(String::from_utf8_lossy(&ev.stdout), "Welcome to RNIX-Flakes!");

    // 4. nix build .#default --json
    let bld = run_cmd(
        &bin_dir.join("nix"),
        &["--store", s1, "build", ".#default", "--json"],
        &app_dir,
        &[],
    );
    let bld_json: JsonValue = serde_json::from_slice(&bld.stdout).unwrap();
    let built_out = bld_json[0]["outputs"]["out"].as_str().unwrap().to_string();
    assert!(built_out.ends_with("-rnix-flake-app"));

    // 5. nix run .#default
    let run_out = run_cmd(
        &bin_dir.join("nix"),
        &["--store", s1, "run", ".#default"],
        &app_dir,
        &[],
    );
    assert_eq!(
        String::from_utf8_lossy(&run_out.stdout).trim(),
        "Welcome to RNIX-Flakes!"
    );

    // 6. nix flake check
    run_cmd(
        &bin_dir.join("nix"),
        &["--store", s1, "flake", "check"],
        &app_dir,
        &[],
    );

    // 7. Generate Ed25519 cache keypair via `nix key` (as well as `nix-store --generate-binary-cache-key`),
    //    sign built_out, export closure via `nix copy --to file://...`, and substitute into store2!
    let sec_key = tmp.path().join("cache.sec");
    let pub_key = tmp.path().join("cache.pub");
    let gen_sk = run_cmd(
        &bin_dir.join("nix"),
        &["key", "generate-secret", "--key-name", "rnix-cache-1"],
        tmp.path(),
        &[],
    );
    let sk_raw = String::from_utf8(gen_sk.stdout).unwrap();
    assert!(!sk_raw.ends_with('\n'), "generate-secret must not emit trailing newline: {sk_raw:?}");
    std::fs::write(&sec_key, &sk_raw).unwrap();

    let mut conv_child = Command::new(bin_dir.join("nix"))
        .args(["key", "convert-secret-to-public"])
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        conv_child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{sk_raw}\n").as_bytes())
            .unwrap();
    }
    let conv_out = conv_child.wait_with_output().unwrap();
    assert!(conv_out.status.success(), "stderr: {}", String::from_utf8_lossy(&conv_out.stderr));
    let pub_key_str = String::from_utf8(conv_out.stdout).unwrap();
    assert!(
        !pub_key_str.ends_with('\n') && pub_key_str.starts_with("rnix-cache-1:"),
        "unexpected convert-secret-to-public stdout: {pub_key_str:?}"
    );
    std::fs::write(&pub_key, &pub_key_str).unwrap();

    run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            s1,
            "store",
            "sign",
            "-k",
            sec_key.to_str().unwrap(),
            &built_out,
        ],
        &app_dir,
        &[],
    );

    let cache_uri = format!("file://{}", cache_dir.display());
    run_cmd(
        &bin_dir.join("nix"),
        &["--store", s1, "copy", "--to", &cache_uri, &built_out],
        &app_dir,
        &[],
    );
    assert!(cache_dir.join("nix-cache-info").exists());

    // Pull into brand new store2 using signature verification!
    let s2 = store2.to_str().unwrap();
    run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            s2,
            "--option",
            "substituters",
            &cache_uri,
            "--option",
            "trusted-public-keys",
            &pub_key_str,
            "--option",
            "require-sigs",
            "true",
            "copy",
            "--from",
            &cache_uri,
            &built_out,
        ],
        &app_dir,
        &[],
    );

    let copied_bin = store2.join(built_out.trim_start_matches('/')).join("bin/hello");
    assert!(copied_bin.exists(), "substituted binary missing at {}", copied_bin.display());
    let exec_copied = run_cmd(&copied_bin, &[], tmp.path(), &[]);
    assert_eq!(
        String::from_utf8_lossy(&exec_copied.stdout).trim(),
        "Welcome to RNIX-Flakes!"
    );

    // 8. Verify clustered `nix-store -qR`, `nix path-info --json --json-format 2`,
    //    and `nix copy --to file://...?compression=zstd&parallel-compression=true&priority=50&secret-key=...`
    let qr_out = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", s1, "-qR", &built_out],
        &app_dir,
        &[],
    );
    let qr_lines: Vec<&str> = std::str::from_utf8(&qr_out.stdout)
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert!(qr_lines.contains(&built_out.as_str()), "missing built_out in -qR: {qr_lines:?}");

    let pi2_out = run_cmd(
        &bin_dir.join("nix"),
        &["--store", s1, "path-info", "--json", "--json-format", "2", &built_out],
        &app_dir,
        &[],
    );
    let pi2_json: JsonValue = serde_json::from_slice(&pi2_out.stdout).unwrap();
    assert_eq!(pi2_json["version"], 2);
    assert_eq!(pi2_json["storeDir"], "/nix/store");
    let built_base = built_out.trim_start_matches("/nix/store/");
    assert!(
        pi2_json["info"][built_base].is_object(),
        "expected basename key '{built_base}' in v2 info: {pi2_json}"
    );

    let zstd_cache = tmp.path().join("zstd-cache");
    let store3 = tmp.path().join("store3");
    let zstd_query_uri = format!(
        "file://{}?compression=zstd&parallel-compression=true&priority=50&secret-key={}",
        zstd_cache.display(),
        sec_key.display()
    );
    run_cmd(
        &bin_dir.join("nix"),
        &["--store", s1, "copy", "--to", &zstd_query_uri, &built_out],
        &app_dir,
        &[],
    );
    let cache_info_txt = std::fs::read_to_string(zstd_cache.join("nix-cache-info")).unwrap();
    assert!(cache_info_txt.contains("Priority: 50"), "cache-info: {cache_info_txt}");
    let has_zst = std::fs::read_dir(zstd_cache.join("nar"))
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".nar.zst"));
    assert!(has_zst, "expected .nar.zst in {}", zstd_cache.join("nar").display());

    let zstd_plain_uri = format!("file://{}", zstd_cache.display());
    let store_info = run_cmd(
        &bin_dir.join("nix"),
        &["store", "info", "--store", &zstd_plain_uri],
        &app_dir,
        &[],
    );
    assert!(
        String::from_utf8_lossy(&store_info.stdout).contains("Store URL:"),
        "store info: {}",
        String::from_utf8_lossy(&store_info.stdout)
    );
    let sigs_out = run_cmd(
        &bin_dir.join("nix"),
        &["path-info", "--store", &zstd_plain_uri, "--sigs", &built_out],
        &app_dir,
        &[],
    );
    assert!(
        String::from_utf8_lossy(&sigs_out.stdout).contains("rnix-cache-1:"),
        "sigs out: {}",
        String::from_utf8_lossy(&sigs_out.stdout)
    );

    let s3 = store3.to_str().unwrap();
    run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            s3,
            "--option",
            "substituters",
            &zstd_plain_uri,
            "--option",
            "trusted-public-keys",
            &pub_key_str,
            "--option",
            "require-sigs",
            "true",
            "copy",
            "--from",
            &zstd_plain_uri,
            &built_out,
        ],
        &app_dir,
        &[],
    );
    assert!(store3.join(built_out.trim_start_matches('/')).join("bin/hello").exists());
}

#[test]
fn test_e2e_nixos_rebuild_flake_classic_generations_rollback_and_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let store_root = tmp.path().join("root");
    let flake_dir = tmp.path().join("nixos-flake");
    let fake_nixpkgs = tmp.path().join("nixpkgs");
    let log_file = tmp.path().join("activation.log");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&flake_dir).unwrap();
    std::fs::create_dir_all(fake_nixpkgs.join("nixos")).unwrap();
    install_all_symlinks(&bin_dir);

    let sys = host_system();
    let store_str = store_root.to_str().unwrap();

    let write_nixos_flake = |rev: &str, ver: &str| {
        std::fs::write(
            flake_dir.join("flake.nix"),
            format!(
                r#"{{
  description = "RNIX NixOS host configuration";
  outputs = {{ self }}: {{
    nixosConfigurations.rnix-box = {{
      config.system.build.toplevel = derivation {{
        name = "nixos-system-rnix-box-{ver}";
        system = "{sys}";
        builder = "/bin/sh";
        args = [ "-c" ''
          mkdir -p $out/bin $out/kernel-modules/lib/modules/6.12.10 $out/specialisation/rescue/bin
          echo "{ver}" > $out/nixos-version
          echo "{rev}" > $out/configuration-revision
          cat > $out/bin/switch-to-configuration << 'EOF'
#!/bin/sh
echo "main:{rev}:$1:boot=''${{NIXOS_INSTALL_BOOTLOADER:-0}}" >> {log}
EOF
          chmod +x $out/bin/switch-to-configuration
          cat > $out/specialisation/rescue/bin/switch-to-configuration << 'EOF'
#!/bin/sh
echo "rescue:{rev}:$1" >> {log}
EOF
          chmod +x $out/specialisation/rescue/bin/switch-to-configuration
        '' ];
      }};
    }};
  }};
}}
"#,
                log = log_file.display()
            ),
        )
        .unwrap();
    };

    // 1. Flake generation 1: nixos-rebuild build + switch --install-bootloader
    write_nixos_flake("rev1", "26.05.rnix-gen1");
    let flake_spec = format!("{}#rnix-box", flake_dir.display());

    let build_res = run_cmd(
        &bin_dir.join("nixos-rebuild"),
        &["--store", store_str, "build", "--flake", &flake_spec],
        tmp.path(),
        &[],
    );
    let gen1_path = String::from_utf8_lossy(&build_res.stdout).trim().to_string();
    assert!(gen1_path.contains("nixos-system-rnix-box-26.05.rnix-gen1"));
    assert!(tmp.path().join("result").symlink_metadata().is_ok());

    run_cmd(
        &bin_dir.join("nixos-rebuild"),
        &[
            "--store",
            store_str,
            "switch",
            "--flake",
            &flake_spec,
            "--install-bootloader",
        ],
        tmp.path(),
        &[],
    );

    // 2. Flake generation 2: update config -> switch
    write_nixos_flake("rev2", "26.05.rnix-gen2");
    run_cmd(
        &bin_dir.join("nixos-rebuild"),
        &["--store", store_str, "switch", "--flake", &flake_spec],
        tmp.path(),
        &[],
    );

    // 3. nixos-rebuild list-generations --json
    let gens_out = run_cmd(
        &bin_dir.join("nixos-rebuild"),
        &["--store", store_str, "list-generations", "--json"],
        tmp.path(),
        &[],
    );
    let gens_json: JsonValue = serde_json::from_slice(&gens_out.stdout).unwrap();
    let arr = gens_json.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["generation"], 2);
    assert_eq!(arr[0]["current"], true);
    assert_eq!(arr[0]["nixosVersion"], "26.05.rnix-gen2");
    assert_eq!(arr[0]["kernelVersion"], "6.12.10");
    assert_eq!(arr[0]["configurationRevision"], "rev2");
    assert_eq!(arr[0]["specialisations"], serde_json::json!(["rescue"]));
    assert_eq!(arr[1]["generation"], 1);
    assert_eq!(arr[1]["current"], false);

    // 4. nixos-version --json
    let ver_out = run_cmd(
        &bin_dir.join("nixos-version"),
        &["--store", store_str, "--json"],
        tmp.path(),
        &[],
    );
    let ver_json: JsonValue = serde_json::from_slice(&ver_out.stdout).unwrap();
    assert_eq!(ver_json["nixosVersion"], "26.05.rnix-gen2");
    assert_eq!(ver_json["configurationRevision"], "rev2");

    // 5. nixos-rebuild switch --rollback -> back to gen 1!
    run_cmd(
        &bin_dir.join("nixos-rebuild"),
        &["--store", store_str, "switch", "--rollback"],
        tmp.path(),
        &[],
    );

    // 6. nixos-rebuild dry-activate --specialisation rescue
    run_cmd(
        &bin_dir.join("nixos-rebuild"),
        &[
            "--store",
            store_str,
            "dry-activate",
            "--flake",
            &flake_spec,
            "--specialisation",
            "rescue",
        ],
        tmp.path(),
        &[],
    );

    let act_log = std::fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = act_log.lines().collect();
    assert_eq!(
        lines,
        vec![
            "main:rev1:switch:boot=1",
            "main:rev2:switch:boot=0",
            "main:rev1:switch:boot=0",
            "rescue:rev2:dry-activate",
        ]
    );

    // 7. Classic mode `nixos-rebuild build --no-flake -I nixpkgs=...`
    std::fs::write(
        fake_nixpkgs.join("nixos/default.nix"),
        format!(
            r#"{{ configuration ? null }}: {{
  config.system.build.toplevel = derivation {{
    name = "nixos-system-classic-26.05";
    system = "{sys}";
    builder = "/bin/sh";
    args = [ "-c" "mkdir -p $out; echo classic-ok > $out/nixos-version" ];
  }};
}}
"#
        ),
    )
    .unwrap();
    let nixpkgs_inc = format!("nixpkgs={}", fake_nixpkgs.display());
    let classic_out = run_cmd(
        &bin_dir.join("nixos-rebuild"),
        &[
            "--store",
            store_str,
            "build",
            "--no-flake",
            "-I",
            &nixpkgs_inc,
            "--no-link",
        ],
        tmp.path(),
        &[],
    );
    assert!(
        String::from_utf8_lossy(&classic_out.stdout).contains("nixos-system-classic-26.05")
    );

    // 8. Live Unix-socket `nix-daemon --listen <sock>` protocol 1.37 handshake check
    let sock_path = tmp.path().join("daemon.sock");
    let mut daemon_child = Command::new(bin_dir.join("nix-daemon"))
        .args(["--store", store_str, "--listen", sock_path.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nix-daemon");

    let mut connected = None;
    for _ in 0..50 {
        if let Ok(s) = UnixStream::connect(&sock_path) {
            connected = Some(s);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut stream = connected.expect("failed to connect to live rnix-daemon Unix socket");
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    use std::io::{Read, Write};
    // Send WORKER_MAGIC_1 (`0x6e697863` = "nixc")
    stream.write_all(&0x6e697863u64.to_le_bytes()).unwrap();
    stream.flush().unwrap();
    let mut buf = [0u8; 16];
    stream.read_exact(&mut buf).unwrap();
    let magic2 = u64::from_le_bytes(buf[0..8].try_into().unwrap());
    let proto_ver = u64::from_le_bytes(buf[8..16].try_into().unwrap());
    assert_eq!(magic2, 0x6478696f, "expected WORKER_MAGIC_2 ('dxio')");
    assert_eq!(proto_ver, (1u64 << 8) | 37u64, "expected protocol 1.37");

    let _ = daemon_child.kill();
    let _ = daemon_child.wait();
}

#[test]
fn test_e2e_nix_build_empty_sets_and_non_derivation_handling() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let store_root = tmp.path().join("root");
    std::fs::create_dir_all(&bin_dir).unwrap();
    install_all_symlinks(&bin_dir);
    let store_str = store_root.to_str().unwrap();

    // home-manager activate runs literally: `nix-build --quiet --expr '{}' --no-out-link`
    for ok_expr in ["{}", "{ a = 1; }", "{ a = { b = 1; }; }", "[]", "[ { a = 1; } ]"] {
        let out = run_cmd(
            &bin_dir.join("nix-build"),
            &["--store", store_str, "--quiet", "--expr", ok_expr, "--no-out-link"],
            tmp.path(),
            &[],
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).trim().is_empty(),
            "unexpected stdout for {ok_expr}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    let bad = Command::new(bin_dir.join("nix-build"))
        .args(["--store", store_str, "--quiet", "--expr", "123", "--no-out-link"])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(
        !bad.status.success(),
        "nix-build -E '123' must fail with non-zero exit code"
    );
}

#[test]
fn test_e2e_nixos_rebuild_store_path_and_exit_code_propagation() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let store_root = tmp.path().join("root");
    let prebuilt = tmp.path().join("prebuilt-toplevel");
    let act_log = tmp.path().join("store-path-act.log");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(prebuilt.join("bin")).unwrap();
    install_all_symlinks(&bin_dir);
    let store_str = store_root.to_str().unwrap();

    std::fs::write(
        prebuilt.join("bin/switch-to-configuration"),
        format!(
            "#!/bin/sh\necho \"storepath:$1\" >> {}\n",
            act_log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        prebuilt.join("bin/switch-to-configuration"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    run_cmd(
        &bin_dir.join("nixos-rebuild"),
        &[
            "--store",
            store_str,
            "switch",
            "--store-path",
            prebuilt.to_str().unwrap(),
        ],
        tmp.path(),
        &[],
    );
    assert_eq!(std::fs::read_to_string(&act_log).unwrap().trim(), "storepath:switch");

    // Verify exact exit code 4 from switch-to-configuration propagates out of nixos-rebuild
    let failing = tmp.path().join("failing-toplevel");
    std::fs::create_dir_all(failing.join("bin")).unwrap();
    std::fs::write(
        failing.join("bin/switch-to-configuration"),
        "#!/bin/sh\nexit 4\n",
    )
    .unwrap();
    std::fs::set_permissions(
        failing.join("bin/switch-to-configuration"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    let fail_out = Command::new(bin_dir.join("nixos-rebuild"))
        .args([
            "--store",
            store_str,
            "test",
            &format!("--store-path={}", failing.display()),
        ])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert_eq!(fail_out.status.code(), Some(4));
}

#[test]
fn test_e2e_transitive_flake_lock_and_daemon_client_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let store_root = tmp.path().join("root");
    let dep_dir = tmp.path().join("dep-lib");
    let ringo_dir = tmp.path().join("ringo-like");
    let host_dir = tmp.path().join("thin-host");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&dep_dir).unwrap();
    std::fs::create_dir_all(ringo_dir.join("lib")).unwrap();
    std::fs::create_dir_all(&host_dir).unwrap();
    install_all_symlinks(&bin_dir);
    let store_str = store_root.to_str().unwrap();

    std::fs::write(dep_dir.join("val.nix"), "123 + 45").unwrap();
    std::fs::write(
        ringo_dir.join("lib/mk-host.nix"),
        "{ dep }: { value = import \"${dep}/val.nix\"; }",
    )
    .unwrap();
    std::fs::write(
        ringo_dir.join("flake.nix"),
        format!(
            r#"{{
  inputs.dep = {{
    url = "path:{}";
    flake = false;
  }};
  outputs = {{ self, dep }}: {{
    lib.mkHost = import ./lib/mk-host.nix {{ inherit dep; }};
  }};
}}"#,
            dep_dir.display()
        ),
    )
    .unwrap();

    // First lock ringo-like itself so it carries its own flake.lock
    run_cmd(
        &bin_dir.join("nix"),
        &["--store", store_str, "flake", "lock", ringo_dir.to_str().unwrap()],
        tmp.path(),
        &[],
    );
    assert!(ringo_dir.join("flake.lock").is_file());

    // Now create thin host flake referencing ringo-like (and verify `nix flake update ringo`)
    std::fs::write(
        host_dir.join("flake.nix"),
        format!(
            r#"{{
  inputs.ringo.url = "path:{}";
  outputs = {{ self, ringo }}: ringo.lib.mkHost;
}}"#,
            ringo_dir.display()
        ),
    )
    .unwrap();

    run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            store_str,
            "flake",
            "update",
            "ringo",
            "--flake",
            host_dir.to_str().unwrap(),
        ],
        tmp.path(),
        &[],
    );
    let lock_json: JsonValue = serde_json::from_str(
        &std::fs::read_to_string(host_dir.join("flake.lock")).unwrap(),
    )
    .unwrap();
    assert!(lock_json["nodes"]["ringo"].is_object());
    assert!(
        lock_json["nodes"]["dep"].is_object(),
        "transitive input 'dep' missing from flake.lock: {lock_json}"
    );

    let eval_out = run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            store_str,
            "eval",
            "--no-update-lock-file",
            "--json",
            &format!("{}#value", host_dir.display()),
        ],
        tmp.path(),
        &[],
    );
    assert_eq!(String::from_utf8_lossy(&eval_out.stdout).trim(), "168");

    // Start RNIX nix-daemon and test full DaemonClient roundtrip (`nix store add`, `nix-build`, `nix-store --realise --add-root`)
    let daemon_root = tmp.path().join("daemon-root");
    let daemon_state = daemon_root.join("nix/var/nix");
    let daemon_store = daemon_root.join("nix/store");
    let sock_path = daemon_state.join("daemon-socket/socket");
    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();

    let mut daemon_child = Command::new(bin_dir.join("nix-daemon"))
        .args([
            "--store",
            daemon_root.to_str().unwrap(),
            "--listen",
            sock_path.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rnix nix-daemon");

    let mut ready = false;
    for _ in 0..50 {
        if sock_path.exists() && UnixStream::connect(&sock_path).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "rnix nix-daemon socket did not become ready");

    let envs = [("NIX_STATE_DIR", daemon_state.to_str().unwrap())];

    let sample_file = tmp.path().join("daemon-input.txt");
    std::fs::write(&sample_file, "daemon-roundtrip\n").unwrap();
    let add_out = run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            "daemon",
            "store",
            "add-file",
            sample_file.to_str().unwrap(),
        ],
        tmp.path(),
        &envs,
    );
    let added_sp = String::from_utf8_lossy(&add_out.stdout).trim().to_string();
    assert!(added_sp.starts_with("/nix/store/"));

    // Realise non-drv path with --add-root --indirect over daemon socket
    let indirect_link = tmp.path().join("non-drv-root");
    run_cmd(
        &bin_dir.join("nix-store"),
        &[
            "--store",
            "daemon",
            "--realise",
            &added_sp,
            "--indirect",
            "--add-root",
            indirect_link.to_str().unwrap(),
        ],
        tmp.path(),
        &envs,
    );
    assert!(indirect_link.symlink_metadata().is_ok());

    // Build derivation through nix-daemon socket & verify + GC cleanly
    let sys = host_system();
    let drv_expr = format!(
        r#"derivation {{
  name = "daemon-built";
  system = "{sys}";
  builder = "/bin/sh";
  args = [ "-c" "echo ok-via-daemon > $out" ];
}}"#
    );
    let out_link = tmp.path().join("daemon-result");
    let build_out = run_cmd(
        &bin_dir.join("nix-build"),
        &[
            "--store",
            "daemon",
            "-E",
            &drv_expr,
            "-o",
            out_link.to_str().unwrap(),
        ],
        tmp.path(),
        &envs,
    );
    let built_sp = String::from_utf8_lossy(&build_out.stdout).trim().to_string();
    assert!(built_sp.starts_with("/nix/store/"));
    let built_disk = daemon_store.join(built_sp.trim_start_matches("/nix/store/"));
    assert_eq!(std::fs::read_to_string(built_disk).unwrap().trim(), "ok-via-daemon");

    run_cmd(
        &bin_dir.join("nix"),
        &["--store", "daemon", "store", "verify"],
        tmp.path(),
        &envs,
    );

    // Verify >16 KiB builtins.toFile & large .drv instantiation over live nix-daemon socket
    let large_tofile = run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            "daemon",
            "eval",
            "--impure",
            "--raw",
            "--expr",
            r#"builtins.toFile "big-e2e-20k.txt" (builtins.concatStringsSep "" (builtins.genList (_: "0123456789abcdef0123") 1000))"#,
        ],
        tmp.path(),
        &envs,
    );
    let large_sp = String::from_utf8_lossy(&large_tofile.stdout).trim().to_string();
    assert!(large_sp.starts_with("/nix/store/"));
    let large_disk = daemon_store.join(large_sp.trim_start_matches("/nix/store/"));
    assert_eq!(std::fs::read(&large_disk).unwrap().len(), 20_000);

    // Verify large >16 KiB .drv instantiation + nix flake check against live nix-daemon
    let big_flake = tmp.path().join("big-daemon-flake");
    std::fs::create_dir_all(&big_flake).unwrap();
    std::fs::write(
        big_flake.join("flake.nix"),
        format!(
            r#"{{
  outputs = {{ self }}: {{
    packages.{sys}.big = derivation {{
      name = "big-drv-pkg";
      system = "{sys}";
      builder = "/bin/sh";
      args = [ "-c" "echo ok > $out" ];
      bigPad = builtins.concatStringsSep "" (builtins.genList (_: "0123456789abcdef") 1200);
    }};
    checks.{sys}.bigCheck = derivation {{
      name = "big-drv-check";
      system = "{sys}";
      builder = "/bin/sh";
      args = [ "-c" "echo ok > $out" ];
      bigPad = builtins.concatStringsSep "" (builtins.genList (_: "fedcba9876543210") 1200);
    }};
  }};
}}"#
        ),
    )
    .unwrap();
    run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            "daemon",
            "flake",
            "check",
            "--no-build",
            "--no-write-lock-file",
            big_flake.to_str().unwrap(),
        ],
        tmp.path(),
        &envs,
    );

    // Verify `nix build --store daemon --no-link --print-out-paths` prints output on fresh build & already-valid repeat
    let big_pkg_ref = format!("{}#packages.{sys}.big", big_flake.display());
    let daemon_bld_1 = run_cmd(
        &bin_dir.join("nix"),
        &["--store", "daemon", "build", "--no-link", "--print-out-paths", "--no-write-lock-file", &big_pkg_ref],
        tmp.path(),
        &envs,
    );
    let big_out_1 = String::from_utf8_lossy(&daemon_bld_1.stdout).trim().to_string();
    assert!(big_out_1.ends_with("-big-drv-pkg"), "stdout: {big_out_1:?}");
    let daemon_bld_2 = run_cmd(
        &bin_dir.join("nix"),
        &["--store", "daemon", "build", "--no-link", "--print-out-paths", "--no-write-lock-file", &big_pkg_ref],
        tmp.path(),
        &envs,
    );
    assert_eq!(String::from_utf8_lossy(&daemon_bld_2.stdout).trim(), big_out_1);

    let _ = daemon_child.kill();
    let _ = daemon_child.wait();
}

#[test]
fn test_e2e_flake_check_full_schema_keep_going_cache_and_worker_recycle() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let store_root = tmp.path().join("root");
    let cache_home = tmp.path().join("xdg-cache");
    let valid_flake = tmp.path().join("valid-flake");
    let bad_flake = tmp.path().join("bad-flake");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&cache_home).unwrap();
    std::fs::create_dir_all(&valid_flake).unwrap();
    std::fs::create_dir_all(&bad_flake).unwrap();
    install_all_symlinks(&bin_dir);

    let store_str = store_root.to_str().unwrap();
    let sys = host_system();
    let other_sys = if sys == "x86_64-linux" {
        "aarch64-linux"
    } else {
        "x86_64-linux"
    };

    std::fs::write(
        valid_flake.join("flake.nix"),
        format!(
            r#"{{
  outputs = {{ self }}: {{
    lib.answer = 42;
    overlays.default = final: prev: {{}};
    nixosModules.default = {{ ... }}: {{}};
    nixosConfigurations.good = {{
      config.system.build.toplevel = derivation {{
        name = "good-toplevel";
        system = "{sys}";
        builder = "/bin/sh";
        args = [ "-c" "echo top > $out" ];
      }};
    }};
    packages.{sys}.pkgA = derivation {{
      name = "pkg-a";
      system = "{sys}";
      builder = "/bin/sh";
      args = [ "-c" "echo a > $out" ];
    }};
    packages.{sys}.pkgB = derivation {{
      name = "pkg-b";
      system = "{sys}";
      builder = "/bin/sh";
      args = [ "-c" "echo b > $out" ];
    }};
    packages.{other_sys}.foreignBad = "not-a-drv-only-checked-with-all-systems";
    legacyPackages.{sys}.deep = throw "legacyPackages must not be forced deeply";
    checks.{sys}.c1 = derivation {{
      name = "chk-1";
      system = "{sys}";
      builder = "/bin/sh";
      args = [ "-c" "echo c1 > $out" ];
    }};
    devShells.{sys}.default = derivation {{
      name = "dev-shell";
      system = "{sys}";
      builder = "/bin/sh";
      args = [ "-c" "echo sh > $out" ];
    }};
    formatter.{sys} = derivation {{
      name = "fmt";
      system = "{sys}";
      builder = "/bin/sh";
      args = [ "-c" "echo fmt > $out" ];
    }};
    apps.{sys}.default = {{
      type = "app";
      program = "/bin/true";
    }};
    templates.default = {{
      path = ./.;
      description = "sample template";
    }};
    bundlers.{sys}.default = drv: drv;
    extraUnknownOutput = 99;
  }};
}}"#
        ),
    )
    .unwrap();

    let base_envs = [("XDG_CACHE_HOME", cache_home.to_str().unwrap())];

    // 1. Default current-system flake check --no-build with forced isolated worker + 1 MiB RSS recycle!
    let recycle_envs = [
        ("XDG_CACHE_HOME", cache_home.to_str().unwrap()),
        ("RNIX_FLAKE_CHECK_FORCE_ISOLATED", "1"),
        ("RNIX_FLAKE_CHECK_RSS_LIMIT_MB", "1"),
        ("RNIX_FLAKE_CHECK_SEQUENTIAL", "1"),
    ];
    let out1 = run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            store_str,
            "flake",
            "check",
            "--no-build",
            "--no-write-lock-file",
            valid_flake.to_str().unwrap(),
        ],
        tmp.path(),
        &recycle_envs,
    );
    let err1 = String::from_utf8_lossy(&out1.stderr);
    assert!(err1.contains("evaluating flake..."), "stderr:\n{err1}");
    assert!(err1.contains("checking NixOS configuration 'nixosConfigurations.good'..."), "stderr:\n{err1}");
    assert!(err1.contains(&format!("checking derivation packages.{sys}.pkgA...")), "stderr:\n{err1}");
    assert!(err1.contains(&format!("checking derivation packages.{sys}.pkgB...")), "stderr:\n{err1}");
    let idx_hdr_a = err1
        .find(&format!("checking derivation packages.{sys}.pkgA..."))
        .unwrap();
    let idx_drv_a = err1.find("-pkg-a.drv").unwrap();
    assert!(
        idx_hdr_a < idx_drv_a,
        "header line should appear before derivation evaluated to:\n{err1}"
    );
    assert_eq!(
        err1.matches(&format!("checking derivation packages.{sys}.pkgA...")).count(),
        1,
        "pkgA checked more than once:\n{err1}"
    );
    assert_eq!(
        err1.matches(&format!("checking derivation packages.{sys}.pkgB...")).count(),
        1,
        "pkgB checked more than once:\n{err1}"
    );
    assert_eq!(
        err1.matches("checking NixOS configuration 'nixosConfigurations.good'...").count(),
        1,
        "nixosConfigurations.good checked more than once:\n{err1}"
    );
    assert!(err1.contains(&format!("checking derivation checks.{sys}.c1...")), "stderr:\n{err1}");
    assert!(err1.contains(&format!("checking derivation devShells.{sys}.default...")), "stderr:\n{err1}");
    assert!(err1.contains(&format!("checking derivation formatter.{sys}...")), "stderr:\n{err1}");
    assert!(err1.contains(&format!("warning: app 'apps.{sys}.default' lacks attribute 'meta'")), "stderr:\n{err1}");
    assert!(err1.contains("warning: unknown flake output 'extraUnknownOutput'"), "stderr:\n{err1}");
    assert!(err1.contains("all checks passed!"), "stderr:\n{err1}");
    // --no-build must NOT have persisted packages.pkgA or checks.c1 .drv into the store
    let store_entries: Vec<_> = std::fs::read_dir(store_root.join("nix/store"))
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    assert!(
        !store_entries.iter().any(|n| n.ends_with("-pkg-a.drv")),
        "packages .drv should not be persisted on --no-build: {store_entries:?}"
    );
    assert!(
        !store_entries.iter().any(|n| n.ends_with("-chk-1.drv")),
        "checks .drv should not be persisted on --no-build: {store_entries:?}"
    );

    // 2. Warm eval-cache hit for `--no-build`
    let out_cached = run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            store_str,
            "flake",
            "check",
            "--no-build",
            "--no-write-lock-file",
            valid_flake.to_str().unwrap(),
        ],
        tmp.path(),
        &base_envs,
    );
    assert!(String::from_utf8_lossy(&out_cached.stderr).contains("all checks passed!"));

    // 3. Full `nix flake check` (builds checks.c1, does not build packages.pkgA)
    let out_build = run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            store_str,
            "flake",
            "check",
            "--no-write-lock-file",
            valid_flake.to_str().unwrap(),
        ],
        tmp.path(),
        &base_envs,
    );
    assert!(String::from_utf8_lossy(&out_build.stderr).contains("all checks passed!"));
    let store_entries_after: Vec<_> = std::fs::read_dir(store_root.join("nix/store"))
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    assert!(
        store_entries_after.iter().any(|n| n.ends_with("-chk-1")),
        "check output should be built: {store_entries_after:?}"
    );
    assert!(
        !store_entries_after.iter().any(|n| n.ends_with("-pkg-a")),
        "package output must not be built by flake check: {store_entries_after:?}"
    );

    // 4. --all-systems catches error on foreign system
    let out_all_sys = Command::new(bin_dir.join("nix"))
        .args([
            "--store",
            store_str,
            "flake",
            "check",
            "--no-build",
            "--all-systems",
            "--no-write-lock-file",
            valid_flake.to_str().unwrap(),
        ])
        .env("XDG_CACHE_HOME", &cache_home)
        .output()
        .unwrap();
    assert!(!out_all_sys.status.success());
    let err_all_sys = String::from_utf8_lossy(&out_all_sys.stderr);
    assert!(err_all_sys.contains("not a derivation"), "stderr:\n{err_all_sys}");

    // 5. --keep-going reports multiple schema/eval errors across outputs
    std::fs::write(
        bad_flake.join("flake.nix"),
        format!(
            r#"{{
  outputs = {{ self }}: {{
    nixosConfigurations.bad1 = {{ notConfig = true; }};
    nixosConfigurations.bad2 = {{ config.system.build.toplevel = 123; }};
    overlays.bad = 42;
    packages.{sys}.bad = "nope";
    templates.bad = {{ description = "no path"; }};
    apps.{sys}.bad = {{ type = "app"; program = 7; }};
  }};
}}"#
        ),
    )
    .unwrap();
    let out_kg = Command::new(bin_dir.join("nix"))
        .args([
            "--store",
            store_str,
            "flake",
            "check",
            "--no-build",
            "--keep-going",
            "--no-write-lock-file",
            bad_flake.to_str().unwrap(),
        ])
        .env("XDG_CACHE_HOME", &cache_home)
        .output()
        .unwrap();
    assert!(!out_kg.status.success());
    let err_kg = String::from_utf8_lossy(&out_kg.stderr);
    assert!(err_kg.contains("selection path 'config.system.build.toplevel' not found"), "stderr:\n{err_kg}");
    assert!(err_kg.contains("config.system.build.toplevel' is not a derivation"), "stderr:\n{err_kg}");
    assert!(err_kg.contains("overlay is not a function"), "stderr:\n{err_kg}");
    assert!(err_kg.contains("is not a derivation"), "stderr:\n{err_kg}");
    assert!(err_kg.contains("lacks attribute 'path'"), "stderr:\n{err_kg}");
    assert!(err_kg.contains("expected a string for 'program'"), "stderr:\n{err_kg}");
}

#[test]
fn test_e2e_offline_local_copy_nix_env_set_and_nested_override_input() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let src_root = tmp.path().join("src-root");
    let dest_root = tmp.path().join("dest-root");
    let env_dest_root = tmp.path().join("env-dest-root");
    std::fs::create_dir_all(&bin_dir).unwrap();
    install_all_symlinks(&bin_dir);

    let sys = host_system();
    let src_str = src_root.to_str().unwrap();
    let dest_str = dest_root.to_str().unwrap();
    let env_dest_str = env_dest_root.to_str().unwrap();

    // Build a two-step derivation closure in src_root
    let drv_expr = format!(
        r#"let
  dep = derivation {{
    name = "iso-dep";
    system = "{sys}";
    builder = "/bin/sh";
    args = [ "-c" "mkdir -p $out/share; echo dep-data > $out/share/info.txt" ];
  }};
in derivation {{
  name = "iso-system";
  system = "{sys}";
  builder = "/bin/sh";
  args = [ "-c" "mkdir -p $out/bin; echo ${{dep}} > $out/dep-ref; echo '#!/bin/sh\necho ok' > $out/bin/activate; chmod +x $out/bin/activate" ];
}}"#
    );
    let bld = run_cmd(
        &bin_dir.join("nix-build"),
        &["--store", src_str, "-E", &drv_expr, "--no-out-link"],
        tmp.path(),
        &[],
    );
    let built_sp = String::from_utf8_lossy(&bld.stdout).trim().to_string();
    assert!(built_sp.ends_with("-iso-system"), "unexpected build output: {built_sp}");

    // 1. Verify `nix copy --offline --no-check-sigs --to local?root=<dest>`
    let copy_to = format!("local?root={dest_str}");
    run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            src_str,
            "copy",
            "--offline",
            "--no-check-sigs",
            "--to",
            &copy_to,
            &built_sp,
        ],
        tmp.path(),
        &[],
    );
    let qr_copy = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", dest_str, "-q", "--requisites", &built_sp],
        tmp.path(),
        &[],
    );
    let copy_reqs: Vec<&str> = std::str::from_utf8(&qr_copy.stdout)
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert!(copy_reqs.iter().any(|p| p.ends_with("-iso-system")));
    assert!(copy_reqs.iter().any(|p| p.ends_with("-iso-dep")));
    assert!(
        dest_root
            .join(built_sp.trim_start_matches('/'))
            .join("bin/activate")
            .exists()
    );

    // 2. Verify `nix-env --store <dest> --option substituters "" --extra-substituters local?root=<src> -p <dest>/nix/var/nix/profiles/system --set <store_path>`
    let env_sub = format!("local?root={src_str}");
    let env_profile = env_dest_root.join("nix/var/nix/profiles/system");
    run_cmd(
        &bin_dir.join("nix-env"),
        &[
            "--store",
            env_dest_str,
            "--option",
            "substituters",
            "",
            "--extra-substituters",
            &env_sub,
            "-p",
            env_profile.to_str().unwrap(),
            "--set",
            &built_sp,
        ],
        tmp.path(),
        &[],
    );
    let gen1_link = env_dest_root.join("nix/var/nix/profiles/system-1-link");
    assert!(gen1_link.symlink_metadata().is_ok());
    assert_eq!(
        std::fs::read_link(&gen1_link).unwrap(),
        std::path::Path::new(&built_sp)
    );
    assert!(
        env_dest_root
            .join(built_sp.trim_start_matches('/'))
            .join("bin/activate")
            .exists()
    );
    let qr_env = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", env_dest_str, "-q", "--requisites", &built_sp],
        tmp.path(),
        &[],
    );
    let env_reqs = String::from_utf8_lossy(&qr_env.stdout);
    assert!(env_reqs.contains("-iso-dep"), "missing dep in nix-env closure: {env_reqs}");

    // 3. Verify `nix flake lock --offline --override-input parent path:... --override-input parent/child path:...`
    let child_orig = tmp.path().join("child-orig");
    let child_override = tmp.path().join("child-override");
    let parent_dir = tmp.path().join("parent-flake");
    let host_dir = tmp.path().join("thin-host");
    std::fs::create_dir_all(&child_orig).unwrap();
    std::fs::create_dir_all(&child_override).unwrap();
    std::fs::create_dir_all(&parent_dir).unwrap();
    std::fs::create_dir_all(&host_dir).unwrap();

    std::fs::write(child_orig.join("flake.nix"), "{ outputs = { self }: { val = 1; }; }").unwrap();
    std::fs::write(child_override.join("flake.nix"), "{ outputs = { self }: { val = 99; }; }").unwrap();
    std::fs::write(
        parent_dir.join("flake.nix"),
        r#"{
  inputs.child.url = "github:invalid/nonexistent-offline";
  inputs.hm = {
    url = "github:invalid/hm-offline";
    inputs.child.follows = "child";
  };
  outputs = { self, child, hm }: { answer = child.val + hm.val; };
}"#,
    )
    .unwrap();
    // Pre-bake a stale lock in parent_dir pointing child to child_orig
    std::fs::write(
        parent_dir.join("flake.lock"),
        format!(
            r#"{{
  "nodes": {{
    "child": {{
      "locked": {{ "lastModified": 1, "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=", "path": "{}", "type": "path" }},
      "original": {{ "path": "{}", "type": "path" }}
    }},
    "hm": {{
      "inputs": {{ "child": [ "child" ] }},
      "locked": {{ "lastModified": 1, "narHash": "sha256-BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=", "path": "{}", "type": "path" }},
      "original": {{ "path": "{}", "type": "path" }}
    }},
    "root": {{ "inputs": {{ "child": "child", "hm": "hm" }} }}
  }},
  "root": "root",
  "version": 7
}}"#,
            child_orig.display(),
            child_orig.display(),
            child_orig.display(),
            child_orig.display(),
        ),
    )
    .unwrap();

    let hm_override = tmp.path().join("hm-override");
    std::fs::create_dir_all(&hm_override).unwrap();
    std::fs::write(
        hm_override.join("flake.nix"),
        r#"{
  inputs.child.url = "github:invalid/hm-child-should-be-followed";
  outputs = { self, child }: { val = child.val * 2; };
}"#,
    )
    .unwrap();

    std::fs::write(
        host_dir.join("flake.nix"),
        r#"{
  inputs.parent.url = "github:invalid/parent-offline";
  outputs = { self, parent }: { result = parent.answer; };
}"#,
    )
    .unwrap();

    run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            src_str,
            "flake",
            "lock",
            "--offline",
            "--override-input",
            "parent",
            &format!("path:{}", parent_dir.display()),
            "--override-input",
            "parent/child",
            &format!("path:{}", child_override.display()),
            "--override-input",
            "parent/hm",
            &format!("path:{}", hm_override.display()),
        ],
        &host_dir,
        &[],
    );

    let lock_json: JsonValue = serde_json::from_str(
        &std::fs::read_to_string(host_dir.join("flake.lock")).unwrap(),
    )
    .unwrap();
    assert_eq!(lock_json["nodes"]["child"]["locked"]["type"], "path");
    assert_eq!(
        lock_json["nodes"]["child"]["locked"]["path"],
        child_override.to_str().unwrap()
    );
    assert_eq!(lock_json["nodes"]["hm"]["locked"]["type"], "path");
    assert_eq!(lock_json["nodes"]["hm"]["inputs"]["child"], serde_json::json!(["parent", "child"]));

    let eval_out = run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            src_str,
            "eval",
            "--offline",
            "--no-update-lock-file",
            "--json",
            &format!("path:{}#result", host_dir.display()),
        ],
        tmp.path(),
        &[],
    );
    assert_eq!(String::from_utf8_lossy(&eval_out.stdout).trim(), "297");
}

#[test]
fn test_e2e_nix_store_load_db_dump_db_and_register_validity() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    install_all_symlinks(&bin_dir);
    let store_root = tmp.path().join("store-root");
    let store_str = store_root.to_str().unwrap();

    let run_with_stdin = |exe: &Path, args: &[&str], input: &[u8]| -> Output {
        let mut child = Command::new(exe)
            .args(args)
            .current_dir(tmp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn command");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input)
            .expect("failed to write stdin");
        let out = child.wait_with_output().expect("failed to wait on command");
        assert!(
            out.status.success(),
            "command failed: {} {:?}\nstdout:\n{}\nstderr:\n{}",
            exe.display(),
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };

    // Create two valid store entries on disk with deterministic NAR contents
    let sp_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-reg-dep";
    let sp_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-reg-app";
    let sp_drv = "cccccccccccccccccccccccccccccccc-reg-app.drv";
    let path_a_disk = store_root.join("nix/store").join(sp_a);
    let path_b_disk = store_root.join("nix/store").join(sp_b);
    std::fs::create_dir_all(&path_a_disk).unwrap();
    std::fs::create_dir_all(&path_b_disk).unwrap();
    std::fs::write(path_a_disk.join("dep.txt"), b"dep-content").unwrap();
    std::fs::write(path_b_disk.join("app.txt"), b"app-content").unwrap();

    let sp_a_abs = format!("/nix/store/{sp_a}");
    let sp_b_abs = format!("/nix/store/{sp_b}");
    let sp_drv_abs = format!("/nix/store/{sp_drv}");

    // Compute exact NAR size + sha256 using `nix-store --dump` + `sha2` / `nix-hash`
    let dump_a = run_cmd(
        &bin_dir.join("nix-store"),
        &["--dump", path_a_disk.to_str().unwrap()],
        tmp.path(),
        &[],
    );
    let size_a = dump_a.stdout.len() as u64;
    let hash_a_hex = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(&dump_a.stdout);
        data_encoding::HEXLOWER.encode(&h.finalize())
    };
    let hash_b_b32 = {
        let out = run_cmd(
            &bin_dir.join("nix-hash"),
            &["--type", "sha256", "--base32", path_b_disk.to_str().unwrap()],
            tmp.path(),
            &[],
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let dump_b = run_cmd(
        &bin_dir.join("nix-store"),
        &["--dump", path_b_disk.to_str().unwrap()],
        tmp.path(),
        &[],
    );
    let size_b = dump_b.stdout.len() as u64;

    // 1. Test `nix-store --load-db` with mixed hex + nixbase32 hashes and empty/non-empty deriver
    let reg_payload = format!(
        "{sp_b_abs}\nsha256:{hash_b_b32}\n{size_b}\n{sp_drv_abs}\n2\n{sp_a_abs}\n{sp_b_abs}\n{sp_a_abs}\nsha256:{hash_a_hex}\n{size_a}\n\n0\n"
    );
    run_with_stdin(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "--load-db"],
        reg_payload.as_bytes(),
    );

    let reqs = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "-q", "--requisites", &sp_b_abs],
        tmp.path(),
        &[],
    );
    let reqs_s = String::from_utf8_lossy(&reqs.stdout);
    assert!(reqs_s.contains(&sp_a_abs), "missing dep in requisites: {reqs_s}");
    assert!(reqs_s.contains(&sp_b_abs), "missing app in requisites: {reqs_s}");

    let q_hash = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "-q", "--hash", &sp_b_abs],
        tmp.path(),
        &[],
    );
    assert_eq!(
        String::from_utf8_lossy(&q_hash.stdout).trim(),
        format!("sha256:{hash_b_b32}")
    );

    let q_size = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "-q", "--size", &sp_b_abs],
        tmp.path(),
        &[],
    );
    assert_eq!(String::from_utf8_lossy(&q_size.stdout).trim(), size_b.to_string());

    // 2. Test `--dump-db` round-trip and idempotent `--load-db` without `--reregister`
    let dump_db = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "--dump-db"],
        tmp.path(),
        &[],
    );
    let dump_db_s = String::from_utf8_lossy(&dump_db.stdout);
    assert!(dump_db_s.contains(&sp_a_abs), "dump-db missing sp_a: {dump_db_s}");
    assert!(dump_db_s.contains(&sp_b_abs), "dump-db missing sp_b: {dump_db_s}");
    assert!(
        dump_db_s.contains(&format!("sha256:{hash_a_hex}")),
        "dump-db missing hex hash: {dump_db_s}"
    );

    // Modify size in payload to ensure idempotent --load-db skips already-valid paths
    let dup_payload = format!("{sp_a_abs}\nsha256:{hash_a_hex}\n999999\n\n0\n");
    run_with_stdin(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "--load-db"],
        dup_payload.as_bytes(),
    );
    let q_size_a = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store_str, "-q", "--size", &sp_a_abs],
        tmp.path(),
        &[],
    );
    assert_eq!(String::from_utf8_lossy(&q_size_a.stdout).trim(), size_a.to_string());

    // 3. Test `--register-validity` computing hash/size on disk without `--hash-given`,
    //    and updating via `--register-validity --hash-given --reregister`
    let store_root2 = tmp.path().join("store-root2");
    let store2_str = store_root2.to_str().unwrap();
    let path_a2_disk = store_root2.join("nix/store").join(sp_a);
    std::fs::create_dir_all(&path_a2_disk).unwrap();
    std::fs::write(path_a2_disk.join("dep.txt"), b"dep-content").unwrap();

    let reg_no_hash = format!("{sp_a_abs}\n\n0\n");
    run_with_stdin(
        &bin_dir.join("nix-store"),
        &["--store", store2_str, "--register-validity"],
        reg_no_hash.as_bytes(),
    );
    let q_size_a2 = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store2_str, "-q", "--size", &sp_a_abs],
        tmp.path(),
        &[],
    );
    assert_eq!(String::from_utf8_lossy(&q_size_a2.stdout).trim(), size_a.to_string());

    let rereg_payload = format!("{sp_a_abs}\nsha256:{hash_a_hex}\n12345\n{sp_drv_abs}\n0\n");
    run_with_stdin(
        &bin_dir.join("nix-store"),
        &[
            "--store",
            store2_str,
            "--register-validity",
            "--hash-given",
            "--reregister",
        ],
        rereg_payload.as_bytes(),
    );
    let q_size_a2_after = run_cmd(
        &bin_dir.join("nix-store"),
        &["--store", store2_str, "-q", "--size", &sp_a_abs],
        tmp.path(),
        &[],
    );
    assert_eq!(String::from_utf8_lossy(&q_size_a2_after.stdout).trim(), "12345");

    // 4. Test `nix-env -p <profile> --set <symlink>` canonicalization
    let prof_dir = tmp.path().join("profiles");
    let profile = prof_dir.join("system");
    let symlink_target = tmp.path().join("current-system");
    std::os::unix::fs::symlink(&path_b_disk, &symlink_target).unwrap();
    run_cmd(
        &bin_dir.join("nix-env"),
        &[
            "-p",
            profile.to_str().unwrap(),
            "--set",
            symlink_target.to_str().unwrap(),
        ],
        tmp.path(),
        &[],
    );
    let gen1_target = std::fs::read_link(prof_dir.join("system-1-link")).unwrap();
    assert_eq!(gen1_target, std::fs::canonicalize(&path_b_disk).unwrap());
}

fn find_git_binary_for_test() -> Option<PathBuf> {
    if let Ok(out) = Command::new("which").arg("git").output()
        && out.status.success()
    {
        let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(rd) = std::fs::read_dir("/nix/store") {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.len() > 33 && s[33..].starts_with("git-") {
                let p = entry.path().join("bin/git");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

#[test]
fn test_e2e_flake_update_diffs_noop_recreate_and_no_spurious_lock_error() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let store_root = tmp.path().join("root");
    let dep_dir = tmp.path().join("dep-no-lock");
    let parent_dir = tmp.path().join("parent-flake");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::create_dir_all(&dep_dir).unwrap();
    std::fs::create_dir_all(&parent_dir).unwrap();
    install_all_symlinks(&bin_dir);
    let store_str = store_root.to_str().unwrap();

    // Child flake intentionally has NO flake.lock (mirroring NixOS/nixpkgs).
    std::fs::write(dep_dir.join("flake.nix"), "{ outputs = { self }: { val = 1; }; }\n").unwrap();
    std::fs::write(
        parent_dir.join("flake.nix"),
        format!(
            "{{ inputs.dep.url = \"path:{}\"; outputs = {{ self, dep }}: {{ out = dep.val; }}; }}\n",
            dep_dir.display()
        ),
    )
    .unwrap();

    // 1. Initial `nix flake lock`: writes flake.lock, reports Added input, and emits NO snix_store_io ERROR.
    let lock_out = run_cmd(
        &bin_dir.join("nix"),
        &["--store", store_str, "flake", "lock", &format!("path:{}", parent_dir.display())],
        tmp.path(),
        &[],
    );
    let lock_stderr = String::from_utf8_lossy(&lock_out.stderr);
    assert!(
        !lock_stderr.contains("ERROR snix_glue::snix_store_io")
            && !lock_stderr.contains("snix_store_io:"),
        "spurious missing flake.lock error in stderr:\n{lock_stderr}"
    );
    assert!(lock_stderr.contains("wrote lock file"), "stderr:\n{lock_stderr}");
    assert!(lock_stderr.contains("Added input 'dep':"), "stderr:\n{lock_stderr}");

    let lock_path = parent_dir.join("flake.lock");
    let mtime_1 = std::fs::metadata(&lock_path).unwrap().modified().unwrap();
    let lock_1: JsonValue = serde_json::from_str(&std::fs::read_to_string(&lock_path).unwrap()).unwrap();
    let hash_1 = lock_1["nodes"]["dep"]["locked"]["narHash"].as_str().unwrap().to_string();

    // 2. Immediate `nix flake update` with no changes: must not rewrite flake.lock and must report up to date.
    std::thread::sleep(Duration::from_millis(20));
    let noop_out = run_cmd(
        &bin_dir.join("nix"),
        &["--store", store_str, "flake", "update", "--flake", &format!("path:{}", parent_dir.display())],
        tmp.path(),
        &[],
    );
    let noop_stderr = String::from_utf8_lossy(&noop_out.stderr);
    assert!(
        !noop_stderr.contains("ERROR snix_glue::snix_store_io")
            && !noop_stderr.contains("snix_store_io:"),
        "spurious error in noop stderr:\n{noop_stderr}"
    );
    assert!(noop_stderr.contains("already up to date"), "stderr:\n{noop_stderr}");
    let mtime_2 = std::fs::metadata(&lock_path).unwrap().modified().unwrap();
    assert_eq!(mtime_1, mtime_2, "noop flake update must not rewrite flake.lock");

    // 3. Advance child flake and run `nix flake update dep`: updates lock and prints Updated input diff.
    std::fs::write(dep_dir.join("flake.nix"), "{ outputs = { self }: { val = 2; }; }\n").unwrap();
    let upd_out = run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            store_str,
            "flake",
            "update",
            "--flake",
            &format!("path:{}", parent_dir.display()),
            "dep",
        ],
        tmp.path(),
        &[],
    );
    let upd_stderr = String::from_utf8_lossy(&upd_out.stderr);
    assert!(
        !upd_stderr.contains("ERROR snix_glue::snix_store_io")
            && !upd_stderr.contains("snix_store_io:"),
        "spurious error in update stderr:\n{upd_stderr}"
    );
    assert!(upd_stderr.contains("Updated input 'dep':"), "stderr:\n{upd_stderr}");
    let lock_2: JsonValue = serde_json::from_str(&std::fs::read_to_string(&lock_path).unwrap()).unwrap();
    let hash_2 = lock_2["nodes"]["dep"]["locked"]["narHash"].as_str().unwrap().to_string();
    assert_ne!(hash_1, hash_2, "narHash must advance after child change");

    // 4. Advance child flake again and verify `nix flake lock --recreate-lock-file` updates it.
    std::fs::write(dep_dir.join("flake.nix"), "{ outputs = { self }: { val = 3; }; }\n").unwrap();
    let rec_out = run_cmd(
        &bin_dir.join("nix"),
        &[
            "--store",
            store_str,
            "flake",
            "lock",
            "--recreate-lock-file",
            &format!("path:{}", parent_dir.display()),
        ],
        tmp.path(),
        &[],
    );
    let rec_stderr = String::from_utf8_lossy(&rec_out.stderr);
    assert!(
        !rec_stderr.contains("ERROR snix_glue::snix_store_io")
            && !rec_stderr.contains("snix_store_io:"),
        "spurious error in recreate stderr:\n{rec_stderr}"
    );
    assert!(rec_stderr.contains("Updated input 'dep':"), "stderr:\n{rec_stderr}");
    let lock_3: JsonValue = serde_json::from_str(&std::fs::read_to_string(&lock_path).unwrap()).unwrap();
    let hash_3 = lock_3["nodes"]["dep"]["locked"]["narHash"].as_str().unwrap().to_string();
    assert_ne!(hash_2, hash_3, "--recreate-lock-file must update lock to latest input");

    // 5. If `git` is available in environment/store, also exercise git+file:// flake updates & diffs.
    if let Some(git_bin) = find_git_binary_for_test() {
        let git_parent_dir = git_bin.parent().unwrap().to_string_lossy().into_owned();
        let orig_path = std::env::var("PATH").unwrap_or_default();
        let path_env = if orig_path.is_empty() {
            git_parent_dir
        } else {
            format!("{git_parent_dir}:{orig_path}")
        };

        let git_dep = tmp.path().join("git-dep");
        let git_host = tmp.path().join("git-host");
        std::fs::create_dir_all(&git_dep).unwrap();
        std::fs::create_dir_all(&git_host).unwrap();

        let git_envs = [
            ("GIT_AUTHOR_NAME", "RNIX Test"),
            ("GIT_AUTHOR_EMAIL", "test@rnix.invalid"),
            ("GIT_COMMITTER_NAME", "RNIX Test"),
            ("GIT_COMMITTER_EMAIL", "test@rnix.invalid"),
            ("GIT_AUTHOR_DATE", "1798271609 +0000"),
            ("GIT_COMMITTER_DATE", "1798271609 +0000"),
        ];
        run_cmd(&git_bin, &["init", "--quiet"], &git_dep, &git_envs);
        std::fs::write(git_dep.join("flake.nix"), "{ outputs = { self }: { v = 1; }; }\n").unwrap();
        run_cmd(&git_bin, &["add", "flake.nix"], &git_dep, &git_envs);
        run_cmd(&git_bin, &["commit", "--quiet", "-m", "v1"], &git_dep, &git_envs);
        let rev_1 = String::from_utf8_lossy(
            &run_cmd(&git_bin, &["rev-parse", "HEAD"], &git_dep, &git_envs).stdout,
        )
        .trim()
        .to_string();

        std::fs::write(
            git_host.join("flake.nix"),
            format!(
                "{{ inputs.dep.url = \"git+file://{}\"; outputs = {{ self, dep }}: {{ v = dep.v; }}; }}\n",
                git_dep.display()
            ),
        )
        .unwrap();

        let envs = [("PATH", path_env.as_str())];
        run_cmd(
            &bin_dir.join("nix"),
            &["--store", store_str, "flake", "lock", &format!("path:{}", git_host.display())],
            tmp.path(),
            &envs,
        );

        let git_envs_2 = [
            ("GIT_AUTHOR_NAME", "RNIX Test"),
            ("GIT_AUTHOR_EMAIL", "test@rnix.invalid"),
            ("GIT_COMMITTER_NAME", "RNIX Test"),
            ("GIT_COMMITTER_EMAIL", "test@rnix.invalid"),
            ("GIT_AUTHOR_DATE", "1798411770 +0000"),
            ("GIT_COMMITTER_DATE", "1798411770 +0000"),
        ];
        std::fs::write(git_dep.join("flake.nix"), "{ outputs = { self }: { v = 2; }; }\n").unwrap();
        run_cmd(&git_bin, &["add", "flake.nix"], &git_dep, &git_envs_2);
        run_cmd(&git_bin, &["commit", "--quiet", "-m", "v2"], &git_dep, &git_envs_2);
        let rev_2 = String::from_utf8_lossy(
            &run_cmd(&git_bin, &["rev-parse", "HEAD"], &git_dep, &git_envs_2).stdout,
        )
        .trim()
        .to_string();

        let git_upd = run_cmd(
            &bin_dir.join("nix"),
            &["--store", store_str, "flake", "update", "--flake", &format!("path:{}", git_host.display())],
            tmp.path(),
            &envs,
        );
        let git_upd_stderr = String::from_utf8_lossy(&git_upd.stderr);
        assert!(
            !git_upd_stderr.contains("ERROR snix_glue::snix_store_io")
                && !git_upd_stderr.contains("snix_store_io:"),
            "spurious error in git update stderr:\n{git_upd_stderr}"
        );
        assert!(git_upd_stderr.contains("Updated input 'dep':"), "stderr:\n{git_upd_stderr}");
        assert!(git_upd_stderr.contains(&rev_1), "missing old rev:\n{git_upd_stderr}");
        assert!(git_upd_stderr.contains(&rev_2), "missing new rev:\n{git_upd_stderr}");
    }
}

#[test]
fn test_e2e_error_codes_and_localized_diagnostics() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let store_root = tmp.path().join("root");
    std::fs::create_dir_all(&bin_dir).unwrap();
    install_all_symlinks(&bin_dir);
    let store_str = store_root.to_str().unwrap();
    let sys = host_system();

    let run_expect_err = |exe: &str, args: &[&str], envs: &[(&str, &str)]| -> (Option<i32>, String) {
        let mut cmd = Command::new(bin_dir.join(exe));
        cmd.args(args)
            .current_dir(tmp.path())
            .env_remove("LC_ALL")
            .env_remove("LC_MESSAGES")
            .env_remove("LANG")
            .env_remove("LANGUAGE");
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("failed to spawn command");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    // 1. Eval error under Japanese locale (exit 1, no duplicate prefix, structured guidance)
    let (code_ja, err_ja) = run_expect_err(
        "nix",
        &["--store", store_str, "eval", "--expr", "{ a = 1; }.b"],
        &[("LANG", "ja_JP.UTF-8")],
    );
    assert_eq!(code_ja, Some(1), "stderr:\n{err_ja}");
    assert!(!err_ja.contains("error: error["), "stderr:\n{err_ja}");
    assert!(err_ja.contains("エラーコード: 1 [E005]"), "stderr:\n{err_ja}");
    assert!(err_ja.contains("内容:"), "stderr:\n{err_ja}");
    assert!(err_ja.contains("改善方法:"), "stderr:\n{err_ja}");

    // 2. Eval error under LC_ALL=C (English overrides everything)
    let (code_en, err_en) = run_expect_err(
        "nix",
        &["--store", store_str, "eval", "--expr", "{ a = 1; }.b"],
        &[("LANG", "ja_JP.UTF-8"), ("LC_ALL", "C")],
    );
    assert_eq!(code_en, Some(1), "stderr:\n{err_en}");
    assert!(err_en.contains("Error code: 1 [E005]"), "stderr:\n{err_en}");
    assert!(err_en.contains("Details:"), "stderr:\n{err_en}");
    assert!(err_en.contains("How to fix:"), "stderr:\n{err_en}");

    // 3. Unknown CLI subcommand (exit 1, localized guidance)
    let (code_cli, err_cli) = run_expect_err("nix", &["definitely-unknown-cmd"], &[("LANG", "ja_JP.UTF-8")]);
    assert_eq!(code_cli, Some(1), "stderr:\n{err_cli}");
    assert!(err_cli.contains("エラーコード: 1"), "stderr:\n{err_cli}");

    // 4. Generic build failure -> exit 100 + builder exit code 42 + tail log lines
    let fail_expr = format!(
        r#"derivation {{
  name = "rnix-fail-42";
  system = "{sys}";
  builder = "/bin/sh";
  args = [ "-c" "echo boom-line >&2; exit 42" ];
}}"#
    );
    let (code_100, err_100) = run_expect_err(
        "nix-build",
        &["--store", store_str, "--no-out-link", "-E", &fail_expr],
        &[("LANG", "ja_JP.UTF-8")],
    );
    assert_eq!(code_100, Some(100), "stderr:\n{err_100}");
    assert!(err_100.contains("exit code 42"), "stderr:\n{err_100}");
    assert!(err_100.contains("boom-line"), "stderr:\n{err_100}");
    assert!(err_100.contains("100 (ビルダー終了コード: 42)"), "stderr:\n{err_100}");

    // 5. Build timeout -> exit 101 (use pure shell loop so no external `sleep` is required)
    let slow_expr = format!(
        r#"derivation {{
  name = "rnix-timeout";
  system = "{sys}";
  builder = "/bin/sh";
  args = [ "-c" "while :; do :; done; echo done > $out" ];
}}"#
    );
    let (code_101, err_101) = run_expect_err(
        "nix-build",
        &[
            "--store",
            store_str,
            "--no-out-link",
            "--option",
            "timeout",
            "1",
            "-E",
            &slow_expr,
        ],
        &[("LANG", "ja_JP.UTF-8")],
    );
    assert_eq!(code_101, Some(101), "stderr:\n{err_101}");
    assert!(err_101.contains("エラーコード: 101"), "stderr:\n{err_101}");

    // 6. Fixed-output derivation hash mismatch -> exit 102
    let fod_expr = format!(
        r#"derivation {{
  name = "rnix-fod-mismatch";
  system = "{sys}";
  builder = "/bin/sh";
  args = [ "-c" "echo actual-content > $out" ];
  outputHashMode = "flat";
  outputHashAlgo = "sha256";
  outputHash = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
}}"#
    );
    let (code_102, err_102) = run_expect_err(
        "nix-build",
        &["--store", store_str, "--no-out-link", "-E", &fod_expr],
        &[("LANG", "ja_JP.UTF-8")],
    );
    assert_eq!(code_102, Some(102), "stderr:\n{err_102}");
    assert!(err_102.contains("specified:"), "stderr:\n{err_102}");
    assert!(err_102.contains("got:"), "stderr:\n{err_102}");
    assert!(err_102.contains("エラーコード: 102"), "stderr:\n{err_102}");

    // 7. Non-deterministic `--check` build -> exit 104 (use pure shell read builtin)
    let nondet_expr = format!(
        r#"derivation {{
  name = "rnix-nondet";
  system = "{sys}";
  builder = "/bin/sh";
  args = [ "-c" "read -r u < /proc/sys/kernel/random/uuid; echo \"$u\" > $out" ];
}}"#
    );
    run_cmd(
        &bin_dir.join("nix-build"),
        &["--store", store_str, "--no-out-link", "-E", &nondet_expr],
        tmp.path(),
        &[],
    );
    let (code_104, err_104) = run_expect_err(
        "nix-build",
        &["--store", store_str, "--no-out-link", "--check", "-E", &nondet_expr],
        &[("LANG", "en_US.UTF-8")],
    );
    assert_eq!(code_104, Some(104), "stderr:\n{err_104}");
    assert!(err_104.contains("Error code: 104"), "stderr:\n{err_104}");

    // 8. --keep-going combining timeout (101) + hash mismatch (102) -> bitwise OR 103
    let combined_expr = format!(
        r#"[ ({slow_expr}) ({fod_expr}) ]"#
    );
    let (code_103, err_103) = run_expect_err(
        "nix-build",
        &[
            "--store",
            store_str,
            "--no-out-link",
            "--keep-going",
            "--option",
            "timeout",
            "1",
            "-E",
            &combined_expr,
        ],
        &[("LANG", "ja_JP.UTF-8")],
    );
    assert_eq!(code_103, Some(103), "stderr:\n{err_103}");
    assert!(err_103.contains("エラーコード: 103"), "stderr:\n{err_103}");
}
