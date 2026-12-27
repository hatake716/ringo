//! End-to-end Nix daemon worker protocol 1.37 roundtrip tests over a live duplex stream
//! backed by `LocalNixStore` and `LocalBwrapBuildService`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bstr::BString;
use nix_compat::derivation::{DerivationBuilder, OutputName, Outputs};
use nix_compat::derived_path::{DerivedPath, OutputSpec};
use nix_compat::nix_daemon::handler::NixDaemon;
use nix_compat::nix_daemon::types::{
    BasicDerivation, BuildMode, BuildResult, BuildStatus, CollectGarbageRequest,
    CollectGarbageResponse, IgnoredZero, KeyedBuildResult, QueryMissingResult,
    UnkeyedValidPathInfo,
};
use nix_compat::nix_daemon::worker_protocol::{ClientSettings, Operation, STDERR_LAST};
use nix_compat::store_path::{StorePath, StorePathName};
use nix_compat::wire::de::{NixRead, NixReader};
use nix_compat::wire::ser::{NixWrite, NixWriterBuilder};
use nix_compat::wire::ProtocolVersion;
use nix_daemon::SnixDaemon;
use rnix_local_store::LocalNixStore;
use snix_build::buildservice::{LocalBwrapBuildService, LocalBwrapConfig};
use snix_build_glue::known_paths::KnownPaths;
use snix_build_glue::scheduler::SchedulerConfig;
use snix_store::nar::NarCalculationService;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const WORKER_MAGIC_1: u64 = 0x6e697863;
const WORKER_MAGIC_2: u64 = 0x6478696f;

#[tokio::test]
async fn test_nix_daemon_protocol_1_37_full_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let blob_engine = snix_castore::utils::gen_test_blob_engine();
    let dir_svc = Arc::new(snix_castore::utils::gen_test_directory_service());
    let nar_svc: Arc<dyn NarCalculationService> = Arc::new(snix_store::nar::Renderer::new(
        blob_engine.clone(),
        dir_svc.clone(),
    ));
    let local_store = Arc::new(
        LocalNixStore::open_rooted(tmp.path(), blob_engine.clone(), dir_svc.clone(), nar_svc)
            .unwrap(),
    );
    let build_service = Arc::new(
        LocalBwrapBuildService::new(
            tmp.path().join("bwrap-work"),
            blob_engine,
            dir_svc,
            LocalBwrapConfig {
                concurrent_builds: 2,
                ..Default::default()
            },
        )
        .await
        .unwrap(),
    );
    let daemon_io = Arc::new(SnixDaemon::with_local_store(
        local_store.clone(),
        build_service,
        vec![],
        SchedulerConfig::default(),
    ));

    let (mut client, server) = tokio::io::duplex(256 * 1024);

    let server_task = tokio::spawn(async move {
        let mut daemon = NixDaemon::initialize(daemon_io, server).await.unwrap();
        let _ = daemon.handle_client().await;
    });

    // 1. Handshake as Nix 2.28 client (protocol 1.37)
    client.write_u64_le(WORKER_MAGIC_1).await.unwrap();
    client.flush().await.unwrap();
    assert_eq!(client.read_u64_le().await.unwrap(), WORKER_MAGIC_2);
    let server_proto = ProtocolVersion::try_from(client.read_u64_le().await.unwrap()).unwrap();
    assert_eq!(server_proto, ProtocolVersion::from_parts(1, 37));

    client
        .write_u64_le(u64::from(ProtocolVersion::from_parts(1, 37)))
        .await
        .unwrap();
    client.write_u64_le(0).await.unwrap(); // cpu affinity
    client.write_u64_le(0).await.unwrap(); // reserve space
    client.flush().await.unwrap();

    let (client_r, client_w) = tokio::io::split(client);
    let mut reader = NixReader::builder()
        .set_version(server_proto)
        .build(client_r);
    let mut writer = NixWriterBuilder::default()
        .set_version(server_proto)
        .build(client_w);

    let daemon_version: String = reader.read_value().await.unwrap();
    assert_eq!(daemon_version, "2.28.0-rnix");
    let trust: u64 = reader.read_number().await.unwrap();
    assert_eq!(trust, 1); // Trusted
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);

    // 2. Initial SetOptions
    writer.write_value(&Operation::SetOptions).await.unwrap();
    writer
        .write_value(&ClientSettings::default())
        .await
        .unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);

    // 3. AddTextToStore (add a text source file + query its path info)
    writer
        .write_value(&Operation::AddTextToStore)
        .await
        .unwrap();
    writer.write_value(&"greeting.txt".to_string()).await.unwrap();
    writer
        .write_value(&bytes::Bytes::from_static(b"hello via nix-daemon!"))
        .await
        .unwrap();
    writer.write_value(&Vec::<StorePath>::new()).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let txt_sp: StorePath = reader.read_value().await.unwrap();
    assert!(local_store.real_path(&txt_sp).exists());

    // QueryPathInfo
    writer.write_value(&Operation::QueryPathInfo).await.unwrap();
    writer.write_value(&txt_sp).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let valid_flag: bool = reader.read_value().await.unwrap();
    assert!(valid_flag);
    let info: UnkeyedValidPathInfo = reader.read_value().await.unwrap();
    assert!(info.nar_size > 0);

    // 4. Construct a real derivation referencing `txt_sp`, add its .drv via AddTextToStore,
    //    query its output map & QueryMissing, then build it via BuildPathsWithResults!
    let mut kp = KnownPaths::default();
    let mut drv_b = DerivationBuilder::default();
    drv_b.command = "/bin/sh".into();
    drv_b.system = "x86_64-linux".into();
    drv_b.arguments = vec!["-c".into(), "cat $src > $out; echo ' + built!' >> $out".into()];
    drv_b.input_sources.insert(txt_sp.clone());
    drv_b.environment.insert("name".into(), BString::from("daemon-demo"));
    drv_b.environment.insert("builder".into(), BString::from("/bin/sh"));
    drv_b.environment.insert("system".into(), BString::from("x86_64-linux"));
    drv_b
        .environment
        .insert("src".into(), BString::from(txt_sp.to_absolute_path()));
    let verified_drv = kp
        .add_derivation(StorePathName::from_str("daemon-demo").unwrap(), drv_b)
        .unwrap()
        .clone();
    let expected_out = verified_drv.outputs().get(&OutputName::out()).unwrap().clone();
    let aterm_bytes = verified_drv.as_unverified().to_aterm_bytes();

    writer
        .write_value(&Operation::AddTextToStore)
        .await
        .unwrap();
    writer
        .write_value(&"daemon-demo.drv".to_string())
        .await
        .unwrap();
    writer
        .write_value(&bytes::Bytes::from(aterm_bytes))
        .await
        .unwrap();
    writer.write_value(&vec![txt_sp.clone()]).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let drv_sp: StorePath = reader.read_value().await.unwrap();
    assert_eq!(drv_sp, *verified_drv.drv_path());

    // QueryDerivationOutputMap
    writer
        .write_value(&Operation::QueryDerivationOutputMap)
        .await
        .unwrap();
    writer.write_value(&drv_sp).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let out_map: BTreeMap<OutputName, Option<StorePath>> = reader.read_value().await.unwrap();
    assert_eq!(out_map.get(&OutputName::out()), Some(&Some(expected_out.clone())));

    // QueryMissing -> should report drv_sp in will_build
    let dp = DerivedPath::Built {
        drv_path: drv_sp.clone(),
        outputs: OutputSpec::All,
    };
    writer.write_value(&Operation::QueryMissing).await.unwrap();
    writer.write_value(&vec![dp.clone()]).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let missing: QueryMissingResult = reader.read_value().await.unwrap();
    assert_eq!(missing.will_build, vec![drv_sp.clone()]);

    // BuildPathsWithResults -> actually executes bubblewrap build & materializes expected_out!
    writer
        .write_value(&Operation::BuildPathsWithResults)
        .await
        .unwrap();
    writer.write_value(&vec![dp.clone()]).await.unwrap();
    writer.write_value(&BuildMode::Normal).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let keyed: Vec<KeyedBuildResult> = reader.read_value().await.unwrap();
    assert_eq!(keyed.len(), 1);
    assert_eq!(keyed[0].result.status, BuildStatus::Built);
    let expected_drv_out = nix_compat::realisation::DrvOutput {
        drv_hash: nix_compat::nixhash::NixHash::Sha256([0u8; 32]),
        output_name: OutputName::out(),
    };
    assert_eq!(
        keyed[0]
            .result
            .built_outputs
            .get(&expected_drv_out)
            .expect("BuildPathsWithResults Built must populate built_outputs")
            .out_path,
        expected_out
    );
    assert_eq!(
        std::fs::read_to_string(local_store.real_path(&expected_out)).unwrap(),
        "hello via nix-daemon! + built!\n"
    );

    // Repeat BuildPathsWithResults when output is AlreadyValid; built_outputs must still be populated!
    writer
        .write_value(&Operation::BuildPathsWithResults)
        .await
        .unwrap();
    writer.write_value(&vec![dp.clone()]).await.unwrap();
    writer.write_value(&BuildMode::Normal).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let keyed_valid: Vec<KeyedBuildResult> = reader.read_value().await.unwrap();
    assert_eq!(keyed_valid.len(), 1);
    assert_eq!(keyed_valid[0].result.status, BuildStatus::AlreadyValid);
    assert_eq!(
        keyed_valid[0]
            .result
            .built_outputs
            .get(&expected_drv_out)
            .expect("BuildPathsWithResults AlreadyValid must populate built_outputs")
            .out_path,
        expected_out
    );

    // BuildDerivation directly (should now return AlreadyValid!)
    let basic_drv = BasicDerivation {
        outputs: Outputs::from(verified_drv.outputs().clone()),
        input_sources: BTreeSet::from([txt_sp.clone()]),
        system: "x86_64-linux".into(),
        command: "/bin/sh".into(),
        arguments: vec!["-c".into(), "cat $src > $out; echo ' + built!' >> $out".into()],
        environment: verified_drv.environment().clone(),
    };
    writer
        .write_value(&Operation::BuildDerivation)
        .await
        .unwrap();
    writer.write_value(&drv_sp).await.unwrap();
    writer.write_value(&basic_drv).await.unwrap();
    writer.write_value(&BuildMode::Normal).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let bres: BuildResult = reader.read_value().await.unwrap();
    assert_eq!(bres.status, BuildStatus::AlreadyValid);
    assert_eq!(
        bres.built_outputs
            .get(&expected_drv_out)
            .expect("BuildDerivation AlreadyValid must populate built_outputs")
            .out_path,
        expected_out
    );

    // AddPermRoot + FindRoots + VerifyStore + OptimiseStore + CollectGarbage
    let out_link = tmp.path().join("my-result");
    writer.write_value(&Operation::AddPermRoot).await.unwrap();
    writer.write_value(&expected_out).await.unwrap();
    writer
        .write_value(&out_link.to_string_lossy().to_string())
        .await
        .unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let root_reply: String = reader.read_value().await.unwrap();
    assert_eq!(root_reply, out_link.to_string_lossy());

    writer.write_value(&Operation::VerifyStore).await.unwrap();
    writer.write_value(&true).await.unwrap();
    writer.write_value(&false).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let verify_errors: bool = reader.read_value().await.unwrap();
    assert!(!verify_errors, "VerifyStore should report no errors");

    writer.write_value(&Operation::OptimiseStore).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    assert_eq!(reader.read_number().await.unwrap(), 1);

    // CollectGarbage (DeleteDead = 2): expected_out is rooted, drv_sp is unrooted & dead!
    writer
        .write_value(&Operation::CollectGarbage)
        .await
        .unwrap();
    writer
        .write_value(&CollectGarbageRequest {
            action: 2,
            paths_to_delete: vec![],
            ignore_liveness: false,
            max_freed: 0,
            reserved1: IgnoredZero,
            reserved2: IgnoredZero,
            reserved3: IgnoredZero,
        })
        .await
        .unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let gc_resp: CollectGarbageResponse = reader.read_value().await.unwrap();
    assert!(gc_resp.paths_deleted.contains(&drv_sp));
    assert!(!gc_resp.paths_deleted.contains(&expected_out));
    assert!(local_store.real_path(&expected_out).exists());

    drop(writer);
    drop(reader);
    server_task.await.unwrap();
}

#[tokio::test]
async fn test_nix_daemon_large_text_add_to_store_and_add_text_to_store() {
    use nix_compat::nix_daemon::handler::DAEMON_MAX_WIRE_BUF_SIZE;
    use nix_compat::nix_daemon::types::ValidPathInfo;

    let tmp = tempfile::tempdir().unwrap();
    let blob_engine = snix_castore::utils::gen_test_blob_engine();
    let dir_svc = Arc::new(snix_castore::utils::gen_test_directory_service());
    let nar_svc: Arc<dyn NarCalculationService> = Arc::new(snix_store::nar::Renderer::new(
        blob_engine.clone(),
        dir_svc.clone(),
    ));
    let local_store = Arc::new(
        LocalNixStore::open_rooted(tmp.path(), blob_engine.clone(), dir_svc.clone(), nar_svc)
            .unwrap(),
    );
    let build_service = Arc::new(
        LocalBwrapBuildService::new(
            tmp.path().join("bwrap-work"),
            blob_engine,
            dir_svc,
            LocalBwrapConfig::default(),
        )
        .await
        .unwrap(),
    );
    let daemon_io = Arc::new(SnixDaemon::with_local_store(
        local_store.clone(),
        build_service,
        vec![],
        SchedulerConfig::default(),
    ));

    let (mut client, server) = tokio::io::duplex(512 * 1024);
    let server_task = tokio::spawn(async move {
        let mut daemon = NixDaemon::initialize(daemon_io, server).await.unwrap();
        let _ = daemon.handle_client().await;
    });

    client.write_u64_le(WORKER_MAGIC_1).await.unwrap();
    client.flush().await.unwrap();
    assert_eq!(client.read_u64_le().await.unwrap(), WORKER_MAGIC_2);
    let server_proto = ProtocolVersion::try_from(client.read_u64_le().await.unwrap()).unwrap();
    client.write_u64_le(u64::from(server_proto)).await.unwrap();
    client.write_u64_le(0).await.unwrap();
    client.write_u64_le(0).await.unwrap();
    client.flush().await.unwrap();

    let (client_r, client_w) = tokio::io::split(client);
    let mut reader = NixReader::builder()
        .set_version(server_proto)
        .set_max_buf_size(DAEMON_MAX_WIRE_BUF_SIZE)
        .build(client_r);
    let mut writer = NixWriterBuilder::default()
        .set_version(server_proto)
        .build(client_w);

    let _ver: String = reader.read_value().await.unwrap();
    let _trust: u64 = reader.read_number().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);

    writer.write_value(&Operation::SetOptions).await.unwrap();
    writer.write_value(&ClientSettings::default()).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);

    // 32 KiB payload (> 8 KiB previous NixReader limit) via legacy Operation::AddTextToStore
    let payload = "0123456789abcdef".repeat(2048);
    assert_eq!(payload.len(), 32768);

    writer.write_value(&Operation::AddTextToStore).await.unwrap();
    writer.write_value(&"large-32k.txt".to_string()).await.unwrap();
    writer
        .write_value(&bytes::Bytes::from(payload.clone()))
        .await
        .unwrap();
    writer.write_value(&Vec::<StorePath>::new()).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let sp_legacy: StorePath = reader.read_value().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(local_store.real_path(&sp_legacy)).unwrap(),
        payload
    );

    // Framed Operation::AddToStore("text:sha256") with the same 32 KiB payload
    writer.write_value(&Operation::AddToStore).await.unwrap();
    writer.write_value(&"large-32k.txt".to_string()).await.unwrap();
    writer.write_value(&"text:sha256".to_string()).await.unwrap();
    writer.write_value(&Vec::<StorePath>::new()).await.unwrap();
    writer.write_value(&false).await.unwrap();
    writer.write_number(payload.len() as u64).await.unwrap();
    writer.write_all(payload.as_bytes()).await.unwrap();
    writer.write_number(0).await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(reader.read_number().await.unwrap(), STDERR_LAST);
    let vpi: ValidPathInfo = reader.read_value().await.unwrap();
    assert_eq!(vpi.path, sp_legacy);

    drop(writer);
    drop(reader);
    server_task.await.unwrap();
}
