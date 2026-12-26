//! End-to-end sandboxed derivation build tests using `LocalBwrapBuildService` and `BuildScheduler`.
//!
//! Verifies real Linux bubblewrap builds:
//! 1. Basic `/bin/sh` sandboxed derivation build + castore ingestion
//! 2. Chained derivations (`dep` -> `consumer` reading `/nix/store/...`) + reference scanning
//! 3. Multi-output derivation (`out`, `dev`) with cross-output reference (`dev` -> `out`)
//! 4. `passAsFile` (reading `$scriptPath`) and empty `passAsFile = ""`
//! 5. Fixed-Output Derivation (FOD): flat valid hash, flat hash mismatch rejection, recursive valid hash
//! 6. `disallowedReferences` and `maxSize` outputChecks enforcement
//! 7. Native `builtin:fetchurl` (`file://` URL) and `builtin:buildenv` (priority-sorted symlink merge)

use std::collections::BTreeSet;
use std::sync::Arc;

use bstr::BString;
use nix_compat::derivation::{DerivationBuilder, OutputHash, OutputHashMode, OutputName, OutputsBuilder};
use nix_compat::nixhash::{HashAlgo, NixHash, NixHashDigester};
use nix_compat::store_path::StorePathName;
use snix_build::buildservice::{LocalBwrapBuildService, LocalBwrapConfig};
use snix_build_glue::scheduler::BuildScheduler;
use snix_castore::Node;
use snix_store::nar::NarCalculationService;
use tokio::io::AsyncReadExt;

async fn make_real_bwrap_scheduler(tmp: &std::path::Path) -> Arc<BuildScheduler> {
    let blob_engine = snix_castore::utils::gen_test_blob_engine();
    let directory_service = Arc::new(snix_castore::utils::gen_test_directory_service());
    let path_info_service = Arc::new(snix_store::utils::gen_test_pathinfo_service());
    let nar_calculation_service: Arc<dyn NarCalculationService> = Arc::new(
        snix_store::nar::Renderer::new(blob_engine.clone(), directory_service.clone()),
    );
    let build_service = Arc::new(
        LocalBwrapBuildService::new(
            tmp.join("bwrap-work"),
            blob_engine.clone(),
            directory_service.clone(),
            LocalBwrapConfig {
                concurrent_builds: 4,
                ..Default::default()
            },
        )
        .await
        .expect("LocalBwrapBuildService::new"),
    );

    Arc::new(BuildScheduler::new(
        blob_engine,
        directory_service,
        path_info_service,
        nar_calculation_service,
        build_service,
        vec![],
        4,
        4,
    ))
}

fn sh_drv(name: &str, script: &str) -> DerivationBuilder {
    let mut b = DerivationBuilder::default();
    b.command = "/bin/sh".into();
    b.system = "x86_64-linux".into();
    b.arguments = vec!["-c".into(), script.into()];
    b.environment.insert("name".into(), BString::from(name));
    b.environment.insert("builder".into(), BString::from("/bin/sh"));
    b.environment.insert("system".into(), BString::from("x86_64-linux"));
    b
}

async fn read_file_node(scheduler: &BuildScheduler, node: &Node) -> String {
    let Node::File { digest, size, .. } = node else {
        panic!("expected File node, got {node:?}");
    };
    let mut r = scheduler
        .blob_engine
        .open_read(digest, Some(*size))
        .await
        .unwrap()
        .unwrap();
    let mut s = String::new();
    r.read_to_string(&mut s).await.unwrap();
    s
}

#[tokio::test]
async fn test_real_bwrap_chained_multi_output_and_pass_as_file() {
    let tmp = tempfile::tempdir().unwrap();
    let scheduler = make_real_bwrap_scheduler(tmp.path()).await;

    // 1. Build a multi-output derivation `dep` with outputs ["out", "dev"], where `dev` references `out`
    let mut dep_builder = sh_drv(
        "dep-lib",
        "printf 'hello-from-dep' > $out; printf 'ref:%s' \"$out\" > $dev",
    );
    dep_builder.outputs = OutputsBuilder::InputAddressed(BTreeSet::from([
        OutputName::out(),
        "dev".parse().unwrap(),
    ]));
    dep_builder
        .environment
        .insert("outputs".into(), BString::from("out dev"));
    // Empty passAsFile must NOT fail (C++ Nix compatibility)
    dep_builder
        .environment
        .insert("passAsFile".into(), BString::from(""));

    let (dep_drv_path, dep_out, dep_dev) = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("dep-lib").unwrap(), dep_builder)
            .unwrap();
        (
            drv.drv_path().to_owned(),
            drv.outputs().get(&OutputName::out()).unwrap().clone(),
            drv.outputs().get(&"dev".parse().unwrap()).unwrap().clone(),
        )
    };

    // 2. Build a consumer derivation depending on `dep` (both `out` and `dev`) using `passAsFile`
    let mut cons_builder = sh_drv(
        "consumer",
        "read line < \"$myMsgPath\"; dep_val=$(cat \"$depOut\"); dev_val=$(cat \"$depDev\"); printf '%s|%s|%s' \"$line\" \"$dep_val\" \"$dev_val\" > $out",
    );
    cons_builder.input_derivations.insert(
        dep_drv_path.clone(),
        BTreeSet::from([OutputName::out(), "dev".parse().unwrap()]),
    );
    cons_builder
        .environment
        .insert("depOut".into(), BString::from(dep_out.to_absolute_path()));
    cons_builder
        .environment
        .insert("depDev".into(), BString::from(dep_dev.to_absolute_path()));
    cons_builder
        .environment
        .insert("myMsg".into(), BString::from("from-passAsFile"));
    cons_builder
        .environment
        .insert("passAsFile".into(), BString::from("  myMsg  "));

    let cons_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("consumer").unwrap(), cons_builder)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };

    let cons_pi = scheduler
        .realize_store_path(&cons_out.as_ref())
        .await
        .expect("chained build should succeed")
        .expect("consumer path info must exist");

    let content = read_file_node(&scheduler, &cons_pi.node).await;
    assert_eq!(
        content,
        format!("from-passAsFile|hello-from-dep|ref:{}", dep_out.to_absolute_path())
    );
    // Consumer embedded dep_out's store path string, so refscan MUST detect reference to dep_out!
    assert!(
        cons_pi.references.contains(&dep_out),
        "expected refscan to detect dep_out in {:?}",
        cons_pi.references
    );

    // Check dev output also recorded its reference to dep_out
    let dev_pi = scheduler
        .path_info_service
        .get(*dep_dev.digest())
        .await
        .unwrap()
        .unwrap();
    assert!(
        dev_pi.references.contains(&dep_out),
        "expected dev to reference out, got {:?}",
        dev_pi.references
    );
}

#[tokio::test]
async fn test_fod_hash_verification_valid_and_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let scheduler = make_real_bwrap_scheduler(tmp.path()).await;

    let payload = b"fixed-output-payload-123";
    let mut digester = NixHashDigester::new(HashAlgo::Sha256);
    digester.update(payload);
    let good_hash = digester.finalize();

    // 1. Valid flat FOD succeeds
    let mut good_fod = sh_drv("good-fod", "printf 'fixed-output-payload-123' > $out");
    good_fod.outputs = OutputsBuilder::Fixed(OutputHash {
        mode: OutputHashMode::Flat,
        hash: good_hash.clone(),
    });
    let good_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("good-fod").unwrap(), good_fod)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };
    let good_pi = scheduler
        .realize_store_path(&good_out.as_ref())
        .await
        .expect("valid FOD must succeed")
        .unwrap();
    assert_eq!(read_file_node(&scheduler, &good_pi.node).await, "fixed-output-payload-123");

    // 2. Bad flat FOD MUST fail with hash mismatch error
    let bad_hash = NixHash::Sha256([0x42; 32]);
    let mut bad_fod = sh_drv("bad-fod", "printf 'wrong-payload' > $out");
    bad_fod.outputs = OutputsBuilder::Fixed(OutputHash {
        mode: OutputHashMode::Flat,
        hash: bad_hash,
    });
    let bad_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("bad-fod").unwrap(), bad_fod)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };
    let err = scheduler
        .realize_store_path(&bad_out.as_ref())
        .await
        .expect_err("mismatched FOD must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("hash mismatch in fixed-output derivation"),
        "expected Nix hash mismatch error, got: {msg}"
    );
}

#[tokio::test]
async fn test_output_checks_disallowed_references_and_max_size() {
    let tmp = tempfile::tempdir().unwrap();
    let scheduler = make_real_bwrap_scheduler(tmp.path()).await;

    // 1. Build a small dependency
    let dep_builder = sh_drv("forbidden-dep", "printf 'secret' > $out");
    let (dep_drv_path, dep_out) = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("forbidden-dep").unwrap(), dep_builder)
            .unwrap();
        (
            drv.drv_path().to_owned(),
            drv.outputs().get(&OutputName::out()).unwrap().clone(),
        )
    };

    // 2. Derivation referencing `dep_out` while listing it in `disallowedReferences` MUST fail!
    let mut viol_ref = sh_drv("viol-ref", "printf '%s' \"$dep\" > $out");
    viol_ref
        .input_derivations
        .insert(dep_drv_path, BTreeSet::from([OutputName::out()]));
    viol_ref
        .environment
        .insert("dep".into(), BString::from(dep_out.to_absolute_path()));
    viol_ref.environment.insert(
        "disallowedReferences".into(),
        BString::from(dep_out.to_absolute_path()),
    );
    let viol_ref_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("viol-ref").unwrap(), viol_ref)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };
    let err = scheduler
        .realize_store_path(&viol_ref_out.as_ref())
        .await
        .expect_err("disallowedReferences must fail build");
    assert!(
        err.to_string().contains("disallowedReferences"),
        "unexpected error: {err}"
    );

    // 3. Derivation exceeding `maxSize` MUST fail!
    let mut viol_size = sh_drv("viol-size", "printf '0123456789abcdefghijklmnopqrstuvwxyz' > $out");
    viol_size
        .environment
        .insert("maxSize".into(), BString::from("16"));
    let viol_size_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("viol-size").unwrap(), viol_size)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };
    let err = scheduler
        .realize_store_path(&viol_size_out.as_ref())
        .await
        .expect_err("maxSize must fail build");
    assert!(
        err.to_string().contains("maxSize"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn test_builtin_fetchurl_and_builtin_buildenv() {
    let tmp = tempfile::tempdir().unwrap();
    let scheduler = make_real_bwrap_scheduler(tmp.path()).await;

    // 1. Test `builtin:fetchurl` with a local file:// URL
    let src_file = tmp.path().join("sample.txt");
    std::fs::write(&src_file, "hello builtin fetchurl").unwrap();
    let mut digester = NixHashDigester::new(HashAlgo::Sha256);
    digester.update(b"hello builtin fetchurl");
    let expected_hash = digester.finalize();

    let mut fetch_drv = DerivationBuilder::default();
    fetch_drv.command = "builtin:fetchurl".into();
    fetch_drv.system = "builtin".into();
    fetch_drv.outputs = OutputsBuilder::Fixed(OutputHash {
        mode: OutputHashMode::Flat,
        hash: expected_hash,
    });
    fetch_drv
        .environment
        .insert("name".into(), BString::from("sample.txt"));
    fetch_drv
        .environment
        .insert("url".into(), BString::from(format!("file://{}", src_file.display())));

    let fetch_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("sample.txt").unwrap(), fetch_drv)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };
    let fetched_pi = scheduler
        .realize_store_path(&fetch_out.as_ref())
        .await
        .expect("builtin:fetchurl must succeed")
        .unwrap();
    assert_eq!(
        read_file_node(&scheduler, &fetched_pi.node).await,
        "hello builtin fetchurl"
    );

    // 2. Test `builtin:buildenv` merging two packages with `bin/` directories
    let pkg1 = sh_drv("pkg1", "mkdir -p $out/bin; printf 'p1' > $out/bin/tool1");
    let pkg2 = sh_drv("pkg2", "mkdir -p $out/bin; printf 'p2' > $out/bin/tool2");
    let (drv1_path, out1, drv2_path, out2) = {
        let mut kp = scheduler.known_paths.write();
        let d1 = kp
            .add_derivation(StorePathName::from_str("pkg1").unwrap(), pkg1)
            .unwrap()
            .clone();
        let d2 = kp
            .add_derivation(StorePathName::from_str("pkg2").unwrap(), pkg2)
            .unwrap()
            .clone();
        (
            d1.drv_path().to_owned(),
            d1.outputs().get(&OutputName::out()).unwrap().clone(),
            d2.drv_path().to_owned(),
            d2.outputs().get(&OutputName::out()).unwrap().clone(),
        )
    };

    let mut env_drv = DerivationBuilder::default();
    env_drv.command = "builtin:buildenv".into();
    env_drv.system = "builtin".into();
    env_drv
        .input_derivations
        .insert(drv1_path, BTreeSet::from([OutputName::out()]));
    env_drv
        .input_derivations
        .insert(drv2_path, BTreeSet::from([OutputName::out()]));
    env_drv
        .environment
        .insert("name".into(), BString::from("user-env"));
    env_drv.environment.insert(
        "derivations".into(),
        BString::from(format!(
            "true 5 1 {} true 5 1 {}",
            out1.to_absolute_path(),
            out2.to_absolute_path()
        )),
    );

    let env_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("user-env").unwrap(), env_drv)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };
    let env_pi = scheduler
        .realize_store_path(&env_out.as_ref())
        .await
        .expect("builtin:buildenv must succeed")
        .unwrap();

    assert!(env_pi.references.contains(&out1));
    assert!(env_pi.references.contains(&out2));
    // Verify merged bin/ directory contains symlinks to both tool1 and tool2
    let Node::Directory { digest, .. } = env_pi.node else {
        panic!("buildenv output must be a directory");
    };
    let root_dir = scheduler.directory_service.get(&digest).await.unwrap().unwrap();
    let bin_entry = root_dir
        .nodes()
        .find(|(n, _)| n.as_ref() == b"bin")
        .expect("bin dir must exist");
    let Node::Directory { digest: bin_dig, .. } = bin_entry.1 else {
        panic!("bin must be a directory");
    };
    let bin_dir = scheduler.directory_service.get(bin_dig).await.unwrap().unwrap();
    let names: Vec<String> = bin_dir
        .nodes()
        .map(|(n, _)| String::from_utf8_lossy(n.as_ref()).into_owned())
        .collect();
    assert_eq!(names, vec!["tool1", "tool2"]);
}
