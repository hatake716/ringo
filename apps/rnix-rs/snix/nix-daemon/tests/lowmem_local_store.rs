//! Zero-RAM local-store end-to-end tests with `MockBlobEngine` & `MockDirectoryService`
//! and `SnixDaemon` build-failure propagation tests.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::Arc;

use bstr::BString;
use nix_compat::derivation::{DerivationBuilder, OutputHash, OutputHashMode, OutputName, OutputsBuilder};
use nix_compat::derived_path::{DerivedPath, OutputSpec};
use nix_compat::nix_daemon::NixDaemonIO;
use nix_compat::nix_daemon::types::{BuildMode, BuildStatus};
use nix_compat::nixbase32;
use nix_compat::nixhash::{HashAlgo, NixHashDigester};
use nix_compat::store_path::{StorePath, StorePathName};
use nix_daemon::SnixDaemon;
use rnix_local_store::LocalNixStore;
use snix_build::buildservice::{LocalBwrapBuildService, LocalBwrapConfig};
use snix_build_glue::scheduler::{BuildScheduler, SchedulerConfig};
use snix_castore::blob_engine::MockBlobEngine;
use snix_castore::directoryservice::MockDirectoryService;
use snix_store::nar::{DiskExtraHash, NarCalculationService, Renderer, scan_and_hash_path, stream_disk_path_as_nar};
use snix_store::pathinfoservice::PathInfoService;
use tokio::io::AsyncReadExt;
use url::Url;

fn make_zero_ram_local_setup(
    tmp: &std::path::Path,
) -> (Arc<LocalNixStore>, Arc<BuildScheduler>, Arc<MockBlobEngine>) {
    // Zero expectations on MockBlobEngine / MockDirectoryService: any castore access panics.
    let blob_engine = Arc::new(MockBlobEngine::new());
    let directory_service = Arc::new(MockDirectoryService::new());
    let nar_calc: Arc<dyn NarCalculationService> =
        Arc::new(Renderer::new(blob_engine.clone(), directory_service.clone()));

    let local_store = Arc::new(
        LocalNixStore::open_rooted(
            tmp,
            blob_engine.clone(),
            directory_service.clone(),
            nar_calc.clone(),
        )
        .unwrap(),
    );

    let local_store_dir = local_store.store_dir().to_path_buf();
    let rt = tokio::runtime::Handle::current();
    let build_service = Arc::new(tokio::task::block_in_place(|| {
        rt.block_on(LocalBwrapBuildService::new(
            tmp.join("bwrap-work"),
            blob_engine.clone(),
            directory_service.clone(),
            LocalBwrapConfig {
                concurrent_builds: 2,
                mount_kvm: false,
                local_store_dir: Some(local_store_dir),
                keep_failed: false,
                direct_local_outputs: true,
                ..Default::default()
            },
        ))
        .unwrap()
    }));

    let scheduler = Arc::new(BuildScheduler::new(
        blob_engine.clone(),
        directory_service,
        local_store.clone() as Arc<dyn PathInfoService>,
        nar_calc,
        build_service,
        vec![],
        2,
        2,
    ));

    (local_store, scheduler, blob_engine)
}

fn sh_drv(name: &str, script: &str) -> DerivationBuilder {
    let mut b = DerivationBuilder::default();
    b.command = "/bin/sh".into();
    b.system = "x86_64-linux".into();
    b.arguments = vec!["-c".into(), script.into()];
    b.environment.insert("name".into(), BString::from(name));
    b.environment.insert("builder".into(), BString::from("/bin/sh"));
    b.environment
        .insert("system".into(), BString::from("x86_64-linux"));
    b
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_ram_local_store_builds_fod_checks_buildenv_and_substituter() {
    let tmp = tempfile::tempdir().unwrap();
    let (local_store, scheduler, _mock_blob) = make_zero_ram_local_setup(tmp.path());

    // 1. Chained + multi-output build + refscan + canonical 0444/0555 & mtime 1s
    let mut dep_builder = sh_drv(
        "dep-lib",
        "printf 'hello-dep\\n' > $out; printf 'ref:%s' \"$out\" > $dev",
    );
    dep_builder.outputs = OutputsBuilder::InputAddressed(BTreeSet::from([
        OutputName::out(),
        "dev".parse().unwrap(),
    ]));
    dep_builder
        .environment
        .insert("outputs".into(), BString::from("out dev"));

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

    let mut cons_builder = sh_drv(
        "consumer",
        "IFS= read -r a < \"$depOut\"; dev=$(while IFS= read -r l || [ -n \"$l\" ]; do printf '%s' \"$l\"; done < \"$depDev\"); printf '%s|%s' \"$a\" \"$dev\" > $out",
    );
    cons_builder.input_derivations.insert(
        dep_drv_path,
        BTreeSet::from([OutputName::out(), "dev".parse().unwrap()]),
    );
    cons_builder
        .environment
        .insert("depOut".into(), BString::from(dep_out.to_absolute_path()));
    cons_builder
        .environment
        .insert("depDev".into(), BString::from(dep_dev.to_absolute_path()));

    let cons_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("consumer").unwrap(), cons_builder)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };

    let cons_meta = scheduler
        .realize_store_path_metadata(&cons_out.as_ref())
        .await
        .expect("zero-RAM chained build must succeed")
        .expect("consumer metadata must exist");

    let disk_cons = local_store.real_path(&cons_out);
    assert_eq!(
        std::fs::read_to_string(&disk_cons).unwrap(),
        format!("hello-dep|ref:{}", dep_out.to_absolute_path())
    );
    assert!(cons_meta.references.contains(&dep_out));
    let cons_fs_meta = std::fs::symlink_metadata(&disk_cons).unwrap();
    assert_eq!(cons_fs_meta.permissions().mode() & 0o777, 0o444);
    assert_eq!(cons_fs_meta.mtime(), 1);

    // 2. FOD verification (valid + mismatch) without touching MockBlobEngine
    let fod_payload = b"fixed-zero-ram-payload";
    let mut d = NixHashDigester::new(HashAlgo::Sha256);
    d.update(fod_payload);
    let expected_hash = d.finalize();

    let mut fod_ok = sh_drv("fod-ok", "printf 'fixed-zero-ram-payload' > $out");
    fod_ok.outputs = OutputsBuilder::Fixed(OutputHash {
        mode: OutputHashMode::Flat,
        hash: expected_hash.clone(),
    });
    let fod_ok_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("fod-ok").unwrap(), fod_ok)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };
    scheduler
        .realize_store_path_metadata(&fod_ok_out.as_ref())
        .await
        .expect("valid FOD must succeed");
    assert_eq!(
        std::fs::read(local_store.real_path(&fod_ok_out)).unwrap(),
        fod_payload
    );

    let mut fod_bad = sh_drv("fod-bad", "printf 'wrong-payload' > $out");
    fod_bad.outputs = OutputsBuilder::Fixed(OutputHash {
        mode: OutputHashMode::Flat,
        hash: expected_hash,
    });
    let fod_bad_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("fod-bad").unwrap(), fod_bad)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };
    let fod_err = scheduler
        .realize_store_path_metadata(&fod_bad_out.as_ref())
        .await
        .expect_err("mismatched FOD must fail");
    assert!(fod_err.to_string().contains("hash mismatch"), "err: {fod_err}");

    // 3. outputChecks (`disallowedReferences`) enforced locally without BlobEngine
    let mut bad_ref = sh_drv("bad-ref", "printf '%s' \"$forbidden\" > $out");
    bad_ref
        .input_sources
        .insert(fod_ok_out.clone());
    bad_ref
        .environment
        .insert("forbidden".into(), BString::from(fod_ok_out.to_absolute_path()));
    bad_ref.environment.insert(
        "disallowedReferences".into(),
        BString::from(fod_ok_out.to_absolute_path()),
    );
    let bad_ref_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("bad-ref").unwrap(), bad_ref)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };
    let ref_err = scheduler
        .realize_store_path_metadata(&bad_ref_out.as_ref())
        .await
        .expect_err("disallowedReferences violation must fail");
    assert!(
        ref_err.to_string().contains("disallowedReferences"),
        "err: {ref_err}"
    );

    // 4. `builtin:buildenv` using two directory-based local store outputs without BlobEngine
    let pkg1 = sh_drv("env-pkg1", "mkdir -p $out/bin; printf 'p1' > $out/bin/tool1");
    let pkg2 = sh_drv("env-pkg2", "mkdir -p $out/bin; printf 'p2' > $out/bin/tool2");
    let (pkg1_drv, pkg1_out, pkg2_drv, pkg2_out) = {
        let mut kp = scheduler.known_paths.write();
        let d1 = kp
            .add_derivation(StorePathName::from_str("env-pkg1").unwrap(), pkg1)
            .unwrap()
            .clone();
        let d2 = kp
            .add_derivation(StorePathName::from_str("env-pkg2").unwrap(), pkg2)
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
        .insert(pkg1_drv, BTreeSet::from([OutputName::out()]));
    env_drv
        .input_derivations
        .insert(pkg2_drv, BTreeSet::from([OutputName::out()]));
    env_drv.environment.insert("name".into(), BString::from("zero-env"));
    env_drv.environment.insert(
        "derivations".into(),
        BString::from(format!(
            "true 5 1 {} true 5 1 {}",
            pkg1_out.to_absolute_path(),
            pkg2_out.to_absolute_path()
        )),
    );
    let env_out = {
        let mut kp = scheduler.known_paths.write();
        let drv = kp
            .add_derivation(StorePathName::from_str("zero-env").unwrap(), env_drv)
            .unwrap();
        drv.outputs().get(&OutputName::out()).unwrap().clone()
    };
    let env_meta = scheduler
        .realize_store_path_metadata(&env_out.as_ref())
        .await
        .expect("builtin:buildenv must succeed")
        .expect("buildenv metadata must exist");
    assert!(env_meta.references.contains(&pkg1_out));
    assert!(env_meta.references.contains(&pkg2_out));
    let env_disk = local_store.real_path(&env_out);
    assert!(env_disk.join("bin/tool1").symlink_metadata().is_ok());
    assert!(env_disk.join("bin/tool2").symlink_metadata().is_ok());

    // 5. `file://` binary cache substitution (`try_substitute_store_path_metadata`) without BlobEngine
    let cache_dir = tmp.path().join("cache");
    let src_tree = tmp.path().join("cache-src");
    std::fs::create_dir_all(cache_dir.join("nar")).unwrap();
    std::fs::create_dir_all(src_tree.join("bin")).unwrap();
    std::fs::write(src_tree.join("readme.txt"), b"from-cache").unwrap();
    std::fs::write(src_tree.join("bin/tool"), b"#!/bin/sh\necho ok\n").unwrap();
    std::fs::set_permissions(src_tree.join("bin/tool"), std::fs::Permissions::from_mode(0o755))
        .unwrap();
    std::os::unix::fs::symlink("tool", src_tree.join("bin/tool-link")).unwrap();

    let scan = scan_and_hash_path(src_tree.clone(), vec![], DiskExtraHash::None)
        .await
        .unwrap();
    let nar_b32 = nixbase32::encode(&scan.nar_sha256);
    let nar_rel = format!("nar/{nar_b32}.nar");
    let mut nar_reader = stream_disk_path_as_nar(src_tree).unwrap();
    let mut nar_bytes = Vec::new();
    nar_reader.read_to_end(&mut nar_bytes).await.unwrap();
    std::fs::write(cache_dir.join(&nar_rel), &nar_bytes).unwrap();

    let cached_sp =
        StorePath::from_bytes(b"000000000000000000000000000000aa-cached-tree").unwrap();
    let narinfo = format!(
        "StorePath: {}\nURL: {}\nCompression: none\nFileHash: sha256:{}\nFileSize: {}\nNarHash: sha256:{}\nNarSize: {}\n",
        cached_sp.to_absolute_path(),
        nar_rel,
        nar_b32,
        nar_bytes.len(),
        nar_b32,
        scan.nar_size,
    );
    std::fs::write(
        cache_dir.join(format!("{}.narinfo", nixbase32::encode(cached_sp.digest()))),
        narinfo,
    )
    .unwrap();

    scheduler.set_config(SchedulerConfig {
        substituters: vec![Url::from_directory_path(&cache_dir).unwrap()],
        trusted_public_keys: vec![],
        require_sigs: false,
        ..Default::default()
    });

    let sub_meta = scheduler
        .try_substitute_store_path_metadata(&cached_sp)
        .await
        .unwrap()
        .expect("cache substitution must succeed");
    assert_eq!(sub_meta.store_path, cached_sp);

    let committed = local_store.real_path(&cached_sp);
    assert_eq!(
        std::fs::read_to_string(committed.join("readme.txt")).unwrap(),
        "from-cache"
    );
    let dir_m = std::fs::symlink_metadata(&committed).unwrap();
    let file_m = std::fs::symlink_metadata(committed.join("readme.txt")).unwrap();
    let exec_m = std::fs::symlink_metadata(committed.join("bin/tool")).unwrap();
    let link_m = std::fs::symlink_metadata(committed.join("bin/tool-link")).unwrap();
    assert_eq!(dir_m.permissions().mode() & 0o777, 0o555);
    assert_eq!(dir_m.mtime(), 1);
    assert_eq!(file_m.permissions().mode() & 0o777, 0o444);
    assert_eq!(file_m.mtime(), 1);
    assert_eq!(exec_m.permissions().mode() & 0o777, 0o555);
    assert_eq!(exec_m.mtime(), 1);
    assert!(link_m.file_type().is_symlink());
    assert_eq!(link_m.mtime(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_propagates_failing_and_missing_output_builds() {
    let tmp = tempfile::tempdir().unwrap();
    let blob_engine = Arc::new(MockBlobEngine::new());
    let directory_service = Arc::new(MockDirectoryService::new());
    let nar_calc: Arc<dyn NarCalculationService> =
        Arc::new(Renderer::new(blob_engine.clone(), directory_service.clone()));

    let local_store = Arc::new(
        LocalNixStore::open_rooted(tmp.path(), blob_engine.clone(), directory_service.clone(), nar_calc)
            .unwrap(),
    );
    let build_service = Arc::new(
        LocalBwrapBuildService::new(
            tmp.path().join("bwrap-work"),
            blob_engine,
            directory_service,
            LocalBwrapConfig {
                concurrent_builds: 2,
                mount_kvm: false,
                local_store_dir: Some(local_store.store_dir().to_path_buf()),
                keep_failed: false,
                direct_local_outputs: true,
                ..Default::default()
            },
        )
        .await
        .unwrap(),
    );
    let daemon = Arc::new(SnixDaemon::with_local_store(
        local_store.clone(),
        build_service,
        vec![],
        SchedulerConfig::default(),
    ));

    let write_and_persist = |name: &str, script: &str| {
        let local_store = local_store.clone();
        let drv = sh_drv(name, script);
        let mut kp = daemon.build_scheduler.known_paths.write();
        let built = kp
            .add_derivation(StorePathName::from_str(name).unwrap(), drv)
            .unwrap()
            .clone();
        drop(kp);
        let sp = built.drv_path().to_owned();
        let aterm = built.as_unverified().to_aterm_bytes();
        let outs: BTreeMap<String, StorePath> = built
            .outputs()
            .iter()
            .map(|(n, p)| (n.as_str().to_string(), p.clone()))
            .collect();
        async move {
            local_store
                .write_derivation(&sp, &aterm, vec![], &outs)
                .await
                .unwrap();
            sp
        }
    };

    // Case 1: builder exits nonzero
    let fail_drv = write_and_persist("fail-exit", "exit 7").await;
    // Case 2: builder exits 0 WITHOUT creating $out
    let silent_missing_drv = write_and_persist("missing-out", ":").await;

    for drv_sp in [&fail_drv, &silent_missing_drv] {
        let dp = DerivedPath::Built {
            drv_path: drv_sp.clone(),
            outputs: OutputSpec::All,
        };
        let results = daemon
            .build_paths_with_results(vec![dp.clone()], BuildMode::Normal)
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].result.status, BuildStatus::PermanentFailure);
        assert!(
            daemon
                .build_paths(vec![dp], BuildMode::Normal)
                .await
                .is_err(),
            "build_paths must fail for {}",
            drv_sp
        );
    }
}
