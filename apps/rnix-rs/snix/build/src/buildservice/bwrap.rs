use std::{
    io,
    path::{Path, PathBuf},
};

use futures::stream::BoxStream;
use snix_castore::{
    blob_engine::BlobEngine, directoryservice::DirectoryService, fs::fuse::FuseDaemon,
};
use tracing::{Span, info, instrument, warn};
use uuid::Uuid;

use super::BuildService;
use crate::{
    buildservice::{BuildConstraints, BuildRequest, BuildUpdate, streaming::run_build_streaming},
    bwrap::Bwrap,
    sandbox::{Mount, SandboxSpec},
};
pub(crate) fn resolve_sandbox_shell() -> PathBuf {
    if let Ok(p) = std::env::var("SNIX_BUILD_SANDBOX_SHELL") {
        return PathBuf::from(p);
    }
    if let Some(p) = option_env!("SNIX_BUILD_SANDBOX_SHELL") {
        return PathBuf::from(p);
    }
    for candidate in ["/bin/busybox", "/usr/bin/busybox", "/bin/sh"] {
        if Path::new(candidate).exists() {
            return PathBuf::from(candidate);
        }
    }
    PathBuf::from("/bin/sh")
}
const DEFAULT_CONCURRENT_BUILDS: usize = 4;

#[derive(serde::Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BubblewrapBuildServiceConfig {
    /// The number of concurrent builds allowed.
    ///
    /// If the value is 0, the value will be inferred from numcpu on the machine.
    #[serde(default, alias = "j")]
    concurrent_builds: usize,
    /// Whether to mount /dev/kvm into the build sandbox.
    ///
    /// Note that the server will fail to start if /dev/kvm does not exist or not accessible.
    #[serde(default)]
    mount_kvm: bool,
}

pub struct BubblewrapBuildService<BE, DS> {
    /// Root path in which all builds run
    workdir: PathBuf,

    /// Handle to a [BlobEngine], used by filesystems spawned during builds.
    blob_engine: BE,
    /// Handle to a [DirectoryService], used by filesystems spawned during builds.
    directory_service: DS,

    /// semaphore to track number of concurrently running builds.
    /// this is necessary, as otherwise we very quickly run out of open file handles.
    concurrent_builds: tokio::sync::Semaphore,

    /// Config options for the build service.
    config: BubblewrapBuildServiceConfig,
}
impl<BS, DS> BubblewrapBuildService<BS, DS> {
    pub async fn new(
        workdir: PathBuf,
        blob_engine: BS,
        directory_service: DS,
        config: BubblewrapBuildServiceConfig,
    ) -> io::Result<Self> {
        // We map root inside the container to the uid/gid this is running at,
        // and allocate one for uid 1000 into the container from the range we
        // got in /etc/sub{u,g}id.
        // FUTUREWORK: use different uids?

        let concurrent_builds = if config.concurrent_builds == 0 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or_else(|err| {
                    warn!(error=%err, "Could not infer numcpu on the machine. Falling back to {}", DEFAULT_CONCURRENT_BUILDS);
                    DEFAULT_CONCURRENT_BUILDS
                })
        } else {
            config.concurrent_builds
        };

        if config.mount_kvm && !tokio::fs::try_exists("/dev/kvm").await? {
            Err(io::Error::other("/dev/kvm does not exist on host"))
        } else {
            Ok(Self {
                workdir,
                blob_engine,
                directory_service,
                concurrent_builds: tokio::sync::Semaphore::new(concurrent_builds),
                config,
            })
        }
    }
}

impl<BE, DS> BubblewrapBuildService<BE, DS>
where
    BE: BlobEngine + Clone + 'static,
    DS: DirectoryService + Clone + 'static,
{
    fn make_spec(&self, request: BuildRequest, sandbox_path: &Path) -> SandboxSpec {
        let blob_engine = self.blob_engine.clone();
        let directory_service = self.directory_service.clone();

        SandboxSpec::builder()
            .host_workdir(sandbox_path.to_path_buf())
            .sandbox_workdir(request.working_dir)
            .scratches(request.scratch_paths)
            .command(request.command_args)
            .env_vars(request.environment_vars)
            .additional_files(request.additional_files)
            .additional_mounts(if self.config.mount_kvm {
                vec![Mount::Device("/dev/kvm".into())]
            } else {
                vec![]
            })
            .with_inputs(request.inputs_dir, move |path| {
                let root_nodes = Box::new(request.inputs.clone());
                let fs = snix_castore::fs::SnixStoreFs::new(
                    blob_engine.clone(),
                    directory_service.clone(),
                    root_nodes,
                    snix_castore::fs::FSSettings {
                        list_root: true,
                        uid_gid_override: None,
                        show_xattr: false,
                    },
                    tokio::runtime::Handle::current(),
                );
                // FUTUREWORK: make fuse daemon threads configurable?
                FuseDaemon::new(fs, path, 4, false)
            })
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
            .build()
    }
}

impl<BE, DS> BuildService for BubblewrapBuildService<BE, DS>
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

        let spec = self.make_spec(request, &sandbox_path);

        run_build_streaming(
            &self.concurrent_builds,
            self.blob_engine.clone(),
            self.directory_service.clone(),
            outputs,
            move || async move {
                info!("Starting bwrap build");

                let (stream, finder) = Bwrap::initialize(spec)?.run()?;
                Ok((stream, finder))
            },
        )
    }
}
