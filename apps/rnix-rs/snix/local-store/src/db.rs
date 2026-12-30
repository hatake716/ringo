//! Exact C++ Nix SQLite store database (`/nix/var/nix/db/db.sqlite`, schema version 10).
//!
//! Tables match `NixOS/nix/src/libstore/schema.sql` 1:1 so stores created or mutated by RNIX
//! and C++ Nix / NixOS are fully interoperable.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use nix_compat::narinfo::Signature;
use nix_compat::nixbase32;
use nix_compat::nixhash::CAHash;
use nix_compat::store_path::StorePath;
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

pub const NIX_DB_SCHEMA_VERSION: u32 = 10;

const SCHEMA_SQL: &str = r#"
create table if not exists ValidPaths (
    id               integer primary key autoincrement not null,
    path             text unique not null,
    hash             text not null,
    registrationTime integer not null,
    deriver          text,
    narSize          integer,
    ultimate         integer,
    sigs             text,
    ca               text
);

create table if not exists Refs (
    referrer  integer not null,
    reference integer not null,
    primary key (referrer, reference),
    foreign key (referrer) references ValidPaths(id) on delete cascade,
    foreign key (reference) references ValidPaths(id) on delete restrict
);

create index if not exists IndexReferrer on Refs(referrer);
create index if not exists IndexReference on Refs(reference);

create table if not exists DerivationOutputs (
    drv  integer not null,
    id   text not null,
    path text not null,
    primary key (drv, id),
    foreign key (drv) references ValidPaths(id) on delete cascade
);

create index if not exists IndexDerivationOutputs on DerivationOutputs(path);

create table if not exists Realisations (
    id integer primary key autoincrement not null,
    drvPath text not null,
    outputName text not null,
    outputPath integer not null,
    signatures text,
    foreign key (outputPath) references ValidPaths(id) on delete cascade
);

create index if not exists IndexRealisations on Realisations(drvPath, outputName);
"#;

/// Row metadata for a registered valid path in `db.sqlite`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbPathRecord {
    pub store_path: StorePath,
    pub nar_sha256: [u8; 32],
    pub nar_size: u64,
    pub registration_time: u64,
    pub deriver: Option<StorePath>,
    pub ultimate: bool,
    pub signatures: Vec<Signature<String>>,
    pub ca: Option<CAHash>,
    pub references: Vec<StorePath>,
}

/// Realisation record for CA derivations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbRealisation {
    pub drv_hash_str: String,
    pub output_name: String,
    pub out_path: StorePath,
    pub signatures: Vec<String>,
}

/// Thread-safe handle to the C++ Nix SQLite store database.
pub struct NixDb {
    conn: Mutex<Connection>,
}

impl NixDb {
    /// Open or initialize `<db_dir>/db.sqlite` and `<db_dir>/schema`.
    ///
    /// When `<db_dir>` is read-only (for example when an unprivileged user on NixOS runs
    /// `nix eval` or `nix-store -q`), falls back to read-only SQLite access on an existing
    /// `db.sqlite` (using `?immutable=1` if the directory cannot hold WAL/SHM files) or an
    /// in-memory SQLite database when no store database exists yet (e.g. inside a build sandbox).
    pub fn open(db_dir: &Path) -> io::Result<Self> {
        let db_path = db_dir.join("db.sqlite");
        let schema_file = db_dir.join("schema");

        if std::fs::create_dir_all(db_dir).is_ok()
            && let Ok(conn) = Connection::open(&db_path)
            && conn
                .execute_batch(
                    "PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;",
                )
                .is_ok()
            && conn.execute_batch(SCHEMA_SQL).is_ok()
        {
            if !schema_file.exists() {
                let _ = std::fs::write(&schema_file, format!("{NIX_DB_SCHEMA_VERSION}"));
            }
            return Ok(Self {
                conn: Mutex::new(conn),
            });
        }

        if db_path.exists() {
            let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            if let Ok(conn) = Connection::open_with_flags(&db_path, ro_flags)
                && conn.query_row("SELECT 1 FROM ValidPaths LIMIT 1", [], |_| Ok(())).optional().is_ok()
            {
                return Ok(Self {
                    conn: Mutex::new(conn),
                });
            }
            let uri = format!("file:{}?immutable=1", db_path.display());
            if let Ok(conn) =
                Connection::open_with_flags(&uri, ro_flags | OpenFlags::SQLITE_OPEN_URI)
            {
                return Ok(Self {
                    conn: Mutex::new(conn),
                });
            }
        }

        let conn = Connection::open_in_memory().map_err(sqlite_err)?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(sqlite_err)?;
        conn.execute_batch(SCHEMA_SQL).map_err(sqlite_err)?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Register (or update) a valid store path and its references atomically.
    pub fn register_valid_path(&self, record: &DbPathRecord) -> io::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(sqlite_err)?;
        Self::register_valid_path_in_tx(&tx, record)?;
        tx.commit().map_err(sqlite_err)?;
        Ok(())
    }

    /// Atomically register (or update) many valid store paths and their `Refs` in a two-pass
    /// transaction (Pass 1 upserts all `ValidPaths` rows, Pass 2 links all `Refs`), guaranteeing
    /// foreign-key integrity even across mutually cyclic multi-output references.
    pub fn register_valid_paths_batch(&self, records: &[DbPathRecord]) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(sqlite_err)?;
        let mut inserted: Vec<(&DbPathRecord, i64)> = Vec::with_capacity(records.len());
        let mut path_to_id: HashMap<String, i64> = HashMap::with_capacity(records.len());
        for record in records {
            let path_id = Self::upsert_valid_path_row_in_tx(&tx, record)?;
            path_to_id.insert(record.store_path.to_absolute_path(), path_id);
            inserted.push((record, path_id));
        }
        for (record, path_id) in inserted {
            Self::insert_refs_cached_in_tx(&tx, path_id, &record.references, &mut path_to_id)?;
        }
        tx.commit().map_err(sqlite_err)?;
        Ok(())
    }

    /// Atomically register many `.drv` valid paths, their `Refs`, and their `DerivationOutputs`
    /// in a single two-pass transaction (single `fsync`/WAL commit).
    pub fn register_valid_paths_with_outputs_batch(
        &self,
        items: &[(DbPathRecord, BTreeMap<String, StorePath>)],
    ) -> io::Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(sqlite_err)?;
        let mut inserted: Vec<(&DbPathRecord, &BTreeMap<String, StorePath>, i64)> =
            Vec::with_capacity(items.len());
        let mut path_to_id: HashMap<String, i64> = HashMap::with_capacity(items.len());
        for (record, outputs) in items {
            let path_id = Self::upsert_valid_path_row_in_tx(&tx, record)?;
            path_to_id.insert(record.store_path.to_absolute_path(), path_id);
            inserted.push((record, outputs, path_id));
        }
        let mut out_stmt = tx
            .prepare_cached(
                "INSERT OR REPLACE INTO DerivationOutputs (drv, id, path) VALUES (?1, ?2, ?3)",
            )
            .map_err(sqlite_err)?;
        for (record, outputs, path_id) in inserted {
            Self::insert_refs_cached_in_tx(&tx, path_id, &record.references, &mut path_to_id)?;
            for (out_name, out_path) in outputs {
                out_stmt
                    .execute(params![path_id, out_name, out_path.to_absolute_path()])
                    .map_err(sqlite_err)?;
            }
        }
        drop(out_stmt);
        tx.commit().map_err(sqlite_err)?;
        Ok(())
    }

    /// Register a `.drv` valid path, its references, and its `DerivationOutputs` in a single transaction.
    pub fn register_valid_path_with_outputs(
        &self,
        record: &DbPathRecord,
        outputs: &BTreeMap<String, StorePath>,
    ) -> io::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(sqlite_err)?;
        let path_id = Self::register_valid_path_in_tx(&tx, record)?;
        if !outputs.is_empty() {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT OR REPLACE INTO DerivationOutputs (drv, id, path) VALUES (?1, ?2, ?3)",
                )
                .map_err(sqlite_err)?;
            for (out_name, out_path) in outputs {
                stmt.execute(params![path_id, out_name, out_path.to_absolute_path()])
                    .map_err(sqlite_err)?;
            }
        }
        tx.commit().map_err(sqlite_err)?;
        Ok(())
    }

    fn upsert_valid_path_row_in_tx(
        tx: &rusqlite::Transaction<'_>,
        record: &DbPathRecord,
    ) -> io::Result<i64> {
        let path_str = record.store_path.to_absolute_path();
        let hash_str = format!("sha256:{}", data_encoding::HEXLOWER.encode(&record.nar_sha256));
        let reg_time = if record.registration_time == 0 {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        } else {
            record.registration_time
        };
        let deriver_str = record.deriver.as_ref().map(|d| d.to_absolute_path());
        let sigs_str = if record.signatures.is_empty() {
            None
        } else {
            Some(
                record
                    .signatures
                    .iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        };
        let ca_str = record.ca.as_ref().map(|c| c.to_string());

        let existing_id: Option<i64> = {
            let mut stmt = tx
                .prepare_cached("SELECT id FROM ValidPaths WHERE path = ?1")
                .map_err(sqlite_err)?;
            stmt.query_row(params![&path_str], |row| row.get(0))
                .optional()
                .map_err(sqlite_err)?
        };

        let path_id = if let Some(id) = existing_id {
            {
                let mut stmt = tx
                    .prepare_cached(
                        "UPDATE ValidPaths SET hash = ?1, deriver = ?2, narSize = ?3, ultimate = ?4, sigs = ?5, ca = ?6 WHERE id = ?7",
                    )
                    .map_err(sqlite_err)?;
                stmt.execute(params![
                    &hash_str,
                    &deriver_str,
                    record.nar_size as i64,
                    if record.ultimate { 1i64 } else { 0i64 },
                    &sigs_str,
                    &ca_str,
                    id,
                ])
                .map_err(sqlite_err)?;
            }
            {
                let mut stmt = tx
                    .prepare_cached("DELETE FROM Refs WHERE referrer = ?1")
                    .map_err(sqlite_err)?;
                stmt.execute(params![id]).map_err(sqlite_err)?;
            }
            id
        } else {
            {
                let mut stmt = tx
                    .prepare_cached(
                        "INSERT INTO ValidPaths (path, hash, registrationTime, deriver, narSize, ultimate, sigs, ca) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    )
                    .map_err(sqlite_err)?;
                stmt.execute(params![
                    &path_str,
                    &hash_str,
                    reg_time as i64,
                    &deriver_str,
                    record.nar_size as i64,
                    if record.ultimate { 1i64 } else { 0i64 },
                    &sigs_str,
                    &ca_str,
                ])
                .map_err(sqlite_err)?;
            }
            tx.last_insert_rowid()
        };

        Ok(path_id)
    }

    fn insert_refs_cached_in_tx(
        tx: &rusqlite::Transaction<'_>,
        path_id: i64,
        references: &[StorePath],
        path_to_id: &mut HashMap<String, i64>,
    ) -> io::Result<()> {
        if references.is_empty() {
            return Ok(());
        }
        let mut lookup_ref = tx
            .prepare_cached("SELECT id FROM ValidPaths WHERE path = ?1")
            .map_err(sqlite_err)?;
        let mut insert_ref = tx
            .prepare_cached("INSERT OR IGNORE INTO Refs (referrer, reference) VALUES (?1, ?2)")
            .map_err(sqlite_err)?;
        for r in references {
            let ref_path_str = r.to_absolute_path();
            let ref_id = if let Some(&id) = path_to_id.get(&ref_path_str) {
                Some(id)
            } else {
                let id_opt: Option<i64> = lookup_ref
                    .query_row(params![&ref_path_str], |row| row.get(0))
                    .optional()
                    .map_err(sqlite_err)?;
                if let Some(id) = id_opt {
                    path_to_id.insert(ref_path_str, id);
                }
                id_opt
            };
            if let Some(ref_id) = ref_id {
                insert_ref
                    .execute(params![path_id, ref_id])
                    .map_err(sqlite_err)?;
            }
        }
        Ok(())
    }

    fn insert_refs_in_tx(
        tx: &rusqlite::Transaction<'_>,
        path_id: i64,
        references: &[StorePath],
    ) -> io::Result<()> {
        let mut path_to_id = HashMap::new();
        Self::insert_refs_cached_in_tx(tx, path_id, references, &mut path_to_id)
    }

    fn register_valid_path_in_tx(
        tx: &rusqlite::Transaction<'_>,
        record: &DbPathRecord,
    ) -> io::Result<i64> {
        let path_id = Self::upsert_valid_path_row_in_tx(tx, record)?;
        Self::insert_refs_in_tx(tx, path_id, &record.references)?;
        Ok(path_id)
    }

    /// Record output mappings for a `.drv` store path in `DerivationOutputs`.
    pub fn register_derivation_outputs(
        &self,
        drv_path: &StorePath,
        outputs: &BTreeMap<String, StorePath>,
    ) -> io::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(sqlite_err)?;
        let drv_str = drv_path.to_absolute_path();
        let Some(drv_id): Option<i64> = tx
            .query_row(
                "SELECT id FROM ValidPaths WHERE path = ?1",
                params![&drv_str],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_err)?
        else {
            return Ok(());
        };
        for (out_name, out_path) in outputs {
            tx.execute(
                "INSERT OR REPLACE INTO DerivationOutputs (drv, id, path) VALUES (?1, ?2, ?3)",
                params![drv_id, out_name, out_path.to_absolute_path()],
            )
            .map_err(sqlite_err)?;
        }
        tx.commit().map_err(sqlite_err)?;
        Ok(())
    }

    /// Query output mappings (`outputName -> StorePath`) for a `.drv` store path from `DerivationOutputs`.
    pub fn query_derivation_output_map(
        &self,
        drv_path: &StorePath,
    ) -> io::Result<BTreeMap<String, StorePath>> {
        let conn = self.conn.lock();
        let drv_str = drv_path.to_absolute_path();
        let mut stmt = conn
            .prepare(
                "SELECT d.id, d.path FROM DerivationOutputs d JOIN ValidPaths vp ON vp.id = d.drv WHERE vp.path = ?1 ORDER BY d.id",
            )
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map(params![&drv_str], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(sqlite_err)?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (id, path_s) = row.map_err(sqlite_err)?;
            if let Ok(sp) = StorePath::from_absolute_path(path_s.as_bytes()) {
                out.insert(id, sp);
            }
        }
        Ok(out)
    }

    /// Return the ASCII range `[lower, upper)` matching `<storeDir>/<hash32>-*` for B-Tree seek.
    fn hash_part_bounds(digest: &[u8; 20]) -> (String, String) {
        let b32 = nixbase32::encode(digest);
        let store_dir = nix_compat::store_path::current_store_dir();
        (
            format!("{store_dir}/{b32}-"),
            // '.' (ASCII 46) immediately follows '-' (ASCII 45) under SQLite BINARY collation.
            format!("{store_dir}/{b32}."),
        )
    }

    /// Check whether an exact `StorePath` exists in `ValidPaths`.
    pub fn has_path(&self, path: &StorePath) -> io::Result<bool> {
        let conn = self.conn.lock();
        let path_str = path.to_absolute_path();
        let mut stmt = conn
            .prepare_cached("SELECT 1 FROM ValidPaths WHERE path = ?1 LIMIT 1")
            .map_err(sqlite_err)?;
        Ok(stmt
            .query_row(params![&path_str], |_| Ok(()))
            .optional()
            .map_err(sqlite_err)?
            .is_some())
    }

    /// Query which `StorePath`s in `paths` are present in `ValidPaths` in a single lock acquisition.
    pub fn query_valid_paths_set(&self, paths: &[StorePath]) -> io::Result<HashSet<StorePath>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare_cached("SELECT 1 FROM ValidPaths WHERE path = ?1 LIMIT 1")
            .map_err(sqlite_err)?;
        let mut valid = HashSet::with_capacity(paths.len());
        for sp in paths {
            let path_str = sp.to_absolute_path();
            if stmt
                .query_row(params![&path_str], |_| Ok(()))
                .optional()
                .map_err(sqlite_err)?
                .is_some()
            {
                valid.insert(sp.clone());
            }
        }
        Ok(valid)
    }

    /// Resolve a store path's 20-byte digest to its full [`StorePath`] without loading metadata or `Refs`.
    pub fn query_path_from_hash_part_only(&self, digest: &[u8; 20]) -> io::Result<Option<StorePath>> {
        let conn = self.conn.lock();
        let (lower, upper) = Self::hash_part_bounds(digest);
        let mut stmt = conn
            .prepare_cached("SELECT path FROM ValidPaths WHERE path >= ?1 AND path < ?2 LIMIT 1")
            .map_err(sqlite_err)?;
        let path_opt: Option<String> = stmt
            .query_row(params![&lower, &upper], |row| row.get(0))
            .optional()
            .map_err(sqlite_err)?;
        path_opt
            .map(|p| {
                StorePath::from_absolute_path(p.as_bytes())
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            })
            .transpose()
    }

    /// Query a valid path record by exact store path.
    pub fn query_path_info(&self, path: &StorePath) -> io::Result<Option<DbPathRecord>> {
        let conn = self.conn.lock();
        let path_str = path.to_absolute_path();
        Self::query_row_record(
            &conn,
            "SELECT id, path, hash, registrationTime, deriver, narSize, ultimate, sigs, ca FROM ValidPaths WHERE path = ?1 LIMIT 1",
            params![&path_str],
        )
    }

    /// Query a valid path record by its 20-byte store path digest using an indexed B-Tree range scan.
    pub fn query_path_from_hash_part(&self, digest: &[u8; 20]) -> io::Result<Option<DbPathRecord>> {
        let conn = self.conn.lock();
        let (lower, upper) = Self::hash_part_bounds(digest);
        Self::query_row_record(
            &conn,
            "SELECT id, path, hash, registrationTime, deriver, narSize, ultimate, sigs, ca FROM ValidPaths WHERE path >= ?1 AND path < ?2 LIMIT 1",
            params![&lower, &upper],
        )
    }

    fn query_row_record<P: rusqlite::Params>(
        conn: &Connection,
        sql: &str,
        params: P,
    ) -> io::Result<Option<DbPathRecord>> {
        let mut row_stmt = conn.prepare_cached(sql).map_err(sqlite_err)?;
        let row_opt = row_stmt
            .query_row(params, |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                ))
            })
            .optional()
            .map_err(sqlite_err)?;

        let Some((id, path_s, hash_s, reg_time, deriver_s, nar_size, ultimate, sigs_s, ca_s)) =
            row_opt
        else {
            return Ok(None);
        };

        let store_path = StorePath::from_absolute_path(path_s.as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let nar_sha256 = parse_db_sha256(&hash_s)?;
        let deriver = deriver_s
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| StorePath::from_absolute_path(s.as_bytes()))
            .transpose()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let signatures = sigs_s
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .filter_map(|s| Signature::<String>::parse(s).ok())
            .collect();

        let ca = ca_s
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(|s| CAHash::from_nix_hex_str(s));

        let mut stmt = conn
            .prepare_cached("SELECT vp.path FROM Refs r JOIN ValidPaths vp ON vp.id = r.reference WHERE r.referrer = ?1 ORDER BY vp.path")
            .map_err(sqlite_err)?;
        let refs_iter = stmt
            .query_map(params![id], |row| row.get::<_, String>(0))
            .map_err(sqlite_err)?;
        let mut references = Vec::new();
        for rp in refs_iter {
            let rp = rp.map_err(sqlite_err)?;
            if let Ok(sp) = StorePath::from_absolute_path(rp.as_bytes()) {
                references.push(sp);
            }
        }

        Ok(Some(DbPathRecord {
            store_path,
            nar_sha256,
            nar_size: nar_size.unwrap_or(0).max(0) as u64,
            registration_time: reg_time.max(0) as u64,
            deriver,
            ultimate: ultimate.unwrap_or(0) != 0,
            signatures,
            ca,
            references,
        }))
    }

    /// Return all registered valid paths in `ValidPaths`.
    pub fn query_all_valid_paths(&self) -> io::Result<Vec<StorePath>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT path FROM ValidPaths ORDER BY path")
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sqlite_err)?;
        let mut out = Vec::new();
        for row in rows {
            let s = row.map_err(sqlite_err)?;
            if let Ok(sp) = StorePath::from_absolute_path(s.as_bytes()) {
                out.push(sp);
            }
        }
        Ok(out)
    }

    /// Return all registered valid paths along with their expected NAR size and SHA-256 digest.
    pub fn query_all_valid_path_hashes(&self) -> io::Result<Vec<(StorePath, u64, [u8; 32])>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT path, hash, narSize FROM ValidPaths ORDER BY path")
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            })
            .map_err(sqlite_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (s, hash_s, nar_size) = row.map_err(sqlite_err)?;
            if let Ok(sp) = StorePath::from_absolute_path(s.as_bytes()) {
                let sha = parse_db_sha256(&hash_s)?;
                out.push((sp, nar_size.unwrap_or(0).max(0) as u64, sha));
            }
        }
        Ok(out)
    }

    /// Query direct referrers of `path` (paths whose `Refs` point to `path`).
    pub fn query_referrers(&self, path: &StorePath) -> io::Result<Vec<StorePath>> {
        let conn = self.conn.lock();
        let path_str = path.to_absolute_path();
        let mut stmt = conn
            .prepare(
                "SELECT vp_from.path FROM Refs r \
                 JOIN ValidPaths vp_to ON vp_to.id = r.reference \
                 JOIN ValidPaths vp_from ON vp_from.id = r.referrer \
                 WHERE vp_to.path = ?1 ORDER BY vp_from.path",
            )
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map(params![&path_str], |row| row.get::<_, String>(0))
            .map_err(sqlite_err)?;
        let mut out = Vec::new();
        for row in rows {
            let s = row.map_err(sqlite_err)?;
            if let Ok(sp) = StorePath::from_absolute_path(s.as_bytes()) {
                out.push(sp);
            }
        }
        Ok(out)
    }

    /// Query the full transitive closure (requisites) of `roots` using a SQLite recursive CTE.
    pub fn query_requisites(&self, roots: &[StorePath]) -> io::Result<BTreeSet<StorePath>> {
        if roots.is_empty() {
            return Ok(BTreeSet::new());
        }
        let mut visited = BTreeSet::new();
        for r in roots {
            visited.insert(r.clone());
        }
        let conn = self.conn.lock();
        // Chunk roots to stay well below SQLite's default SQLITE_MAX_VARIABLE_NUMBER (999).
        for chunk in roots.chunks(500) {
            let placeholders = std::iter::repeat("?")
                .take(chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "WITH RECURSIVE closure(id) AS (\
                    SELECT id FROM ValidPaths WHERE path IN ({placeholders}) \
                    UNION \
                    SELECT r.reference FROM Refs r JOIN closure c ON r.referrer = c.id\
                 ) \
                 SELECT vp.path FROM ValidPaths vp JOIN closure c ON vp.id = c.id"
            );
            let mut stmt = conn.prepare(&sql).map_err(sqlite_err)?;
            let params_owned: Vec<String> = chunk.iter().map(|r| r.to_absolute_path()).collect();
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params_owned.iter()), |row| {
                    row.get::<_, String>(0)
                })
                .map_err(sqlite_err)?;
            for row in rows {
                let s = row.map_err(sqlite_err)?;
                if let Ok(sp) = StorePath::from_absolute_path(s.as_bytes()) {
                    visited.insert(sp);
                }
            }
        }
        Ok(visited)
    }

    /// Query the full transitive referrers closure of `root` using a SQLite recursive CTE.
    pub fn query_referrers_closure(&self, root: &StorePath) -> io::Result<BTreeSet<StorePath>> {
        let mut visited = BTreeSet::new();
        visited.insert(root.clone());
        let conn = self.conn.lock();
        let root_str = root.to_absolute_path();
        let mut stmt = conn
            .prepare_cached(
                "WITH RECURSIVE closure(id) AS (\
                    SELECT id FROM ValidPaths WHERE path = ?1 \
                    UNION \
                    SELECT r.referrer FROM Refs r JOIN closure c ON r.reference = c.id\
                 ) \
                 SELECT vp.path FROM ValidPaths vp JOIN closure c ON vp.id = c.id",
            )
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map(params![&root_str], |row| row.get::<_, String>(0))
            .map_err(sqlite_err)?;
        for row in rows {
            let s = row.map_err(sqlite_err)?;
            if let Ok(sp) = StorePath::from_absolute_path(s.as_bytes()) {
                visited.insert(sp);
            }
        }
        Ok(visited)
    }

    /// Query valid derivers for an output store path from `DerivationOutputs` + `ValidPaths.deriver`.
    pub fn query_valid_derivers(&self, path: &StorePath) -> io::Result<Vec<StorePath>> {
        let conn = self.conn.lock();
        let path_str = path.to_absolute_path();
        let mut derivers = BTreeSet::new();

        // Check ValidPaths.deriver
        if let Some(Some(d)) = conn
            .query_row(
                "SELECT deriver FROM ValidPaths WHERE path = ?1",
                params![&path_str],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(sqlite_err)?
            && let Ok(sp) = StorePath::from_absolute_path(d.as_bytes())
        {
            derivers.insert(sp);
        }

        // Check DerivationOutputs
        let mut stmt = conn
            .prepare(
                "SELECT vp.path FROM DerivationOutputs d JOIN ValidPaths vp ON vp.id = d.drv WHERE d.path = ?1",
            )
            .map_err(sqlite_err)?;
        let rows = stmt
            .query_map(params![&path_str], |row| row.get::<_, String>(0))
            .map_err(sqlite_err)?;
        for r in rows {
            let s = r.map_err(sqlite_err)?;
            if let Ok(sp) = StorePath::from_absolute_path(s.as_bytes()) {
                derivers.insert(sp);
            }
        }
        Ok(derivers.into_iter().collect())
    }

    /// Append signatures to an existing valid path.
    pub fn add_signatures(
        &self,
        path: &StorePath,
        new_sigs: &[Signature<String>],
    ) -> io::Result<()> {
        let mut rec = self.query_path_info(path)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("path {path} is not valid in store db"),
            )
        })?;
        for sig in new_sigs {
            if !rec.signatures.iter().any(|s| s.to_string() == sig.to_string()) {
                rec.signatures.push(sig.clone());
            }
        }
        self.register_valid_path(&rec)
    }

    /// Register a CA derivation output realisation.
    pub fn register_realisation(&self, real: &DbRealisation) -> io::Result<()> {
        let conn = self.conn.lock();
        let out_str = real.out_path.to_absolute_path();
        let out_id: i64 = conn
            .query_row(
                "SELECT id FROM ValidPaths WHERE path = ?1",
                params![&out_str],
                |row| row.get(0),
            )
            .map_err(sqlite_err)?;
        let sigs = if real.signatures.is_empty() {
            None
        } else {
            Some(real.signatures.join(" "))
        };
        conn.execute(
            "INSERT OR REPLACE INTO Realisations (drvPath, outputName, outputPath, signatures) VALUES (?1, ?2, ?3, ?4)",
            params![&real.drv_hash_str, &real.output_name, out_id, &sigs],
        )
        .map_err(sqlite_err)?;
        Ok(())
    }

    /// Query a CA derivation output realisation.
    pub fn query_realisation(
        &self,
        drv_hash_str: &str,
        output_name: &str,
    ) -> io::Result<Option<DbRealisation>> {
        let conn = self.conn.lock();
        let row_opt = conn
            .query_row(
                "SELECT vp.path, r.signatures FROM Realisations r JOIN ValidPaths vp ON vp.id = r.outputPath WHERE r.drvPath = ?1 AND r.outputName = ?2 LIMIT 1",
                params![drv_hash_str, output_name],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(sqlite_err)?;

        let Some((out_path_s, sigs_s)) = row_opt else {
            return Ok(None);
        };
        let out_path = StorePath::from_absolute_path(out_path_s.as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let signatures = sigs_s
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .map(String::from)
            .collect();
        Ok(Some(DbRealisation {
            drv_hash_str: drv_hash_str.to_string(),
            output_name: output_name.to_string(),
            out_path,
            signatures,
        }))
    }

    /// Delete a valid path from `ValidPaths` (fails if other paths still reference it).
    pub fn delete_valid_path(&self, path: &StorePath) -> io::Result<bool> {
        let conn = self.conn.lock();
        let path_str = path.to_absolute_path();
        // Delete self-reference first so foreign key `ON DELETE RESTRICT` doesn't block deleting self-referential paths.
        if let Some(id) = conn
            .query_row(
                "SELECT id FROM ValidPaths WHERE path = ?1",
                params![&path_str],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(sqlite_err)?
        {
            conn.execute(
                "DELETE FROM Refs WHERE referrer = ?1 AND reference = ?1",
                params![id],
            )
            .map_err(sqlite_err)?;
            let changed = conn
                .execute("DELETE FROM ValidPaths WHERE id = ?1", params![id])
                .map_err(sqlite_err)?;
            Ok(changed > 0)
        } else {
            Ok(false)
        }
    }
}

fn parse_db_sha256(hash_s: &str) -> io::Result<[u8; 32]> {
    let hex_part = hash_s.strip_prefix("sha256:").unwrap_or(hash_s);
    if hex_part.len() == 64 {
        let bytes = data_encoding::HEXLOWER_PERMISSIVE
            .decode(hex_part.as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        bytes
            .try_into()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid sha256 length"))
    } else if let Ok(nix_compat::nixhash::NixHash::Sha256(d)) =
        nix_compat::nixhash::NixHash::from_str(hash_s, Some(nix_compat::nixhash::HashAlgo::Sha256))
    {
        Ok(d)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unrecognized db hash '{hash_s}'"),
        ))
    }
}

fn sqlite_err(e: rusqlite::Error) -> io::Error {
    io::Error::other(format!("nix sqlite db error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_db_valid_paths_refs_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let db = NixDb::open(dir.path()).unwrap();

        let sp_a = StorePath::from_bytes(b"00000000000000000000000000000000-a").unwrap();
        let sp_b = StorePath::from_bytes(b"11111111111111111111111111111111-b").unwrap();

        db.register_valid_path(&DbPathRecord {
            store_path: sp_a.clone(),
            nar_sha256: [1u8; 32],
            nar_size: 128,
            registration_time: 1700000000,
            deriver: None,
            ultimate: true,
            signatures: vec![],
            ca: None,
            references: vec![sp_a.clone()],
        })
        .unwrap();

        db.register_valid_path(&DbPathRecord {
            store_path: sp_b.clone(),
            nar_sha256: [2u8; 32],
            nar_size: 256,
            registration_time: 1700000001,
            deriver: None,
            ultimate: false,
            signatures: vec![],
            ca: None,
            references: vec![sp_a.clone()],
        })
        .unwrap();

        assert_eq!(db.query_all_valid_paths().unwrap(), vec![sp_a.clone(), sp_b.clone()]);
        assert_eq!(db.query_referrers(&sp_a).unwrap(), vec![sp_a.clone(), sp_b.clone()]);
        let reqs = db.query_requisites(std::slice::from_ref(&sp_b)).unwrap();
        assert!(reqs.contains(&sp_a));
        assert!(reqs.contains(&sp_b));

        // Cannot delete sp_a while sp_b references it
        assert!(db.delete_valid_path(&sp_a).is_err());
        // Deleting sp_b first then sp_a succeeds (even though sp_a is self-referential!)
        assert!(db.delete_valid_path(&sp_b).unwrap());
        assert!(db.delete_valid_path(&sp_a).unwrap());
        assert!(db.query_all_valid_paths().unwrap().is_empty());
    }

    #[test]
    fn test_indexed_hash_part_lookup_batch_and_combined_drv_tx() {
        let dir = tempfile::tempdir().unwrap();
        let db = NixDb::open(dir.path()).unwrap();

        let sp_a = StorePath::from_bytes(b"00000000000000000000000000000000-foo").unwrap();
        let sp_b = StorePath::from_bytes(b"00000000000000000000000000000001-bar.drv").unwrap();
        let sp_missing = StorePath::from_bytes(b"ffffffffffffffffffffffffffffffff-miss").unwrap();
        let out_sp = StorePath::from_bytes(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-bar").unwrap();

        db.register_valid_path(&DbPathRecord {
            store_path: sp_a.clone(),
            nar_sha256: [1u8; 32],
            nar_size: 10,
            registration_time: 1700000000,
            deriver: None,
            ultimate: true,
            signatures: vec![],
            ca: None,
            references: vec![],
        })
        .unwrap();

        let mut outs = BTreeMap::new();
        outs.insert("out".to_string(), out_sp.clone());
        db.register_valid_path_with_outputs(
            &DbPathRecord {
                store_path: sp_b.clone(),
                nar_sha256: [2u8; 32],
                nar_size: 20,
                registration_time: 1700000001,
                deriver: None,
                ultimate: true,
                signatures: vec![],
                ca: None,
                references: vec![sp_a.clone()],
            },
            &outs,
        )
        .unwrap();

        assert_eq!(db.query_path_from_hash_part_only(sp_a.digest()).unwrap(), Some(sp_a.clone()));
        assert_eq!(db.query_path_from_hash_part_only(sp_b.digest()).unwrap(), Some(sp_b.clone()));
        assert_eq!(db.query_path_from_hash_part_only(sp_missing.digest()).unwrap(), None);
        assert!(db.has_path(&sp_a).unwrap());
        assert!(!db.has_path(&sp_missing).unwrap());

        let batch = db
            .query_valid_paths_set(&[sp_a.clone(), sp_b.clone(), sp_missing.clone()])
            .unwrap();
        assert_eq!(batch.len(), 2);
        assert!(batch.contains(&sp_a));
        assert!(batch.contains(&sp_b));
        assert!(!batch.contains(&sp_missing));

        let drv_outs = db.query_derivation_output_map(&sp_b).unwrap();
        assert_eq!(drv_outs.get("out"), Some(&out_sp));

        // Verify SQLite uses B-Tree SEARCH rather than full table/index SCAN on hash_part queries.
        let (lower, upper) = NixDb::hash_part_bounds(sp_a.digest());
        let conn = db.conn.lock();
        let mut plan_stmt = conn
            .prepare(
                "EXPLAIN QUERY PLAN SELECT path FROM ValidPaths WHERE path >= ?1 AND path < ?2 LIMIT 1",
            )
            .unwrap();
        let details: Vec<String> = plan_stmt
            .query_map(params![&lower, &upper], |row| row.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let joined = details.join(" | ");
        assert!(joined.contains("SEARCH"), "expected B-Tree SEARCH plan, got: {joined}");
        assert!(!joined.contains("SCAN"), "unexpected SCAN in query plan: {joined}");
    }

    #[test]
    fn test_register_valid_paths_batch_supports_cyclic_refs() {
        let dir = tempfile::tempdir().unwrap();
        let db = NixDb::open(dir.path()).unwrap();

        let sp_a = StorePath::from_bytes(b"0000000000000000000000000000000a-cyc-a").unwrap();
        let sp_b = StorePath::from_bytes(b"0000000000000000000000000000000b-cyc-b").unwrap();

        db.register_valid_paths_batch(&[
            DbPathRecord {
                store_path: sp_a.clone(),
                nar_sha256: [1u8; 32],
                nar_size: 111,
                registration_time: 1700000000,
                deriver: None,
                ultimate: true,
                signatures: vec![],
                ca: None,
                references: vec![sp_a.clone(), sp_b.clone()],
            },
            DbPathRecord {
                store_path: sp_b.clone(),
                nar_sha256: [2u8; 32],
                nar_size: 222,
                registration_time: 1700000001,
                deriver: None,
                ultimate: true,
                signatures: vec![],
                ca: None,
                references: vec![sp_a.clone()],
            },
        ])
        .unwrap();

        let info_a = db.query_path_info(&sp_a).unwrap().unwrap();
        let info_b = db.query_path_info(&sp_b).unwrap().unwrap();
        assert_eq!(info_a.references, vec![sp_a.clone(), sp_b.clone()]);
        assert_eq!(info_b.references, vec![sp_a.clone()]);
        let reqs = db.query_requisites(std::slice::from_ref(&sp_b)).unwrap();
        assert!(reqs.contains(&sp_a) && reqs.contains(&sp_b));
    }
}
