use snix_castore::{
    blob_engine::BlobEngine, directoryservice::DirectoryService, import::fs::ingest_path,
};
use tracing::instrument;

use nix_compat::{
    nixhash::{CAHash, NixHash},
    store_path,
};

use crate::{
    nar::{DiskExtraHash, NarCalculationService, scan_and_hash_path},
    path_info::{DiskTransferMode, PathMetadata},
    pathinfoservice::{PathInfo, PathInfoService},
    proto::nar_info,
};

impl From<CAHash> for nar_info::Ca {
    fn from(value: CAHash) -> Self {
        let hash_type: nar_info::ca::Hash = (&value).into();
        let digest: bytes::Bytes = value.hash().to_string().into();
        nar_info::Ca {
            r#type: hash_type.into(),
            digest,
        }
    }
}

/// Ingest the contents at the given path `path` into castore, and registers the
/// resulting root node in the passed PathInfoService, using the "NAR sha256
/// digest" and the passed name for output path calculation.
///
/// This inserts the PathInfo into the PathInfoService and returns it back to the caller.
#[instrument(skip_all, fields(name=%name.as_ref(), path=?path.as_ref()), err)]
pub async fn import_path_as_nar_ca<BE, DS, PS, NS, P>(
    path: P,
    name: impl AsRef<store_path::StorePathName>,
    blob_engine: BE,
    directory_service: DS,
    path_info_service: PS,
    nar_calculation_service: NS,
) -> Result<PathInfo, std::io::Error>
where
    P: AsRef<std::path::Path>,
    BE: BlobEngine + Clone,
    DS: DirectoryService,
    PS: AsRef<dyn PathInfoService>,
    NS: NarCalculationService,
{
    // Ingest the contents at the given path `path` into castore.
    let root_node = ingest_path::<_, _, _, &[u8]>(blob_engine, directory_service, path, None)
        .await
        .map_err(std::io::Error::other)?;

    // Ask for the NAR size and sha256
    let (nar_size, nar_sha256) = nar_calculation_service
        .calculate_nar(&root_node)
        .await
        .map_err(std::io::Error::other)?;

    let hash = NixHash::Sha256(nar_sha256);

    // Calculate the output path.
    let output_path = store_path::build_ca_path(name.as_ref(), true, &hash, [], false);

    // Insert a PathInfo. On success, return it back to the caller.
    path_info_service
        .as_ref()
        .put(PathInfo {
            store_path: output_path.to_owned(),
            node: root_node,
            // There's no reference scanning on imported paths
            references: vec![],
            nar_size,
            nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: Some(CAHash::Nar(hash)),
        })
        .await
        .map_err(std::io::Error::other)
}

/// Zero-RAM variant of [`import_path_as_nar_ca`] that streams `path` on disk to calculate its NAR
/// hash and registers it via [`PathInfoService::put_from_disk`] when a local store is available.
#[instrument(skip_all, fields(name=%name.as_ref(), path=?path.as_ref()), err)]
pub async fn import_path_as_nar_ca_metadata<BE, DS, PS, NS, P>(
    path: P,
    name: impl AsRef<store_path::StorePathName>,
    blob_engine: BE,
    directory_service: DS,
    path_info_service: PS,
    nar_calculation_service: NS,
) -> Result<PathMetadata, std::io::Error>
where
    P: AsRef<std::path::Path>,
    BE: BlobEngine + Clone,
    DS: DirectoryService,
    PS: AsRef<dyn PathInfoService>,
    NS: NarCalculationService,
{
    let path_ref = path.as_ref();
    let pis = path_info_service.as_ref();
    if pis.local_store_dir().is_some() {
        let scan = scan_and_hash_path(path_ref.to_path_buf(), vec![], DiskExtraHash::None).await?;
        let hash = NixHash::Sha256(scan.nar_sha256);
        let output_path = store_path::build_ca_path(name.as_ref(), true, &hash, [], false).to_owned();
        let meta = PathMetadata {
            store_path: output_path.clone(),
            references: vec![],
            nar_size: scan.nar_size,
            nar_sha256: scan.nar_sha256,
            signatures: vec![],
            deriver: None,
            ca: Some(CAHash::Nar(hash)),
        };

        if pis.has(*output_path.digest()).await.map_err(std::io::Error::other)? {
            return Ok(meta);
        }

        if let Some(registered) = pis
            .put_from_disk(meta, path_ref.to_path_buf(), DiskTransferMode::Copy)
            .await
            .map_err(std::io::Error::other)?
        {
            return Ok(registered);
        }
    }

    Ok(import_path_as_nar_ca(
        path_ref,
        name,
        blob_engine,
        directory_service,
        path_info_service,
        nar_calculation_service,
    )
    .await?
    .into_metadata())
}
