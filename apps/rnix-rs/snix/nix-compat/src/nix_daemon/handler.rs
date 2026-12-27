use std::{future::Future, ops::DerefMut, sync::Arc};

use bytes::Bytes;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf, copy_buf, split},
    sync::Mutex,
};
use tracing::debug;

use super::{
    NixDaemonIO,
    framing::{NixFramedReader, StderrReadFramedReader},
    types::{QueryValidPaths, ValidPathInfo},
    worker_protocol::{ClientSettings, Operation, STDERR_LAST, Trust, server_handshake_client},
};

use crate::{
    nix_daemon::types::{BasicDerivation, BuildPaths},
    store_path::StorePath,
    wire::{
        ProtocolVersion,
        de::{NixRead, NixReader},
        ser::{NixSerialize, NixWrite, NixWriter, NixWriterBuilder},
    },
};

use crate::{nix_daemon::types::NixError, worker_protocol::STDERR_ERROR};

/// Maximum wire string/bytes length accepted on a Nix daemon connection (64 MiB).
///
/// `NixReader` allocates its buffer lazily on demand, so raising the limit above the
/// 8 KiB default incurs zero baseline memory overhead while supporting large `.drv`
/// texts and `builtins.toFile` payloads.
pub const DAEMON_MAX_WIRE_BUF_SIZE: usize = 64 * 1024 * 1024;

/// Handles a single connection with a nix client.
///
/// As part of its [`initialization`] it performs the handshake with the client
/// and determines the [ProtocolVersion] and [ClientSettings] to use for the remainder of the session.
///
/// Once initialized, [NixDaemon::handle_client] needs to be called to handle
/// the rest of the session, it delegates all operation handling to an instance
/// of [NixDaemonIO].
///
/// [`initialization`]: NixDaemon::initialize
#[allow(dead_code)]
pub struct NixDaemon<IO, R, W> {
    io: Arc<IO>,
    protocol_version: ProtocolVersion,
    client_settings: ClientSettings,
    reader: NixReader<R>,
    writer: Arc<Mutex<NixWriter<W>>>,
}

impl<IO, R, W> NixDaemon<IO, R, W>
where
    IO: NixDaemonIO + Sync + Send,
{
    pub fn new(
        io: Arc<IO>,
        protocol_version: ProtocolVersion,
        client_settings: ClientSettings,
        reader: NixReader<R>,
        writer: NixWriter<W>,
    ) -> Self {
        Self {
            io,
            protocol_version,
            client_settings,
            reader,
            writer: Arc::new(Mutex::new(writer)),
        }
    }
}

impl<IO, RW> NixDaemon<IO, ReadHalf<RW>, WriteHalf<RW>>
where
    RW: AsyncReadExt + AsyncWriteExt + Send + Unpin + 'static,
    IO: NixDaemonIO + Sync + Send,
{
    /// Async constructor for NixDaemon.
    ///
    /// Performs the initial handshake with the client and retrieves the client's preferred
    /// settings.
    ///
    /// The resulting daemon can handle the client session by calling [NixDaemon::handle_client].
    pub async fn initialize(io: Arc<IO>, mut connection: RW) -> Result<Self, std::io::Error>
    where
        RW: AsyncReadExt + AsyncWriteExt + Send + Unpin,
    {
        let protocol_version =
            server_handshake_client(&mut connection, "2.28.0-rnix", Trust::Trusted).await?;

        connection.write_u64_le(STDERR_LAST).await?;
        let (reader, writer) = split(connection);
        let mut reader = NixReader::builder()
            .set_version(protocol_version)
            .set_max_buf_size(DAEMON_MAX_WIRE_BUF_SIZE)
            .build(reader);
        let mut writer = NixWriterBuilder::default()
            .set_version(protocol_version)
            .build(writer);

        // The first op is always SetOptions
        let operation: Operation = reader.read_value().await?;
        if operation != Operation::SetOptions {
            return Err(std::io::Error::other(
                "Expected SetOptions operation, but got {operation}",
            ));
        }
        let client_settings: ClientSettings = reader.read_value().await?;
        writer.write_number(STDERR_LAST).await?;
        writer.flush().await?;

        Ok(Self::new(
            io,
            protocol_version,
            client_settings,
            reader,
            writer,
        ))
    }

    /// Main client connection loop, reads client's requests and responds to them accordingly.
    pub async fn handle_client(&mut self) -> Result<(), std::io::Error> {
        let io = self.io.clone();
        loop {
            let op_code = self.reader.read_number().await?;
            let op = TryInto::<Operation>::try_into(op_code);
            debug!(?op, "Received operation");
            match op {
                // Note: please keep operations sorted in ascending order of their numerical op number.
                Ok(operation) => match operation {
                    Operation::IsValidPath => {
                        let path: StorePath = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.is_valid_path(&path)).await?
                    }
                    Operation::HasSubstitutes => {
                        let path: StorePath = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.has_substitutes(&path)).await?
                    }
                    Operation::QueryPathHash => {
                        let path: StorePath = self.reader.read_value().await?;
                        Self::handle(&self.writer, async {
                            let info = io
                                .query_path_info(&path)
                                .await?
                                .ok_or_else(|| std::io::Error::other(format!("path '{path}' is not valid")))?;
                            Ok(format!(
                                "sha256:{}",
                                crate::nixbase32::encode(&*info.nar_hash)
                            ))
                        })
                        .await?
                    }
                    Operation::QueryReferences => {
                        let path: StorePath = self.reader.read_value().await?;
                        Self::handle(&self.writer, async {
                            let info = io
                                .query_path_info(&path)
                                .await?
                                .ok_or_else(|| std::io::Error::other(format!("path '{path}' is not valid")))?;
                            Ok(info.references)
                        })
                        .await?
                    }
                    Operation::QueryReferrers => {
                        let path: StorePath = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.query_referrers(&path)).await?
                    }
                    Operation::AddToStore => {
                        let name: String = self.reader.read_value().await?;
                        let cam_str: String = self.reader.read_value().await?;
                        let refs: Vec<StorePath> = self.reader.read_value().await?;
                        let repair: bool = self.reader.read_value().await?;
                        let mut framed = NixFramedReader::new(&mut self.reader);
                        Self::handle(
                            &self.writer,
                            self.io.add_to_store(&name, &cam_str, refs, repair, &mut framed),
                        )
                        .await?;
                        if !framed.is_eof_unpin().await? {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "AddToStore payload was not fully consumed",
                            ));
                        }
                    }
                    Operation::AddTextToStore => {
                        let suffix: String = self.reader.read_value().await?;
                        let text: Bytes = self.reader.read_value().await?;
                        let refs: Vec<StorePath> = self.reader.read_value().await?;
                        Self::handle(
                            &self.writer,
                            io.add_text_to_store(&suffix, &text, refs, false),
                        )
                        .await?
                    }
                    Operation::BuildPaths => {
                        let args: BuildPaths = self.reader.read_value().await?;
                        Self::handle(&self.writer, async {
                            self.io.build_paths(args.paths, args.mode).await?;
                            Ok(1u64)
                        })
                        .await?
                    }
                    Operation::EnsurePath => {
                        let store_path = self.reader.read_value().await?;
                        Self::handle(&self.writer, async {
                            self.io.ensure_path(&store_path).await?;
                            Ok(1u64)
                        })
                        .await?
                    }
                    Operation::AddTempRoot => {
                        let store_path = self.reader.read_value().await?;
                        Self::handle(&self.writer, async {
                            self.io.add_temp_root(&store_path).await?;
                            Ok(1u64)
                        })
                        .await?
                    }
                    Operation::AddIndirectRoot => {
                        let store_path: String = self.reader.read_value().await?;
                        Self::handle(&self.writer, async {
                            self.io.add_indirect_root(&store_path).await?;
                            Ok(1u64)
                        })
                        .await?
                    }
                    Operation::SyncWithGC => {
                        Self::handle(&self.writer, io.sync_with_gc()).await?;
                    }
                    Operation::FindRoots => {
                        Self::handle(&self.writer, io.find_roots()).await?;
                    }
                    Operation::QueryDeriver => {
                        let path: StorePath = self.reader.read_value().await?;
                        Self::handle(&self.writer, async {
                            let deriver = io.query_path_info(&path).await?.and_then(|i| i.deriver);
                            Ok(deriver
                                .map(|d| d.to_absolute_path())
                                .unwrap_or_default())
                        })
                        .await?
                    }
                    Operation::SetOptions => {
                        self.client_settings = self.reader.read_value().await?;
                        Self::handle(&self.writer, async { Ok(()) }).await?
                    }
                    Operation::CollectGarbage => {
                        let req: super::types::CollectGarbageRequest =
                            self.reader.read_value().await?;
                        Self::handle(&self.writer, io.collect_garbage(req)).await?
                    }
                    Operation::QueryDerivationOutputs => {
                        let drv_path: StorePath = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.query_derivation_outputs(&drv_path)).await?
                    }
                    Operation::QueryAllValidPaths => {
                        Self::handle(&self.writer, io.query_all_valid_paths()).await?
                    }
                    Operation::QueryFailedPaths => {
                        Self::handle(&self.writer, io.query_failed_paths()).await?
                    }
                    Operation::ClearFailedPaths => {
                        let paths: Vec<StorePath> = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.clear_failed_paths(paths)).await?
                    }
                    Operation::QueryPathInfo => {
                        let path: StorePath = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.query_path_info(&path)).await?
                    }
                    Operation::QueryDerivationOutputNames => {
                        let drv_path: StorePath = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.query_derivation_output_names(&drv_path))
                            .await?
                    }
                    Operation::QueryPathFromHashPart => {
                        let hash_str: String = self.reader.read_value().await?;
                        let digest: [u8; 20] = if hash_str.len() == 32 {
                            crate::nixbase32::decode_fixed::<20>(hash_str.as_bytes()).map_err(
                                |e| {
                                    std::io::Error::new(
                                        std::io::ErrorKind::InvalidData,
                                        format!("invalid hash part '{hash_str}': {e}"),
                                    )
                                },
                            )?
                        } else if hash_str.len() == 20 {
                            hash_str.as_bytes().try_into().map_err(|_| {
                                std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "invalid hash part",
                                )
                            })?
                        } else {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                format!(
                                    "invalid hash part length {}: expected 32 nixbase32 chars",
                                    hash_str.len()
                                ),
                            ));
                        };
                        Self::handle(&self.writer, async {
                            let sp = io.query_path_from_hash_part(&digest).await?;
                            Ok(sp.map(|p| p.to_absolute_path()).unwrap_or_default())
                        })
                        .await?
                    }
                    Operation::QuerySubstitutablePathInfos => {
                        let paths: std::collections::BTreeMap<StorePath, Option<String>> =
                            if self.protocol_version.minor() >= 22 {
                                let raw: std::collections::BTreeMap<StorePath, String> =
                                    self.reader.read_value().await?;
                                raw.into_iter()
                                    .map(|(k, v)| (k, if v.is_empty() { None } else { Some(v) }))
                                    .collect()
                            } else {
                                let v: Vec<StorePath> = self.reader.read_value().await?;
                                v.into_iter().map(|p| (p, None)).collect()
                            };
                        Self::handle(&self.writer, io.query_substitutable_path_infos(paths)).await?
                    }
                    Operation::QueryValidPaths => {
                        let query: QueryValidPaths = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.query_valid_paths(&query)).await?
                    }
                    Operation::QuerySubstitutablePaths => {
                        let paths: Vec<StorePath> = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.query_substitutable_paths(paths)).await?
                    }
                    Operation::QueryValidDerivers => {
                        let path: StorePath = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.query_valid_derivers(&path)).await?
                    }
                    Operation::OptimiseStore => {
                        Self::handle(&self.writer, async {
                            io.optimise_store().await?;
                            Ok(1u64)
                        })
                        .await?
                    }
                    Operation::VerifyStore => {
                        let check_contents: bool = self.reader.read_value().await?;
                        let repair: bool = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.verify_store(check_contents, repair)).await?
                    }
                    Operation::BuildDerivation => {
                        let drv_path = self.reader.read_value().await?;
                        let basic_derivation: BasicDerivation = self.reader.read_value().await?;
                        let derivation =
                            basic_derivation.try_into().map_err(std::io::Error::other)?;
                        let mode = self.reader.read_value().await?;
                        Self::handle(
                            &self.writer,
                            self.io.build_derivation(drv_path, derivation, mode),
                        )
                        .await?
                    }
                    Operation::AddSignatures => {
                        let path: StorePath = self.reader.read_value().await?;
                        let sigs: Vec<String> = self.reader.read_value().await?;
                        Self::handle(&self.writer, async {
                            io.add_signatures(&path, sigs).await?;
                            Ok(1u64)
                        })
                        .await?
                    }
                    Operation::NarFromPath => {
                        let store_path = self.reader.read_value().await?;
                        let result = self.io.nar_from_path(&store_path).await;
                        let mut writer = self.writer.lock().await;

                        match result {
                            Ok(mut reader) => {
                                // the protocol requires that we first indicate that we are done sending logs
                                // by sending STDERR_LAST and then the response.
                                writer.write_number(STDERR_LAST).await?;
                                copy_buf(&mut reader, &mut *writer).await?;
                                writer.flush().await?;
                            }
                            Err(err) => {
                                debug!(%err, "IO error");
                                writer.write_number(STDERR_ERROR).await?;
                                writer.write_value(&NixError::new(format!("{err}"))).await?;
                                writer.flush().await?;
                            }
                        }
                    }
                    Operation::AddToStoreNar => {
                        let info = self.reader.read_value::<ValidPathInfo>().await?;
                        let repair = self.reader.read_value::<bool>().await?;
                        let dont_check_sigs = self.reader.read_value::<bool>().await?;

                        let minor_version = self.protocol_version.minor();
                        match minor_version {
                            ..21 => {
                                Self::handle(
                                    &self.writer,
                                    self.io.add_to_store_nar(
                                        info,
                                        &mut self.reader,
                                        repair,
                                        dont_check_sigs,
                                    ),
                                )
                                .await?
                            }
                            21..23 => {
                                Self::handle(&self.writer, async {
                                    let mut writer = self.writer.lock().await;
                                    let mut reader = StderrReadFramedReader::new(
                                        &mut self.reader,
                                        writer.deref_mut(),
                                    );
                                    self.io
                                        .add_to_store_nar(
                                            info,
                                            &mut reader,
                                            repair,
                                            dont_check_sigs,
                                        )
                                        .await
                                })
                                .await?
                            }
                            23.. => {
                                let mut framed = NixFramedReader::new(&mut self.reader);

                                Self::handle(&self.writer, async {
                                    self.io
                                        .add_to_store_nar(
                                            info,
                                            &mut framed,
                                            repair,
                                            dont_check_sigs,
                                        )
                                        .await
                                })
                                .await?;

                                // framing desynchronisation
                                // this MUST kill the connection
                                if !framed.is_eof_unpin().await? {
                                    return Err(std::io::Error::new(
                                        std::io::ErrorKind::InvalidData,
                                        "payload was not fully consumed",
                                    ));
                                }
                            }
                        }
                    }
                    Operation::QueryMissing => {
                        let derived_paths = self.reader.read_value().await?;
                        Self::handle(&self.writer, self.io.query_missing(derived_paths)).await?
                    }
                    Operation::QueryDerivationOutputMap => {
                        let store_path = self.reader.read_value().await?;
                        Self::handle(
                            &self.writer,
                            self.io.query_derivation_output_map(&store_path),
                        )
                        .await?
                    }
                    Operation::RegisterDrvOutput => {
                        let json_str: String = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.register_drv_output(&json_str)).await?
                    }
                    Operation::QueryRealisation => {
                        let drv_output: String = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.query_realisation(&drv_output)).await?
                    }
                    Operation::AddMultipleToStore => {
                        let repair = self.reader.read_value::<bool>().await?;
                        let dont_check_sigs = self.reader.read_value::<bool>().await?;

                        let builder = NixReader::builder()
                            .set_version(self.reader.version())
                            .set_max_buf_size(DAEMON_MAX_WIRE_BUF_SIZE);
                        let mut framed = NixFramedReader::new(&mut self.reader);
                        Self::handle(&self.writer, async {
                            let mut source = builder.build(&mut framed);
                            let count = source.read_number().await?;
                            for _ in 0..count {
                                let info = source.read_value::<ValidPathInfo>().await?;
                                self.io
                                    .add_to_store_nar(info, &mut source, repair, dont_check_sigs)
                                    .await?;
                            }
                            Ok(())
                        })
                        .await?;

                        // framing desynchronisation
                        // this MUST kill the connection
                        if !framed.is_eof_unpin().await? {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "payload was not fully consumed",
                            ));
                        }
                    }
                    Operation::AddBuildLog => {
                        let drv_path: StorePath = self.reader.read_value().await?;
                        let mut framed = NixFramedReader::new(&mut self.reader);
                        let mut log_bytes = Vec::new();
                        framed.read_to_end(&mut log_bytes).await?;
                        Self::handle(&self.writer, async {
                            io.add_build_log(&drv_path, log_bytes).await?;
                            Ok(1u64)
                        })
                        .await?
                    }
                    Operation::BuildPathsWithResults => {
                        let args: BuildPaths = self.reader.read_value().await?;
                        Self::handle(
                            &self.writer,
                            self.io.build_paths_with_results(args.paths, args.mode),
                        )
                        .await?
                    }
                    Operation::AddPermRoot => {
                        let path: StorePath = self.reader.read_value().await?;
                        let gc_root: String = self.reader.read_value().await?;
                        Self::handle(&self.writer, io.add_perm_root(&path, &gc_root)).await?
                    }
                    _ => {
                        return Err(std::io::Error::other(format!(
                            "Operation {operation:?} is not implemented"
                        )));
                    }
                },
                _ => {
                    return Err(std::io::Error::other(format!(
                        "Unknown operation code received: {op_code}"
                    )));
                }
            }
        }
    }

    /// Handles the operation and sends the response or error to the client.
    ///
    /// As per nix daemon protocol, after sending the request, the client expects zero or more
    /// log lines/activities followed by either
    /// * STDERR_LAST and the response bytes
    /// * STDERR_ERROR and the error
    ///
    /// This is a helper method, awaiting on the passed in future and then
    /// handling log lines/activities as described above.
    fn handle<'a, T, F>(
        writer: &'a Arc<Mutex<NixWriter<WriteHalf<RW>>>>,
        future: F,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), std::io::Error>> + Send + 'a>>
    where
        T: NixSerialize + Send + 'a,
        F: Future<Output = std::io::Result<T>> + Send + 'a,
    {
        Box::pin(async move {
            let result = future.await;
            let mut writer = writer.lock().await;

            match result {
                Ok(r) => {
                    // the protocol requires that we first indicate that we are done sending logs
                    // by sending STDERR_LAST and then the response.
                    writer.write_number(STDERR_LAST).await?;
                    writer.write_value(&r).await?;
                    writer.flush().await
                }
                Err(e) => {
                    debug!(err = ?e, "IO error");
                    writer.write_number(STDERR_ERROR).await?;
                    writer.write_value(&NixError::new(format!("{e:?}"))).await?;
                    writer.flush().await
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::ErrorKind, sync::Arc};

    use mockall::predicate;
    use tokio::io::AsyncWriteExt;

    use crate::{
        nix_daemon::MockNixDaemonIO,
        wire::ProtocolVersion,
        worker_protocol::{ClientSettings, WORKER_MAGIC_1, WORKER_MAGIC_2},
    };

    #[tokio::test]
    async fn test_daemon_initialization() {
        let mut builder = tokio_test::io::Builder::new();
        let test_conn = builder
            .read(&WORKER_MAGIC_1.to_le_bytes())
            .write(&WORKER_MAGIC_2.to_le_bytes())
            // Our version is 1.37
            .write(&[37, 1, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])
            // The client's versin is 1.35
            .read(&[35, 1, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])
            // cpu affinity
            .read(&[0; 8])
            // reservespace
            .read(&[0; 8])
            // version (size = 11)
            .write(&[0x0b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])
            // version (data == "2.28.0-rnix" + 5 bytes padding)
            .write(b"2.28.0-rnix\0\0\0\0\0")
            // Trusted (1 == client trusted)
            .write(&[1, 0, 0, 0, 0, 0, 0, 0])
            // STDERR_LAST
            .write(&[115, 116, 108, 97, 0, 0, 0, 0]);

        let mut bytes = Vec::new();
        let mut writer = NixWriter::new(&mut bytes);
        writer
            .write_value(&ClientSettings::default())
            .await
            .unwrap();
        writer.flush().await.unwrap();

        let test_conn = test_conn
            // SetOptions op
            .read(&[19, 0, 0, 0, 0, 0, 0, 0])
            .read(&bytes)
            // STDERR_LAST
            .write(&[115, 116, 108, 97, 0, 0, 0, 0])
            .build();

        let mock = MockNixDaemonIO::new();
        let daemon = NixDaemon::initialize(Arc::new(mock), test_conn)
            .await
            .unwrap();
        assert_eq!(daemon.client_settings, ClientSettings::default());
        assert_eq!(daemon.protocol_version, ProtocolVersion::from_parts(1, 35));
    }

    async fn serialize<T>(req: &T, protocol_version: ProtocolVersion) -> Vec<u8>
    where
        T: NixSerialize + Send,
    {
        let mut result: Vec<u8> = Vec::new();
        let mut w = NixWriter::builder()
            .set_version(protocol_version)
            .build(&mut result);
        w.write_value(req).await.unwrap();
        w.flush().await.unwrap();
        result
    }

    async fn respond<T>(
        resp: &Result<T, std::io::Error>,
        protocol_version: ProtocolVersion,
    ) -> Vec<u8>
    where
        T: NixSerialize + Send,
    {
        let mut result: Vec<u8> = Vec::new();
        let mut w = NixWriter::builder()
            .set_version(protocol_version)
            .build(&mut result);
        match resp {
            Ok(value) => {
                w.write_value(&STDERR_LAST).await.unwrap();
                w.write_value(value).await.unwrap();
            }
            Err(e) => {
                w.write_value(&STDERR_ERROR).await.unwrap();
                w.write_value(&NixError::new(format!("{e:?}")))
                    .await
                    .unwrap();
            }
        }
        w.flush().await.unwrap();
        result
    }

    #[tokio::test]
    async fn test_handle_is_valid_path_ok() {
        let version = ProtocolVersion::from_parts(1, 37);
        let (io, mut handle) = tokio_test::io::Builder::new().build_with_handle();
        let mut mock = MockNixDaemonIO::new();
        let (reader, writer) = split(io);
        let path = StorePath::from_absolute_path(
            "/nix/store/33l4p0pn0mybmqzaxfkpppyh7vx1c74p-hello-2.12.1".as_bytes(),
        )
        .unwrap();
        mock.expect_is_valid_path()
            .with(predicate::eq(path.clone()))
            .times(1)
            .returning(|_| Box::pin(async { Ok(true) }));

        handle.read(&Into::<u64>::into(Operation::IsValidPath).to_le_bytes());
        handle.read(&serialize(&path, version).await);
        handle.write(&respond(&Ok(true), version).await);
        drop(handle);

        let mut daemon = NixDaemon::new(
            Arc::new(mock),
            version,
            ClientSettings::default(),
            NixReader::new(reader),
            NixWriter::new(writer),
        );
        assert_eq!(
            ErrorKind::UnexpectedEof,
            daemon
                .handle_client()
                .await
                .expect_err("Expecting eof")
                .kind()
        );
    }

    #[tokio::test]
    async fn test_handle_is_valid_path_err() {
        let version = ProtocolVersion::from_parts(1, 37);
        let (io, mut handle) = tokio_test::io::Builder::new().build_with_handle();
        let mut mock = MockNixDaemonIO::new();
        let (reader, writer) = split(io);
        let path: StorePath = StorePath::from_absolute_path(
            "/nix/store/33l4p0pn0mybmqzaxfkpppyh7vx1c74p-hello-2.12.1".as_bytes(),
        )
        .unwrap();
        mock.expect_is_valid_path()
            .with(predicate::eq(path.clone()))
            .times(1)
            .returning(|_| Box::pin(async { Err(std::io::Error::other("hello")) }));

        handle.read(&Into::<u64>::into(Operation::IsValidPath).to_le_bytes());
        handle.read(&serialize(&path, version).await);
        handle.write(&respond::<bool>(&Err(std::io::Error::other("hello")), version).await);
        drop(handle);

        let mut daemon = NixDaemon::new(
            Arc::new(mock),
            version,
            ClientSettings::default(),
            NixReader::new(reader),
            NixWriter::new(writer),
        );
        assert_eq!(
            ErrorKind::UnexpectedEof,
            daemon
                .handle_client()
                .await
                .expect_err("Expecting eof")
                .kind()
        );
    }
}
