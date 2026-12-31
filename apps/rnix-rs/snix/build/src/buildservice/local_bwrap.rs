//! Bubblewrap-based local build service that materializes castore inputs directly into
//! the sandbox's `host_inputs_dir` without requiring a FUSE daemon.
//!
//! This works out of the box inside containers, CI, unprivileged user namespaces, and
//! NixOS systems alike, while still using full Linux namespaces (`--unshare-user`,
//! `--unshare-pid`, `--unshare-ipc`, `--unshare-uts`, `--unshare-net` for non-FODs)
//! and bubblewrap overlayfs for `/nix/store`.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    io,
    os::unix::ffi::OsStrExt,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use futures::stream::BoxStream;
use snix_castore::{
    Node, PathComponent, blob_engine::BlobEngine, directoryservice::DirectoryService,
};
use tracing::{Span, info, instrument, warn};
use uuid::Uuid;

use super::{
    BuildConstraints, BuildFailure, BuildRequest, BuildService, BuildUpdate,
    resolve_sandbox_shell,
    streaming::{run_build_streaming, run_build_streaming_local},
};
use crate::{
    bwrap::{Bwrap, BwrapOutputs},
    sandbox::{Mount, SandboxOutputs, SandboxSpec},
};

const DEFAULT_CONCURRENT_BUILDS: usize = 4;

#[derive(serde::Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct LocalBwrapConfig {
    /// Maximum concurrent builds (0 = infer from available CPUs).
    #[serde(default, alias = "j")]
    pub concurrent_builds: usize,
    /// Whether to mount `/dev/kvm` into the build sandbox.
    #[serde(default)]
    pub mount_kvm: bool,
    /// Whether to allow derivations requiring `rocm-gpu` to access `/dev/kfd`, `/dev/dri`, and `/sys`.
    #[serde(default)]
    pub allow_rocm_gpu: bool,
    /// Additional host paths (`[guest=]host[?]`) to bind into the build sandbox.
    #[serde(default)]
    pub sandbox_paths: Vec<String>,
    /// Optional local `/nix/store` directory on disk to mount read-only directly
    /// when already materialized (falls back to castore materialization otherwise).
    #[serde(default)]
    pub local_store_dir: Option<PathBuf>,
    /// Keep failed sandbox directories for debugging (`--keep-failed`).
    #[serde(default)]
    pub keep_failed: bool,
    /// When `true`, emit [`BuildUpdate::ProducedLocalOutput`] pointing at the scratch output
    /// directory instead of ingesting outputs into `BlobEngine` / `DirectoryService`.
    #[serde(default)]
    pub direct_local_outputs: bool,
}

/// RAII wrapper around [`BwrapOutputs`] that cleans up the sandbox host working directory
/// once output consumption/ingestion completes.
struct CleanupOutputs {
    inner: BwrapOutputs,
    sandbox_dir: PathBuf,
    keep: bool,
    succeeded: AtomicBool,
}

impl SandboxOutputs for CleanupOutputs {
    async fn find_path(&self, path: impl AsRef<Path> + Send) -> Option<PathBuf> {
        self.inner.find_path(path).await
    }

    fn mark_succeeded(&self) {
        self.succeeded.store(true, Ordering::Release);
    }
}

impl Drop for CleanupOutputs {
    fn drop(&mut self) {
        let keep_on_fail = self.keep && !self.succeeded.load(Ordering::Acquire);
        if !keep_on_fail && self.sandbox_dir.exists() {
            let _ = make_writable_and_remove(&self.sandbox_dir);
        }
    }
}

fn make_writable_and_remove(path: &Path) -> io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.is_dir() && !meta.file_type().is_symlink() {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o700);
            let _ = std::fs::set_permissions(path, perms);
            if let Ok(entries) = std::fs::read_dir(path) {
                for entry in entries.flatten() {
                    let _ = make_writable_and_remove(&entry.path());
                }
            }
            let _ = std::fs::remove_dir(path);
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

/// Local bubblewrap build service that materializes inputs directly on disk (no FUSE required).
pub struct LocalBwrapBuildService<BE, DS> {
    workdir: PathBuf,
    blob_engine: BE,
    directory_service: DS,
    concurrent_builds: tokio::sync::Semaphore,
    config: LocalBwrapConfig,
}

impl<BE, DS> LocalBwrapBuildService<BE, DS> {
    pub async fn new(
        workdir: PathBuf,
        blob_engine: BE,
        directory_service: DS,
        config: LocalBwrapConfig,
    ) -> io::Result<Self> {
        tokio::fs::create_dir_all(&workdir).await?;
        let concurrent_builds = if config.concurrent_builds == 0 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or_else(|err| {
                    warn!(error=%err, "Could not infer CPU count, falling back to {DEFAULT_CONCURRENT_BUILDS}");
                    DEFAULT_CONCURRENT_BUILDS
                })
        } else {
            config.concurrent_builds
        };

        if config.mount_kvm && !tokio::fs::try_exists("/dev/kvm").await? {
            return Err(io::Error::other("/dev/kvm does not exist on host"));
        }

        Ok(Self {
            workdir,
            blob_engine,
            directory_service,
            concurrent_builds: tokio::sync::Semaphore::new(concurrent_builds.max(1)),
            config,
        })
    }
}

/// Recursively materialize a [`snix_castore::Node`] to `dest` on disk.
async fn materialize_node<BE, DS>(
    blob_engine: &BE,
    directory_service: &DS,
    node: &Node,
    dest: &Path,
) -> io::Result<()>
where
    BE: BlobEngine,
    DS: DirectoryService,
{
    match node {
        Node::File {
            digest,
            size,
            executable,
        } => {
            if let Some(parent) = dest.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let mut reader = blob_engine
                .open_read(digest, Some(*size))
                .await
                .map_err(io::Error::other)?
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("input blob {digest} not found in blob engine"),
                    )
                })?;
            let mut file = tokio::fs::File::create(dest).await?;
            tokio::io::copy(&mut reader, &mut file).await?;
            file.sync_data().await?;
            let mode = if *executable { 0o555 } else { 0o444 };
            tokio::fs::set_permissions(dest, std::fs::Permissions::from_mode(mode)).await?;
        }
        Node::Symlink { target } => {
            if let Some(parent) = dest.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let target_os = std::ffi::OsStr::from_bytes(target.as_ref());
            tokio::fs::symlink(target_os, dest).await?;
        }
        Node::Directory { digest, .. } => {
            tokio::fs::create_dir_all(dest).await?;
            let dir = directory_service
                .get(digest)
                .await
                .map_err(io::Error::other)?
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("input directory {digest} not found in directory service"),
                    )
                })?;
            for (name, child) in dir.into_nodes() {
                let child_path = dest.join(std::ffi::OsStr::from_bytes(name.as_ref()));
                Box::pin(materialize_node(
                    blob_engine,
                    directory_service,
                    &child,
                    &child_path,
                ))
                .await?;
            }
            tokio::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o555)).await?;
        }
    }
    Ok(())
}

async fn materialize_inputs<BE, DS>(
    blob_engine: &BE,
    directory_service: &DS,
    inputs: &BTreeMap<PathComponent, Node>,
    host_inputs_dir: &Path,
) -> io::Result<()>
where
    BE: BlobEngine,
    DS: DirectoryService,
{
    tokio::fs::create_dir_all(host_inputs_dir).await?;
    for (name, node) in inputs {
        let dest = host_inputs_dir.join(std::ffi::OsStr::from_bytes(name.as_ref()));
        materialize_node(blob_engine, directory_service, node, &dest).await?;
    }
    Ok(())
}

fn push_sandbox_path_mount(
    guest: &str,
    host: &str,
    optional: bool,
    additional_mounts: &mut Vec<Mount>,
    mounted_devices: &mut BTreeSet<PathBuf>,
    mounted_ro_dests: &mut BTreeSet<PathBuf>,
    missing_local_err: &mut Option<io::Error>,
) {
    let host_path = PathBuf::from(host);
    let guest_path = PathBuf::from(guest);
    let is_dev = host == "/dev" || host.starts_with("/dev/");

    if !host_path.exists() {
        if !optional && missing_local_err.is_none() {
            *missing_local_err = Some(io::Error::new(
                io::ErrorKind::NotFound,
                format!("required sandbox path '{host}' does not exist on host"),
            ));
        }
        return;
    }

    if is_dev && guest_path == host_path {
        if mounted_devices.insert(host_path.clone()) {
            additional_mounts.push(Mount::Device(host_path));
        }
    } else if mounted_ro_dests.insert(guest_path.clone()) {
        additional_mounts.push(Mount::ReadOnlyInput {
            host_src: host_path,
            guest_dest: guest_path,
            symlink_target: None,
        });
    }
}

impl<BE, DS> BuildService for LocalBwrapBuildService<BE, DS>
where
    BE: BlobEngine + Clone + 'static,
    DS: DirectoryService + Clone + 'static,
{
    fn local_store_dir(&self) -> Option<PathBuf> {
        self.config.local_store_dir.clone()
    }

    #[instrument(skip_all, fields(build.name=tracing::field::Empty))]
    fn do_build(&self, request: BuildRequest) -> BoxStream<'_, BuildUpdate> {
        let span = Span::current();
        let build_name = Uuid::new_v4();
        let sandbox_path = self.workdir.join(build_name.to_string());
        span.record("build.name", build_name.to_string());

        let outputs = request.outputs.clone();
        let blob_engine = self.blob_engine.clone();
        let directory_service = self.directory_service.clone();
        let mount_kvm = self.config.mount_kvm;
        let keep_failed = self.config.keep_failed;
        let direct_local_outputs = self.config.direct_local_outputs;

        let guest_base = Path::new("/").join(&request.inputs_dir);
        let mut additional_mounts = Vec::new();
        let mut mounted_devices: BTreeSet<PathBuf> = BTreeSet::new();
        let mut mounted_ro_dests: BTreeSet<PathBuf> = BTreeSet::new();
        let mut missing_local_err: Option<io::Error> = None;

        if mount_kvm {
            let kvm_path = PathBuf::from("/dev/kvm");
            additional_mounts.push(Mount::Device(kvm_path.clone()));
            mounted_devices.insert(kvm_path);
        }

        let mut ro_paths: Vec<&String> = request
            .constraints
            .iter()
            .filter_map(|c| match c {
                BuildConstraints::AvailableReadOnlyPath(p) => Some(p),
                _ => None,
            })
            .collect();
        ro_paths.sort();

        for path_str in ro_paths {
            let is_rocm_path = matches!(path_str.as_str(), "/dev/kfd" | "/dev/dri" | "/sys");
            if is_rocm_path && !self.config.allow_rocm_gpu {
                if missing_local_err.is_none() {
                    missing_local_err = Some(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "derivation requires system feature 'rocm-gpu', which is not enabled in nix.conf (add 'extra-system-features = rocm-gpu')",
                    ));
                }
                continue;
            }
            push_sandbox_path_mount(
                path_str,
                path_str,
                false,
                &mut additional_mounts,
                &mut mounted_devices,
                &mut mounted_ro_dests,
                &mut missing_local_err,
            );
        }

        for entry in &self.config.sandbox_paths {
            let (raw_spec, optional) = match entry.strip_suffix('?') {
                Some(stripped) => (stripped, true),
                None => (entry.as_str(), false),
            };
            let (guest, host) = match raw_spec.split_once('=') {
                Some((g, h)) => (g, h),
                None => (raw_spec, raw_spec),
            };
            if guest.is_empty() || host.is_empty() {
                continue;
            }
            push_sandbox_path_mount(
                guest,
                host,
                optional,
                &mut additional_mounts,
                &mut mounted_devices,
                &mut mounted_ro_dests,
                &mut missing_local_err,
            );
        }

        let mut mounted_names: BTreeSet<PathComponent> = BTreeSet::new();

        for name in &request.local_input_names {
            let name_os = OsStr::from_bytes(name.as_ref());
            if let Some(ref store_dir) = self.config.local_store_dir {
                let host_src = store_dir.join(name_os);
                if let Ok(meta) = host_src.symlink_metadata() {
                    let symlink_target = if meta.file_type().is_symlink() {
                        std::fs::read_link(&host_src).ok()
                    } else {
                        None
                    };
                    additional_mounts.push(Mount::ReadOnlyInput {
                        host_src,
                        guest_dest: guest_base.join(name_os),
                        symlink_target,
                    });
                    mounted_names.insert(name.clone());
                } else if missing_local_err.is_none() {
                    missing_local_err = Some(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!(
                            "local build input '{}' is missing on disk at '{}'",
                            name_os.to_string_lossy(),
                            host_src.display()
                        ),
                    ));
                }
            } else if missing_local_err.is_none() {
                missing_local_err = Some(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "BuildRequest specified local_input_names without local_store_dir configured",
                ));
            }
        }

        let mut fallback_inputs: BTreeMap<PathComponent, Node> = BTreeMap::new();
        for (name, node) in request.inputs {
            if mounted_names.contains(&name) {
                continue;
            }
            if let Some(ref store_dir) = self.config.local_store_dir {
                let name_os = OsStr::from_bytes(name.as_ref());
                let host_src = store_dir.join(name_os);
                if let Ok(meta) = host_src.symlink_metadata() {
                    let symlink_target = if meta.file_type().is_symlink() {
                        std::fs::read_link(&host_src).ok()
                    } else {
                        None
                    };
                    additional_mounts.push(Mount::ReadOnlyInput {
                        host_src,
                        guest_dest: guest_base.join(name_os),
                        symlink_target,
                    });
                    continue;
                }
            }
            fallback_inputs.insert(name, node);
        }

        let spec = SandboxSpec::builder()
            .host_workdir(sandbox_path.clone())
            .sandbox_workdir(request.working_dir)
            .scratches(request.scratch_paths)
            .command(request.command_args)
            .env_vars(request.environment_vars)
            .additional_files(request.additional_files)
            .additional_mounts(additional_mounts)
            .with_inputs(request.inputs_dir, |_path| Ok(()))
            .allow_network(
                request
                    .constraints
                    .contains(&BuildConstraints::NetworkAccess),
            )
            .provide_shell(
                request
                    .constraints
                    .contains(&BuildConstraints::ProvideBinSh)
                    .then(resolve_sandbox_shell),
            )
            .build();

        if direct_local_outputs {
            run_build_streaming_local(&self.concurrent_builds, outputs, move || async move {
                if let Some(err) = missing_local_err {
                    return Err(BuildFailure::from(err));
                }
                info!(sandbox = ?sandbox_path, "Starting local-bwrap sandbox build (direct local outputs)");
                if !fallback_inputs.is_empty() {
                    let host_inputs_dir = sandbox_path.join("host_inputs_dir");
                    materialize_inputs(
                        &blob_engine,
                        &directory_service,
                        &fallback_inputs,
                        &host_inputs_dir,
                    )
                    .await
                    .map_err(BuildFailure::from)?;
                }

                let (stream, inner) = Bwrap::initialize(spec)?.run()?;
                Ok((
                    stream,
                    CleanupOutputs {
                        inner,
                        sandbox_dir: sandbox_path,
                        keep: keep_failed,
                        succeeded: AtomicBool::new(false),
                    },
                ))
            })
        } else {
            run_build_streaming(
                &self.concurrent_builds,
                self.blob_engine.clone(),
                self.directory_service.clone(),
                outputs,
                move || async move {
                    if let Some(err) = missing_local_err {
                        return Err(BuildFailure::from(err));
                    }
                    info!(sandbox = ?sandbox_path, "Starting local-bwrap sandbox build");
                    if !fallback_inputs.is_empty() {
                        let host_inputs_dir = sandbox_path.join("host_inputs_dir");
                        materialize_inputs(
                            &blob_engine,
                            &directory_service,
                            &fallback_inputs,
                            &host_inputs_dir,
                        )
                        .await
                        .map_err(BuildFailure::from)?;
                    }

                    let (stream, inner) = Bwrap::initialize(spec)?.run()?;
                    Ok((
                        stream,
                        CleanupOutputs {
                            inner,
                            sandbox_dir: sandbox_path,
                            keep: keep_failed,
                            succeeded: AtomicBool::new(false),
                        },
                    ))
                },
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use futures::StreamExt;
    use snix_castore::blob_engine::MockBlobEngine;
    use snix_castore::directoryservice::MockDirectoryService;
    use tempfile::TempDir;

    #[tokio::test]
    async fn local_store_dir_zero_copy_inputs_and_direct_outputs() {
        let tmp = TempDir::new().unwrap();
        let store_dir = tmp.path().join("store");
        let work_dir = tmp.path().join("work");
        std::fs::create_dir_all(&store_dir).unwrap();

        let file_name = "00000000000000000000000000000011-file";
        let dir_name = "00000000000000000000000000000022-dir";
        let link_name = "00000000000000000000000000000033-link";
        let out_name = "00000000000000000000000000000044-out";

        std::fs::write(store_dir.join(file_name), b"hello-file\n").unwrap();
        std::fs::create_dir_all(store_dir.join(dir_name).join("sub")).unwrap();
        std::fs::write(store_dir.join(dir_name).join("sub/data.txt"), b"hello-dir\n").unwrap();
        std::os::unix::fs::symlink(
            format!("/nix/store/{file_name}"),
            store_dir.join(link_name),
        )
        .unwrap();

        // Zero expectations: any call to BlobEngine or DirectoryService will panic.
        let blob_engine = Arc::new(MockBlobEngine::new());
        let directory_service = Arc::new(MockDirectoryService::new());

        let svc = LocalBwrapBuildService::new(
            work_dir,
            blob_engine,
            directory_service,
            LocalBwrapConfig {
                concurrent_builds: 2,
                mount_kvm: false,
                local_store_dir: Some(store_dir.clone()),
                keep_failed: false,
                direct_local_outputs: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let script = format!(
            "IFS= read -r a < /nix/store/{file_name}; \
             IFS= read -r b < /nix/store/{dir_name}/sub/data.txt; \
             IFS= read -r c < /nix/store/{link_name}; \
             printf '%s|%s|%s' \"$a\" \"$b\" \"$c\" > /nix/store/{out_name}"
        );
        let req = BuildRequest {
            command_args: vec!["/bin/sh".into(), "-c".into(), script],
            outputs: vec![crate::buildservice::Output {
                path: format!("nix/store/{out_name}").into(),
                refscan_needles: vec![],
            }],
            environment_vars: vec![],
            inputs: BTreeMap::new(),
            local_input_names: BTreeSet::from([
                file_name.try_into().unwrap(),
                dir_name.try_into().unwrap(),
                link_name.try_into().unwrap(),
            ]),
            inputs_dir: "nix/store".into(),
            constraints: [BuildConstraints::ProvideBinSh].into_iter().collect(),
            working_dir: "build".into(),
            scratch_paths: vec!["build".into(), "nix/store".into()],
            additional_files: vec![],
        };

        let updates: Vec<_> = svc.do_build(req).collect().await;
        let local_out = updates.into_iter().find_map(|u| match u {
            BuildUpdate::ProducedLocalOutput {
                host_path,
                idx,
                _sandbox_guard,
            } => Some((idx, host_path, _sandbox_guard)),
            BuildUpdate::BuildFailure(e) => panic!("build failed unexpectedly: {e}"),
            _ => panic!("unexpected update in direct_local_outputs mode"),
        });
        let (idx, host_path, sandbox_guard) = local_out.expect("expected ProducedLocalOutput");
        assert_eq!(idx, 0);
        assert_eq!(
            std::fs::read_to_string(&host_path).unwrap(),
            "hello-file|hello-dir|hello-file"
        );
        drop(sandbox_guard);
        assert!(!host_path.exists(), "sandbox should clean up once guard drops");
    }

    #[tokio::test]
    async fn local_store_dir_large_closure_uses_args_fd_without_e2big() {
        let tmp = TempDir::new().unwrap();
        let store_dir = tmp.path().join("store");
        let work_dir = tmp.path().join("work");
        std::fs::create_dir_all(&store_dir).unwrap();

        let count = 2600usize;
        let mut local_input_names = BTreeSet::new();
        for i in 0..count {
            let name = format!("{i:032}-in");
            std::fs::write(store_dir.join(&name), format!("val-{i}\n")).unwrap();
            local_input_names.insert(name.as_str().try_into().unwrap());
        }

        let out_name = "00000000000000000000000000009999-out";
        let first_name = format!("{:032}-in", 0);
        let last_name = format!("{:032}-in", count - 1);

        let svc = LocalBwrapBuildService::new(
            work_dir,
            Arc::new(MockBlobEngine::new()),
            Arc::new(MockDirectoryService::new()),
            LocalBwrapConfig {
                concurrent_builds: 1,
                mount_kvm: false,
                local_store_dir: Some(store_dir),
                keep_failed: false,
                direct_local_outputs: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let script = format!(
            "IFS= read -r first < /nix/store/{first_name}; \
             IFS= read -r last < /nix/store/{last_name}; \
             printf '%s|%s' \"$first\" \"$last\" > /nix/store/{out_name}"
        );
        let req = BuildRequest {
            command_args: vec!["/bin/sh".into(), "-c".into(), script],
            outputs: vec![crate::buildservice::Output {
                path: format!("nix/store/{out_name}").into(),
                refscan_needles: vec![],
            }],
            environment_vars: vec![],
            inputs: BTreeMap::new(),
            local_input_names,
            inputs_dir: "nix/store".into(),
            constraints: [BuildConstraints::ProvideBinSh].into_iter().collect(),
            working_dir: "build".into(),
            scratch_paths: vec!["build".into(), "nix/store".into()],
            additional_files: vec![],
        };

        let updates: Vec<_> = svc.do_build(req).collect().await;
        let (host_path, sandbox_guard) = updates
            .into_iter()
            .find_map(|u| match u {
                BuildUpdate::ProducedLocalOutput {
                    host_path,
                    _sandbox_guard,
                    ..
                } => Some((host_path, _sandbox_guard)),
                BuildUpdate::BuildFailure(e) => panic!("large closure build failed: {e}"),
                _ => None,
            })
            .expect("expected ProducedLocalOutput");
        assert_eq!(
            std::fs::read_to_string(&host_path).unwrap(),
            "val-0|val-2599"
        );
        drop(sandbox_guard);
    }

    #[tokio::test]
    async fn rocm_gpu_constraint_rejected_unless_allowed_and_normal_builds_isolate_sys() {
        let tmp = TempDir::new().unwrap();
        let store_dir = tmp.path().join("store");
        let work_dir = tmp.path().join("work");
        std::fs::create_dir_all(&store_dir).unwrap();

        let svc = LocalBwrapBuildService::new(
            work_dir.clone(),
            Arc::new(MockBlobEngine::new()),
            Arc::new(MockDirectoryService::new()),
            LocalBwrapConfig {
                concurrent_builds: 1,
                allow_rocm_gpu: false,
                local_store_dir: Some(store_dir.clone()),
                direct_local_outputs: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let rocm_req = BuildRequest {
            command_args: vec!["/bin/sh".into(), "-c".into(), ":".into()],
            outputs: vec![crate::buildservice::Output {
                path: "nix/store/00000000000000000000000000009998-out".into(),
                refscan_needles: vec![],
            }],
            environment_vars: vec![],
            inputs: BTreeMap::new(),
            local_input_names: BTreeSet::new(),
            inputs_dir: "nix/store".into(),
            constraints: [
                BuildConstraints::ProvideBinSh,
                BuildConstraints::AvailableReadOnlyPath("/dev/kfd".into()),
                BuildConstraints::AvailableReadOnlyPath("/dev/dri".into()),
                BuildConstraints::AvailableReadOnlyPath("/sys".into()),
            ]
            .into_iter()
            .collect(),
            working_dir: "build".into(),
            scratch_paths: vec!["build".into(), "nix/store".into()],
            additional_files: vec![],
        };

        let updates: Vec<_> = svc.do_build(rocm_req).collect().await;
        let failure = updates.into_iter().find_map(|u| match u {
            BuildUpdate::BuildFailure(e) => Some(e.to_string()),
            _ => None,
        });
        assert!(
            failure
                .as_deref()
                .is_some_and(|s| s.contains("rocm-gpu")),
            "expected rocm-gpu rejection, got {failure:?}"
        );

        // Normal build without rocm-gpu must not expose /dev/kfd or /sys
        let normal_out = "00000000000000000000000000009997-out";
        let normal_req = BuildRequest {
            command_args: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!(
                    "printf '%s|%s' \"$(test -e /dev/kfd && echo yes || echo no)\" \"$(test -e /sys && echo yes || echo no)\" > /nix/store/{normal_out}"
                ),
            ],
            outputs: vec![crate::buildservice::Output {
                path: format!("nix/store/{normal_out}"),
                refscan_needles: vec![],
            }],
            environment_vars: vec![],
            inputs: BTreeMap::new(),
            local_input_names: BTreeSet::new(),
            inputs_dir: "nix/store".into(),
            constraints: [BuildConstraints::ProvideBinSh].into_iter().collect(),
            working_dir: "build".into(),
            scratch_paths: vec!["build".into(), "nix/store".into()],
            additional_files: vec![],
        };

        let updates: Vec<_> = svc.do_build(normal_req).collect().await;
        let (host_path, sandbox_guard) = updates
            .into_iter()
            .find_map(|u| match u {
                BuildUpdate::ProducedLocalOutput {
                    host_path,
                    _sandbox_guard,
                    ..
                } => Some((host_path, _sandbox_guard)),
                BuildUpdate::BuildFailure(e) => panic!("normal isolation build failed: {e}"),
                _ => None,
            })
            .expect("expected ProducedLocalOutput");
        assert_eq!(std::fs::read_to_string(&host_path).unwrap(), "no|no");
        drop(sandbox_guard);
    }

    #[tokio::test]
    async fn sandbox_paths_mounts_mapped_and_skips_optional_missing() {
        let tmp = TempDir::new().unwrap();
        let store_dir = tmp.path().join("store");
        let work_dir = tmp.path().join("work");
        let host_file = tmp.path().join("host-extra.txt");
        let missing_opt = tmp.path().join("does-not-exist?");
        std::fs::create_dir_all(&store_dir).unwrap();
        std::fs::write(&host_file, b"extra-sandbox-data").unwrap();

        let out_name = "00000000000000000000000000009996-out";
        let svc = LocalBwrapBuildService::new(
            work_dir,
            Arc::new(MockBlobEngine::new()),
            Arc::new(MockDirectoryService::new()),
            LocalBwrapConfig {
                concurrent_builds: 1,
                sandbox_paths: vec![
                    format!("/sandbox-extra/data.txt={}", host_file.display()),
                    missing_opt.display().to_string(),
                ],
                local_store_dir: Some(store_dir),
                direct_local_outputs: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let req = BuildRequest {
            command_args: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!(
                    "IFS= read -r v < /sandbox-extra/data.txt; printf '%s' \"$v\" > /nix/store/{out_name}"
                ),
            ],
            outputs: vec![crate::buildservice::Output {
                path: format!("nix/store/{out_name}"),
                refscan_needles: vec![],
            }],
            environment_vars: vec![],
            inputs: BTreeMap::new(),
            local_input_names: BTreeSet::new(),
            inputs_dir: "nix/store".into(),
            constraints: [BuildConstraints::ProvideBinSh].into_iter().collect(),
            working_dir: "build".into(),
            scratch_paths: vec!["build".into(), "nix/store".into()],
            additional_files: vec![],
        };

        let updates: Vec<_> = svc.do_build(req).collect().await;
        let (host_path, sandbox_guard) = updates
            .into_iter()
            .find_map(|u| match u {
                BuildUpdate::ProducedLocalOutput {
                    host_path,
                    _sandbox_guard,
                    ..
                } => Some((host_path, _sandbox_guard)),
                BuildUpdate::BuildFailure(e) => panic!("sandbox_paths build failed: {e}"),
                _ => None,
            })
            .expect("expected ProducedLocalOutput");
        assert_eq!(
            std::fs::read_to_string(&host_path).unwrap(),
            "extra-sandbox-data"
        );
        drop(sandbox_guard);
    }
}
