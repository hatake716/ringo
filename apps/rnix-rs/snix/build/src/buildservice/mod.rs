use auto_impl::auto_impl;
use futures::stream::BoxStream;

pub mod build_request;
pub use crate::buildservice::build_request::*;
mod dummy;
mod from_addr;
mod grpc;

#[cfg(all(target_os = "linux", feature = "fuse"))]
mod oci;

#[cfg(all(target_os = "linux", feature = "fuse"))]
mod bwrap;

#[cfg(target_os = "linux")]
pub mod local_bwrap;

#[cfg(target_os = "linux")]
pub(crate) fn resolve_sandbox_shell() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("SNIX_BUILD_SANDBOX_SHELL") {
        return std::path::PathBuf::from(p);
    }
    if let Some(p) = option_env!("SNIX_BUILD_SANDBOX_SHELL") {
        return std::path::PathBuf::from(p);
    }
    for candidate in ["/bin/busybox", "/usr/bin/busybox", "/bin/sh"] {
        if std::path::Path::new(candidate).exists() {
            return std::path::PathBuf::from(candidate);
        }
    }
    std::path::PathBuf::from("/bin/sh")
}

pub mod streaming;

pub use dummy::DummyBuildService;
pub use from_addr::from_addr;
#[cfg(target_os = "linux")]
pub use local_bwrap::{LocalBwrapBuildService, LocalBwrapConfig};

pub enum BuildUpdate {
    ProducedOutput {
        /// The contents of this output
        node: snix_castore::Node,

        /// Specifies which output is being sent, indexing into [BuildRequest::outputs].
        idx: u64,

        /// Indexes into the found [Output::refscan_needles] in this output.
        refscan_needles: std::collections::BTreeSet<u64>,
    },

    /// A locally built output left directly on disk inside the sandbox scratch directory
    /// so the caller can refscan, NAR-hash, and `rename()` it into the local store without
    /// buffering into `BlobEngine`.
    ProducedLocalOutput {
        /// Host path of the produced output inside the sandbox scratch directory.
        host_path: std::path::PathBuf,

        /// Specifies which output is being sent, indexing into [BuildRequest::outputs].
        idx: u64,

        /// Keeps the temporary sandbox directory alive until the caller finishes consuming `host_path`.
        _sandbox_guard: std::sync::Arc<dyn std::any::Any + Send + Sync>,
    },

    // The build produced output on stdout.
    ProducedStdout(Vec<u8>),

    // The build produced output on stderr.
    ProducedStderr(Vec<u8>),

    // The build failed.
    BuildFailure(BuildFailure),
}

impl From<BuildFailure> for BuildUpdate {
    fn from(value: BuildFailure) -> Self {
        Self::BuildFailure(value)
    }
}

#[derive(thiserror::Error, Debug)]
pub enum BuildFailure {
    #[error("builder failed with exit code {exit_code}")]
    NonzeroExitCode { exit_code: i32 },
    #[error("build timed out after {timeout_secs} seconds")]
    TimedOut { timeout_secs: u64 },
    #[error("not all outputs produced, missing: {}", .output)]
    MissingOutput { output: String },
    #[error("other error: {}", .message)]
    Other { message: String },
}

impl From<std::io::Error> for BuildFailure {
    fn from(err: std::io::Error) -> Self {
        Self::Other {
            message: err.to_string(),
        }
    }
}

impl From<anyhow::Error> for BuildFailure {
    fn from(err: anyhow::Error) -> Self {
        Self::Other {
            message: err.to_string(),
        }
    }
}

impl From<tonic::Status> for BuildFailure {
    fn from(value: tonic::Status) -> Self {
        Self::Other {
            message: format!("Tonic status: {value}"),
        }
    }
}

impl From<tokio::sync::AcquireError> for BuildFailure {
    fn from(err: tokio::sync::AcquireError) -> Self {
        Self::Other {
            message: format!("failed to acquire semaphore: {err}"),
        }
    }
}

impl<E: std::fmt::Display> From<snix_castore::import::IngestionError<E>> for BuildFailure {
    fn from(err: snix_castore::import::IngestionError<E>) -> Self {
        Self::Other {
            message: format!("Unable to ingest output: {err}"),
        }
    }
}

#[auto_impl(&, &mut, Arc, Box)]
pub trait BuildService: Send + Sync {
    // TODO: document
    fn do_build(&self, request: BuildRequest) -> BoxStream<'_, BuildUpdate>;

    /// Return the local store directory mounted directly by this build service (if any).
    fn local_store_dir(&self) -> Option<std::path::PathBuf> {
        None
    }
}
