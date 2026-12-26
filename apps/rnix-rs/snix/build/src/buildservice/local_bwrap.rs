//! Bubblewrap-based local build service that materializes castore inputs directly into
//! the sandbox's `host_inputs_dir` without requiring a FUSE daemon.
//!
//! This works out of the box inside containers, CI, unprivileged user namespaces, and
//! NixOS systems alike, while still using full Linux namespaces (`--unshare-user`,
//! `--unshare-pid`, `--unshare-ipc`, `--unshare-uts`, `--unshare-net` for non-FODs)
//! and bubblewrap overlayfs for `/nix/store`.

use std::{
    collections::BTreeMap,
    io,
    os::unix::ffi::OsStrExt,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use futures::stream::BoxStream;
use snix_castore::{
    Node, PathComponent, blob_engine::BlobEngine, directoryservice::DirectoryService,
};
use tracing::{Span, info, instrument, warn};
use uuid::Uuid;

use super::{
    BuildConstraints, BuildFailure, BuildRequest, BuildService, BuildUpdate,
    bwrap::resolve_sandbox_shell, streaming::run_build_streaming,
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
    /// Optional local `/nix/store` directory on disk to hardlink/copy inputs from
    /// when already materialized (falls back to castore materialization otherwise).
    #[serde(default)]
    pub local_store_dir: Option<PathBuf>,
    /// Keep failed sandbox directories for debugging (`--keep-failed`).
    #[serde(default)]
    pub keep_failed: bool,
}

/// RAII wrapper around [`BwrapOutputs`] that cleans up the sandbox host working directory
/// once output ingestion completes.
struct CleanupOutputs {
    inner: BwrapOutputs,
    sandbox_dir: PathBuf,
    keep: bool,
}

impl SandboxOutputs for CleanupOutputs {
    async fn find_path(&self, path: impl AsRef<Path> + Send) -> Option<PathBuf> {
        self.inner.find_path(path).await
    }
}

impl Drop for CleanupOutputs {
    fn drop(&mut self) {
        if !self.keep && self.sandbox_dir.exists() {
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

impl<BE, DS> BuildService for LocalBwrapBuildService<BE, DS>
where
    BE: BlobEngine + Clone + 'static,
    DS: DirectoryService + Clone + 'static,
{
    #[instrument(skip_all, fields(build.name=tracing::field::Empty))]
    fn do_build(&self, request: BuildRequest) -> BoxStream<'_, BuildUpdate> {
        let span = Span::current();
        let build_name = Uuid::new_v4();
        let sandbox_path = self.workdir.join(build_name.to_string());
        span.record("build.name", build_name.to_string());

        let outputs = request.outputs.clone();
        let inputs = request.inputs.clone();
        let blob_engine = self.blob_engine.clone();
        let directory_service = self.directory_service.clone();
        let mount_kvm = self.config.mount_kvm;
        let keep_failed = self.config.keep_failed;

        let spec = SandboxSpec::builder()
            .host_workdir(sandbox_path.clone())
            .sandbox_workdir(request.working_dir)
            .scratches(request.scratch_paths)
            .command(request.command_args)
            .env_vars(request.environment_vars)
            .additional_files(request.additional_files)
            .additional_mounts(if mount_kvm {
                vec![Mount::Device("/dev/kvm".into())]
            } else {
                vec![]
            })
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

        run_build_streaming(
            &self.concurrent_builds,
            self.blob_engine.clone(),
            self.directory_service.clone(),
            outputs,
            move || async move {
                info!(sandbox = ?sandbox_path, "Starting local-bwrap sandbox build");
                let host_inputs_dir = sandbox_path.join("host_inputs_dir");
                materialize_inputs(&blob_engine, &directory_service, &inputs, &host_inputs_dir)
                    .await
                    .map_err(BuildFailure::from)?;

                let (stream, inner) = Bwrap::initialize(spec)?.run()?;
                Ok((
                    stream,
                    CleanupOutputs {
                        inner,
                        sandbox_dir: sandbox_path,
                        keep: keep_failed,
                    },
                ))
            },
        )
    }
}
