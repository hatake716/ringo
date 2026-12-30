//! Full Nix Flakes v7 engine: fetching, locking, updating, metadata inspection, and evaluation.

pub mod installable;
pub mod lockfile;
pub mod registry;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use nix_compat::flakeref::FlakeRef;
use nix_compat::nixhash::{HashAlgo, NixHash};
use nix_compat::store_path::{StorePath, StorePathName, StorePathNameBuf, build_ca_path};
use serde_json::Value as JsonValue;
use snix_build_glue::fetchers::{Fetch, GitFetchArgs, format_nix_timestamp};
use snix_eval::{EvalIO, EvalMode, NixAttrs, NixContext, NixContextElement, NixString, Value};
use url::Url;

use crate::builtins::{add_derivation_builtins, add_fetcher_builtins, add_import_builtins};
use crate::snix_io::SnixIO;
use crate::snix_store_io::SnixStoreIO;

use self::lockfile::{InputSpec, LockFile, LockNode};
use self::registry::FlakeRegistry;

/// Options controlling flake evaluation and locking.
#[derive(Clone, Debug, Default)]
pub struct FlakeEvalOptions {
    /// Whether to write/update `flake.lock` when missing or when `recreate_lock_file` is set.
    pub write_lock_file: bool,
    /// Force regenerating all lock entries from scratch (`nix flake update`).
    pub recreate_lock_file: bool,
    /// Specific input names to update (`nix flake update <input>`).
    pub update_inputs: Vec<String>,
    /// Explicit `--override-input <name> <flakeref>` overrides.
    pub override_inputs: BTreeMap<String, String>,
    /// Allow impure builtins (`currentTime`, `currentSystem`, `getEnv`, etc.).
    pub impure: bool,
    /// Optional custom flake registry.
    pub registry: Option<FlakeRegistry>,
}

/// Fetched source tree metadata (matches Nix `sourceInfo` / `fetchTree` output).
#[derive(Clone, Debug)]
pub struct FlakeSourceInfo {
    pub out_path: StorePath,
    pub nar_hash_sri: String,
    pub last_modified: i64,
    pub last_modified_date: String,
    pub rev: Option<String>,
    pub short_rev: Option<String>,
    pub rev_count: Option<i64>,
    pub submodules: Option<bool>,
    pub subdir: Option<String>,
    /// Canonical locked attributes for `flake.lock`.
    pub locked_attrs: BTreeMap<String, JsonValue>,
}

impl FlakeSourceInfo {
    /// Convert this `FlakeSourceInfo` into a Nix attribute set value with proper store context on `outPath`.
    pub fn to_nix_attrs(&self) -> NixAttrs {
        let out_path_str = if let Some(ref dir) = self.subdir {
            format!("{}/{}", self.out_path.to_absolute_path(), dir.trim_start_matches('/'))
        } else {
            self.out_path.to_absolute_path()
        };
        let ctx = NixContext::new().append(NixContextElement::Plain(
            self.out_path.to_absolute_path(),
        ));
        let mut map: BTreeMap<NixString, Value> = BTreeMap::new();
        map.insert(
            "outPath".into(),
            Value::String(NixString::new_context_from(ctx, out_path_str)),
        );
        map.insert("narHash".into(), Value::from(self.nar_hash_sri.clone()));
        map.insert("lastModified".into(), Value::Integer(self.last_modified));
        map.insert(
            "lastModifiedDate".into(),
            Value::from(self.last_modified_date.clone()),
        );
        if let Some(ref rev) = self.rev {
            map.insert("rev".into(), Value::from(rev.clone()));
        }
        if let Some(ref sr) = self.short_rev {
            map.insert("shortRev".into(), Value::from(sr.clone()));
        }
        if let Some(rc) = self.rev_count {
            map.insert("revCount".into(), Value::Integer(rc));
        }
        if let Some(sub) = self.submodules {
            map.insert("submodules".into(), Value::Bool(sub));
        }
        NixAttrs::from(map)
    }
}

/// Resolved flake graph with its generated lazy Nix evaluation expression, lockfile,
/// description, and source metadata (ready to evaluate inside any active VM or standalone).
pub struct ResolvedFlake {
    pub eval_expr: String,
    pub flake_nix_path: PathBuf,
    pub source_info: FlakeSourceInfo,
    pub lock_file: LockFile,
    pub description: Option<String>,
    pub local_dir: Option<PathBuf>,
}

/// Evaluated flake result containing the Nix `self` value, lockfile, description, and source info.
pub struct EvaluatedFlake {
    pub value: Value,
    pub eval_expr: String,
    pub flake_nix_path: PathBuf,
    pub source_info: FlakeSourceInfo,
    pub lock_file: LockFile,
    pub description: Option<String>,
    pub local_dir: Option<PathBuf>,
}

/// Convert a string flake reference (including bare paths like `.`, `./foo`, `/abs/path`,
/// or indirect names like `nixpkgs`) into a normalized attribute map (`type`, ...).
pub fn parse_flake_ref_to_attrs(
    input: &str,
    base_dir: Option<&Path>,
) -> io::Result<BTreeMap<String, JsonValue>> {
    let mut map = BTreeMap::new();

    // Handle bare filesystem paths: `.`, `..`, `./...`, `/...`
    if input == "."
        || input == ".."
        || input.starts_with("./")
        || input.starts_with("../")
        || input.starts_with('/')
    {
        let (path_part, query_part) = input.split_once('?').unwrap_or((input, ""));
        let raw_path = PathBuf::from(path_part);
        let abs_path = if raw_path.is_absolute() {
            raw_path
        } else if let Some(base) = base_dir {
            base.join(raw_path)
        } else {
            std::env::current_dir()?.join(raw_path)
        };
        let canon = std::fs::canonicalize(&abs_path).unwrap_or(abs_path);

        // If the directory is inside a git repo, C++ Nix treats bare paths as `git+file://`
        // unless `path:` was explicitly specified; for simplicity and cleanliness, check `.git`.
        if canon.join(".git").exists() {
            map.insert("type".into(), JsonValue::String("git".into()));
            map.insert(
                "url".into(),
                JsonValue::String(format!("file://{}", canon.display())),
            );
        } else {
            map.insert("type".into(), JsonValue::String("path".into()));
            map.insert(
                "path".into(),
                JsonValue::String(canon.to_string_lossy().into_owned()),
            );
        }
        apply_query_string(&mut map, query_part);
        return Ok(map);
    }

    // Handle bare indirect registry names without a scheme (e.g., `nixpkgs`, `nixpkgs/nixos-26.05`)
    if !input.contains(':') {
        let (main, query_part) = input.split_once('?').unwrap_or((input, ""));
        let mut parts = main.splitn(2, '/');
        let id = parts.next().unwrap_or(main);
        map.insert("type".into(), JsonValue::String("indirect".into()));
        map.insert("id".into(), JsonValue::String(id.to_string()));
        if let Some(rest) = parts.next()
            && !rest.is_empty()
        {
            if rest.len() == 40 && rest.chars().all(|c| c.is_ascii_hexdigit()) {
                map.insert("rev".into(), JsonValue::String(rest.to_string()));
            } else {
                map.insert("ref".into(), JsonValue::String(rest.to_string()));
            }
        }
        apply_query_string(&mut map, query_part);
        return Ok(map);
    }

    // Handle `flake:<id>[/<ref>]`
    if let Some(rest) = input.strip_prefix("flake:") {
        return parse_flake_ref_to_attrs(rest, base_dir);
    }

    // Extract `?dir=...` and other query params before delegating to nix_compat::flakeref
    let (_, query_part) = input.split_once('?').unwrap_or((input, ""));

    // Handle `path:./rel` or `path:/abs`
    if let Some(rest) = input.strip_prefix("path:") {
        let (path_part, q) = rest.split_once('?').unwrap_or((rest, ""));
        let raw_path = PathBuf::from(path_part);
        let abs_path = if raw_path.is_absolute() {
            raw_path
        } else if let Some(base) = base_dir {
            base.join(raw_path)
        } else {
            std::env::current_dir()?.join(raw_path)
        };
        let canon = std::fs::canonicalize(&abs_path).unwrap_or(abs_path);
        map.insert("type".into(), JsonValue::String("path".into()));
        map.insert(
            "path".into(),
            JsonValue::String(canon.to_string_lossy().into_owned()),
        );
        apply_query_string(&mut map, q);
        return Ok(map);
    }

    // Delegate structured URLs to nix_compat::flakeref::FlakeRef
    let parsed: FlakeRef = input
        .parse()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid flake ref '{input}': {e}")))?;

    match parsed {
        FlakeRef::Git {
            url,
            r#ref,
            rev,
            submodules,
            shallow,
            all_refs,
            export_ignore,
            ..
        } => {
            map.insert("type".into(), JsonValue::String("git".into()));
            // Strip query params from the stored git URL
            let mut clean_url = url.clone();
            clean_url.set_query(None);
            map.insert("url".into(), JsonValue::String(clean_url.to_string()));
            if let Some(r) = r#ref {
                map.insert("ref".into(), JsonValue::String(r));
            }
            if let Some(rv) = rev {
                map.insert("rev".into(), JsonValue::String(rv));
            }
            if submodules {
                map.insert("submodules".into(), JsonValue::Bool(true));
            }
            if shallow {
                map.insert("shallow".into(), JsonValue::Bool(true));
            }
            if all_refs {
                map.insert("allRefs".into(), JsonValue::Bool(true));
            }
            if export_ignore {
                map.insert("exportIgnore".into(), JsonValue::Bool(true));
            }
        }
        FlakeRef::GitHub {
            owner,
            repo,
            host,
            r#ref,
            rev,
            ..
        } => {
            map.insert("type".into(), JsonValue::String("github".into()));
            map.insert("owner".into(), JsonValue::String(owner));
            map.insert("repo".into(), JsonValue::String(repo));
            if let Some(h) = host {
                map.insert("host".into(), JsonValue::String(h));
            }
            if let Some(r) = r#ref {
                if r.len() == 40 && r.chars().all(|c| c.is_ascii_hexdigit()) && rev.is_none() {
                    map.insert("rev".into(), JsonValue::String(r));
                } else {
                    map.insert("ref".into(), JsonValue::String(r));
                }
            }
            if let Some(rv) = rev {
                map.insert("rev".into(), JsonValue::String(rv));
            }
        }
        FlakeRef::GitLab {
            owner,
            repo,
            host,
            r#ref,
            rev,
            ..
        } => {
            map.insert("type".into(), JsonValue::String("gitlab".into()));
            map.insert("owner".into(), JsonValue::String(owner));
            map.insert("repo".into(), JsonValue::String(repo));
            if let Some(h) = host {
                map.insert("host".into(), JsonValue::String(h));
            }
            if let Some(r) = r#ref {
                map.insert("ref".into(), JsonValue::String(r));
            }
            if let Some(rv) = rev {
                map.insert("rev".into(), JsonValue::String(rv));
            }
        }
        FlakeRef::SourceHut {
            owner,
            repo,
            host,
            r#ref,
            rev,
            ..
        } => {
            map.insert("type".into(), JsonValue::String("sourcehut".into()));
            map.insert("owner".into(), JsonValue::String(owner));
            map.insert("repo".into(), JsonValue::String(repo));
            if let Some(h) = host {
                map.insert("host".into(), JsonValue::String(h));
            }
            if let Some(r) = r#ref {
                map.insert("ref".into(), JsonValue::String(r));
            }
            if let Some(rv) = rev {
                map.insert("rev".into(), JsonValue::String(rv));
            }
        }
        FlakeRef::Tarball {
            url,
            nar_hash,
            rev,
            rev_count,
            last_modified,
        } => {
            map.insert("type".into(), JsonValue::String("tarball".into()));
            let mut clean_url = url.clone();
            clean_url.set_query(None);
            map.insert("url".into(), JsonValue::String(clean_url.to_string()));
            if let Some(nh) = nar_hash {
                map.insert("narHash".into(), JsonValue::String(nh));
            }
            if let Some(rv) = rev {
                map.insert("rev".into(), JsonValue::String(rv));
            }
            if let Some(rc) = rev_count {
                map.insert("revCount".into(), JsonValue::Number(rc.into()));
            }
            if let Some(lm) = last_modified {
                map.insert("lastModified".into(), JsonValue::Number(lm.into()));
            }
        }
        FlakeRef::File {
            url,
            nar_hash,
            rev,
            rev_count,
            last_modified,
        } => {
            map.insert("type".into(), JsonValue::String("file".into()));
            let mut clean_url = url.clone();
            clean_url.set_query(None);
            map.insert("url".into(), JsonValue::String(clean_url.to_string()));
            if let Some(nh) = nar_hash {
                map.insert("narHash".into(), JsonValue::String(nh));
            }
            if let Some(rv) = rev {
                map.insert("rev".into(), JsonValue::String(rv));
            }
            if let Some(rc) = rev_count {
                map.insert("revCount".into(), JsonValue::Number(rc.into()));
            }
            if let Some(lm) = last_modified {
                map.insert("lastModified".into(), JsonValue::Number(lm.into()));
            }
        }
        FlakeRef::Path {
            path,
            nar_hash,
            rev,
            rev_count,
            last_modified,
        } => {
            map.insert("type".into(), JsonValue::String("path".into()));
            map.insert(
                "path".into(),
                JsonValue::String(path.to_string_lossy().into_owned()),
            );
            if let Some(nh) = nar_hash {
                map.insert("narHash".into(), JsonValue::String(nh));
            }
            if let Some(rv) = rev {
                map.insert("rev".into(), JsonValue::String(rv));
            }
            if let Some(rc) = rev_count {
                map.insert("revCount".into(), JsonValue::Number(rc.into()));
            }
            if let Some(lm) = last_modified {
                map.insert("lastModified".into(), JsonValue::Number(lm.into()));
            }
        }
        FlakeRef::Indirect { id, r#ref, rev } => {
            map.insert("type".into(), JsonValue::String("indirect".into()));
            map.insert("id".into(), JsonValue::String(id));
            if let Some(r) = r#ref {
                map.insert("ref".into(), JsonValue::String(r));
            }
            if let Some(rv) = rev {
                map.insert("rev".into(), JsonValue::String(rv));
            }
        }
        _ => {
            map.insert("type".into(), JsonValue::String("indirect".into()));
            map.insert("id".into(), JsonValue::String(input.to_string()));
        }
    }

    apply_query_string(&mut map, query_part);
    Ok(map)
}

fn apply_query_string(map: &mut BTreeMap<String, JsonValue>, query_part: &str) {
    if query_part.is_empty() {
        return;
    }
    for pair in query_part.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "dir" | "narHash" | "rev" | "ref" | "host" => {
                    map.entry(k.to_string())
                        .or_insert_with(|| JsonValue::String(v.to_string()));
                }
                "submodules" | "shallow" | "allRefs" | "exportIgnore" => {
                    let b = v == "1" || v.eq_ignore_ascii_case("true");
                    map.entry(k.to_string()).or_insert(JsonValue::Bool(b));
                }
                "lastModified" | "revCount" => {
                    if let Ok(n) = v.parse::<u64>() {
                        map.entry(k.to_string()).or_insert(JsonValue::Number(n.into()));
                    }
                }
                _ => {}
            }
        }
    }
}

/// Convert a flake ref attribute map back to its canonical Nix URI string (`builtins.flakeRefToString`).
pub fn flake_ref_attrs_to_string(attrs: &BTreeMap<String, JsonValue>) -> io::Result<String> {
    let ref_type = attrs
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "flake ref missing 'type'"))?;

    let mut params: Vec<(String, String)> = Vec::new();
    let push_opt = |params: &mut Vec<(String, String)>, key: &str| {
        if let Some(v) = attrs.get(key) {
            match v {
                JsonValue::String(s) => params.push((key.to_string(), s.clone())),
                JsonValue::Number(n) => params.push((key.to_string(), n.to_string())),
                JsonValue::Bool(true) => params.push((key.to_string(), "1".to_string())),
                _ => {}
            }
        }
    };

    let base = match ref_type {
        "path" => {
            let p = attrs
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path flakeref missing 'path'"))?;
            for k in ["dir", "lastModified", "narHash", "rev", "revCount"] {
                push_opt(&mut params, k);
            }
            format!("path:{p}")
        }
        "github" | "gitlab" | "sourcehut" => {
            let owner = attrs
                .get("owner")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "flakeref missing 'owner'"))?;
            let repo = attrs
                .get("repo")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "flakeref missing 'repo'"))?;
            let mut base = format!("{ref_type}:{owner}/{repo}");
            if let Some(rev) = attrs.get("rev").and_then(|v| v.as_str()) {
                base.push('/');
                base.push_str(rev);
                if let Some(r) = attrs.get("ref").and_then(|v| v.as_str()) {
                    params.push(("ref".into(), r.to_string()));
                }
            } else if let Some(r) = attrs.get("ref").and_then(|v| v.as_str()) {
                base.push('/');
                base.push_str(r);
            }
            for k in ["dir", "host", "narHash"] {
                push_opt(&mut params, k);
            }
            base
        }
        "git" => {
            let url = attrs
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "git flakeref missing 'url'"))?;
            for k in [
                "allRefs",
                "dir",
                "exportIgnore",
                "narHash",
                "ref",
                "rev",
                "shallow",
                "submodules",
            ] {
                push_opt(&mut params, k);
            }
            if url.starts_with("git+") {
                url.to_string()
            } else {
                format!("git+{url}")
            }
        }
        "tarball" | "file" => {
            let url = attrs
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "flakeref missing 'url'"))?;
            for k in ["dir", "lastModified", "narHash", "rev", "revCount"] {
                push_opt(&mut params, k);
            }
            if ref_type == "tarball" && !url.starts_with("tarball+") {
                format!("tarball+{url}")
            } else if ref_type == "file" && !url.starts_with("file+") && !url.starts_with("http") {
                format!("file+{url}")
            } else {
                url.to_string()
            }
        }
        "indirect" => {
            let id = attrs
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "indirect flakeref missing 'id'"))?;
            let mut base = format!("flake:{id}");
            if let Some(r) = attrs.get("ref").and_then(|v| v.as_str()) {
                base.push('/');
                base.push_str(r);
            } else if let Some(rv) = attrs.get("rev").and_then(|v| v.as_str()) {
                base.push('/');
                base.push_str(rv);
            }
            for k in ["dir"] {
                push_opt(&mut params, k);
            }
            base
        }
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported flake ref type '{other}'"),
            ));
        }
    };

    if params.is_empty() {
        Ok(base)
    } else {
        params.sort_by(|a, b| a.0.cmp(&b.0));
        let query = params
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        Ok(format!("{base}?{query}"))
    }
}

/// Fetch a flake/tree specification (`type = path | git | github | gitlab | sourcehut | tarball | file | indirect`)
/// into `SnixStoreIO`, returning full `FlakeSourceInfo`.
pub async fn fetch_tree_spec(
    io: &SnixStoreIO,
    spec: &BTreeMap<String, JsonValue>,
    registry: &FlakeRegistry,
) -> io::Result<FlakeSourceInfo> {
    let ref_type = spec
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "fetchTree missing 'type'"))?;

    let subdir = spec
        .get("dir")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let exp_nar_sha256: Option<[u8; 32]> = spec
        .get("narHash")
        .and_then(|v| v.as_str())
        .map(|h| match NixHash::from_str(h, Some(HashAlgo::Sha256)) {
            Ok(NixHash::Sha256(d)) => Ok(d),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid narHash '{h}'"),
            )),
        })
        .transpose()?;

    // Fast-path for content-addressed locked inputs whose source tree is already valid in the store:
    // skip network fetches/tarball downloads completely!
    if let Some(nar_sha) = exp_nar_sha256
        && matches!(ref_type, "github" | "gitlab" | "sourcehut" | "git" | "tarball")
        && (ref_type == "tarball" || spec.contains_key("rev"))
    {
        let h = NixHash::Sha256(nar_sha);
        let expected_sp =
            build_ca_path(StorePathName::source(), true, &h, [], false).to_owned();
        if io.has_valid_store_path_async(&expected_sp).await {
            let last_modified = spec
                .get("lastModified")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let rev = spec
                .get("rev")
                .and_then(|v| v.as_str())
                .map(String::from);
            let short_rev = rev.as_ref().map(|r| r.chars().take(7).collect());
            let rev_count = spec.get("revCount").and_then(|v| v.as_i64());
            let submodules = spec.get("submodules").and_then(|v| v.as_bool());
            let nar_hash_sri = h.to_sri_string();
            return Ok(FlakeSourceInfo {
                out_path: expected_sp,
                nar_hash_sri,
                last_modified,
                last_modified_date: format_nix_timestamp(last_modified),
                rev,
                short_rev,
                rev_count,
                submodules,
                subdir,
                locked_attrs: spec.clone(),
            });
        }
    }

    match ref_type {
        "indirect" => {
            let id = spec
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "indirect ref missing 'id'"))?;
            let r#ref = spec.get("ref").and_then(|v| v.as_str());
            let rev = spec.get("rev").and_then(|v| v.as_str());
            let mut resolved = registry.resolve_indirect(id, r#ref, rev).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("cannot find flake 'flake:{id}' in the flake registries"),
                )
            })?;
            if let Some(ref d) = subdir {
                resolved.insert("dir".into(), JsonValue::String(d.clone()));
            }
            if let Some(nh) = spec.get("narHash") {
                resolved.insert("narHash".into(), nh.clone());
            }
            Box::pin(fetch_tree_spec(io, &resolved, registry)).await
        }
        "path" => {
            let path_str = spec
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path ref missing 'path'"))?;
            let path = PathBuf::from(path_str);
            let name = StorePathNameBuf::default(); // "source"
            let path_info = if let Ok(sp) = StorePath::from_absolute_path(path_str.as_bytes())
                && let Ok(Some(meta)) = io.scheduler.path_info_service.get_metadata(*sp.digest()).await
                && sp == build_ca_path(name.as_name(), true, &NixHash::Sha256(meta.nar_sha256), [], false).to_owned()
            {
                meta
            } else {
                snix_store::import::import_path_as_nar_ca_metadata(
                    &path,
                    name.as_name(),
                    &io.scheduler.blob_engine,
                    &io.scheduler.directory_service,
                    &io.scheduler.path_info_service,
                    &io.scheduler.nar_calculation_service,
                )
                .await?
            };

            if let Some(exp) = exp_nar_sha256
                && exp != path_info.nar_sha256
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "NAR hash mismatch for path '{}': expected {}, got {}",
                        path.display(),
                        NixHash::Sha256(exp).to_sri_string(),
                        NixHash::Sha256(path_info.nar_sha256).to_sri_string(),
                    ),
                ));
            }

            let last_modified = std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(1);
            let nar_hash_sri = NixHash::Sha256(path_info.nar_sha256).to_sri_string();

            let mut locked_attrs = BTreeMap::new();
            locked_attrs.insert("type".into(), JsonValue::String("path".into()));
            locked_attrs.insert("path".into(), JsonValue::String(path_str.to_string()));
            locked_attrs.insert("narHash".into(), JsonValue::String(nar_hash_sri.clone()));
            locked_attrs.insert("lastModified".into(), JsonValue::Number(last_modified.into()));
            if let Some(ref d) = subdir {
                locked_attrs.insert("dir".into(), JsonValue::String(d.clone()));
            }

            Ok(FlakeSourceInfo {
                out_path: path_info.store_path,
                nar_hash_sri,
                last_modified,
                last_modified_date: format_nix_timestamp(last_modified),
                rev: None,
                short_rev: None,
                rev_count: None,
                submodules: None,
                subdir,
                locked_attrs,
            })
        }
        "git" => {
            let url = spec
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "git ref missing 'url'"))?;
            let git_args = GitFetchArgs {
                url: url.to_string(),
                rev: spec.get("rev").and_then(|v| v.as_str()).map(String::from),
                r#ref: spec.get("ref").and_then(|v| v.as_str()).map(String::from),
                submodules: spec
                    .get("submodules")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                shallow: spec
                    .get("shallow")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                all_refs: spec
                    .get("allRefs")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                export_ignore: spec
                    .get("exportIgnore")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                exp_nar_sha256,
            };

            let name = StorePathNameBuf::default();
            let res = io
                .scheduler
                .fetcher
                .fetch_git(name.as_name(), &git_args)
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;

            let nar_hash_sri = NixHash::Sha256(res.path_info.nar_sha256).to_sri_string();
            let mut locked_attrs = BTreeMap::new();
            locked_attrs.insert("type".into(), JsonValue::String("git".into()));
            locked_attrs.insert("url".into(), JsonValue::String(url.to_string()));
            locked_attrs.insert("rev".into(), JsonValue::String(res.rev.clone()));
            locked_attrs.insert("narHash".into(), JsonValue::String(nar_hash_sri.clone()));
            locked_attrs.insert(
                "lastModified".into(),
                JsonValue::Number(res.last_modified.into()),
            );
            locked_attrs.insert("revCount".into(), JsonValue::Number(res.rev_count.into()));
            if let Some(ref r) = git_args.r#ref {
                locked_attrs.insert("ref".into(), JsonValue::String(r.clone()));
            }
            if git_args.submodules {
                locked_attrs.insert("submodules".into(), JsonValue::Bool(true));
            }
            if let Some(ref d) = subdir {
                locked_attrs.insert("dir".into(), JsonValue::String(d.clone()));
            }

            Ok(FlakeSourceInfo {
                out_path: res.store_path,
                nar_hash_sri,
                last_modified: res.last_modified,
                last_modified_date: res.last_modified_date,
                rev: Some(res.rev),
                short_rev: Some(res.short_rev),
                rev_count: Some(res.rev_count),
                submodules: Some(res.submodules),
                subdir,
                locked_attrs,
            })
        }
        "github" | "gitlab" | "sourcehut" => {
            let owner = spec
                .get("owner")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "repo host ref missing 'owner'"))?;
            let repo = spec
                .get("repo")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "repo host ref missing 'repo'"))?;
            let default_host = match ref_type {
                "github" => "github.com",
                "gitlab" => "gitlab.com",
                _ => "git.sr.ht",
            };
            let host = spec
                .get("host")
                .and_then(|v| v.as_str())
                .unwrap_or(default_host);
            let rev_opt = spec.get("rev").and_then(|v| v.as_str());
            let ref_opt = spec.get("ref").and_then(|v| v.as_str());

            // If we have an exact rev on GitHub/GitLab, fetch archive tarball directly (fast, no git history needed);
            // otherwise use git fetch so we resolve the exact commit SHA and lastModified timestamp.
            if let Some(rev) = rev_opt
                && ref_type == "github"
            {
                let tarball_url = Url::parse(&format!(
                    "https://{host}/{owner}/{repo}/archive/{rev}.tar.gz"
                ))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
                let name = StorePathNameBuf::default();
                let (sp, pi) = io
                    .scheduler
                    .fetcher
                    .ingest_and_persist_metadata(
                        name.as_name(),
                        Fetch::Tarball {
                            url: tarball_url,
                            exp_nar_sha256,
                        },
                    )
                    .await
                    .map_err(|e| io::Error::other(e.to_string()))?;
                let nar_hash_sri = NixHash::Sha256(pi.nar_sha256).to_sri_string();
                let last_modified = spec
                    .get("lastModified")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let mut locked_attrs = BTreeMap::new();
                locked_attrs.insert("type".into(), JsonValue::String("github".into()));
                locked_attrs.insert("owner".into(), JsonValue::String(owner.to_string()));
                locked_attrs.insert("repo".into(), JsonValue::String(repo.to_string()));
                locked_attrs.insert("rev".into(), JsonValue::String(rev.to_string()));
                locked_attrs.insert("narHash".into(), JsonValue::String(nar_hash_sri.clone()));
                locked_attrs.insert("lastModified".into(), JsonValue::Number(last_modified.into()));
                if host != "github.com" {
                    locked_attrs.insert("host".into(), JsonValue::String(host.to_string()));
                }
                if let Some(ref d) = subdir {
                    locked_attrs.insert("dir".into(), JsonValue::String(d.clone()));
                }

                return Ok(FlakeSourceInfo {
                    out_path: sp.to_owned(),
                    nar_hash_sri,
                    last_modified,
                    last_modified_date: format_nix_timestamp(last_modified),
                    rev: Some(rev.to_string()),
                    short_rev: Some(rev.chars().take(7).collect()),
                    rev_count: None,
                    submodules: None,
                    subdir,
                    locked_attrs,
                });
            }

            let git_url = format!("https://{host}/{owner}/{repo}.git");
            let git_args = GitFetchArgs {
                url: git_url,
                rev: rev_opt.map(String::from),
                r#ref: ref_opt.map(String::from),
                submodules: false,
                shallow: true,
                all_refs: false,
                export_ignore: false,
                exp_nar_sha256,
            };
            let name = StorePathNameBuf::default();
            let res = io
                .scheduler
                .fetcher
                .fetch_git(name.as_name(), &git_args)
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;
            let nar_hash_sri = NixHash::Sha256(res.path_info.nar_sha256).to_sri_string();

            let mut locked_attrs = BTreeMap::new();
            locked_attrs.insert("type".into(), JsonValue::String(ref_type.to_string()));
            locked_attrs.insert("owner".into(), JsonValue::String(owner.to_string()));
            locked_attrs.insert("repo".into(), JsonValue::String(repo.to_string()));
            locked_attrs.insert("rev".into(), JsonValue::String(res.rev.clone()));
            locked_attrs.insert("narHash".into(), JsonValue::String(nar_hash_sri.clone()));
            locked_attrs.insert(
                "lastModified".into(),
                JsonValue::Number(res.last_modified.into()),
            );
            if host != default_host {
                locked_attrs.insert("host".into(), JsonValue::String(host.to_string()));
            }
            if let Some(ref d) = subdir {
                locked_attrs.insert("dir".into(), JsonValue::String(d.clone()));
            }

            Ok(FlakeSourceInfo {
                out_path: res.store_path,
                nar_hash_sri,
                last_modified: res.last_modified,
                last_modified_date: res.last_modified_date,
                rev: Some(res.rev),
                short_rev: Some(res.short_rev),
                rev_count: None,
                submodules: None,
                subdir,
                locked_attrs,
            })
        }
        "tarball" | "file" => {
            let url_str = spec
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "tarball/file ref missing 'url'"))?;
            let url = Url::parse(url_str)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            let name = StorePathNameBuf::default();
            let (sp, pi) = if ref_type == "tarball" {
                io.scheduler
                    .fetcher
                    .ingest_and_persist_metadata(
                        name.as_name(),
                        Fetch::Tarball {
                            url: url.clone(),
                            exp_nar_sha256,
                        },
                    )
                    .await
                    .map(|(sp, pi)| (sp.to_owned(), pi))
                    .map_err(|e| io::Error::other(e.to_string()))?
            } else {
                io.scheduler
                    .fetcher
                    .ingest_file_as_nar(name.as_name(), url.clone(), exp_nar_sha256)
                    .await
                    .map_err(|e| io::Error::other(e.to_string()))?
            };
            let nar_hash_sri = NixHash::Sha256(pi.nar_sha256).to_sri_string();
            let last_modified = spec
                .get("lastModified")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let mut locked_attrs = BTreeMap::new();
            locked_attrs.insert("type".into(), JsonValue::String(ref_type.to_string()));
            locked_attrs.insert("url".into(), JsonValue::String(url.to_string()));
            locked_attrs.insert("narHash".into(), JsonValue::String(nar_hash_sri.clone()));
            locked_attrs.insert("lastModified".into(), JsonValue::Number(last_modified.into()));
            if let Some(ref d) = subdir {
                locked_attrs.insert("dir".into(), JsonValue::String(d.clone()));
            }
            Ok(FlakeSourceInfo {
                out_path: sp.to_owned(),
                nar_hash_sri,
                last_modified,
                last_modified_date: format_nix_timestamp(last_modified),
                rev: None,
                short_rev: None,
                rev_count: None,
                submodules: None,
                subdir,
                locked_attrs,
            })
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported fetchTree type '{other}'"),
        )),
    }
}

/// Read a file from a fetched `FlakeSourceInfo` via `SnixStoreIO`.
fn read_flake_file(io: &SnixStoreIO, source_info: &FlakeSourceInfo, rel_name: &str) -> io::Result<String> {
    let mut full = PathBuf::from(source_info.out_path.to_absolute_path());
    if let Some(ref d) = source_info.subdir {
        full.push(d.trim_start_matches('/'));
    }
    full.push(rel_name);
    if !io.path_exists(&full)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("flake file '{}' not found", full.display()),
        ));
    }
    let mut reader = io.open(&full)?;
    let mut content = String::new();
    reader.read_to_string(&mut content)?;
    Ok(content)
}

/// Evaluate a Nix expression string inside a fresh evaluator configured with all Snix/RNIX builtins.
fn eval_with_store_io(
    io: Rc<SnixStoreIO>,
    code: &str,
    location: Option<PathBuf>,
    impure: bool,
    strict: bool,
) -> io::Result<Value> {
    let mut builder = snix_eval::Evaluation::builder(Box::new(SnixIO::new(
        Rc::clone(&io) as Rc<dyn EvalIO>,
    )) as Box<dyn EvalIO>)
    .enable_import();

    if strict {
        builder = builder.mode(EvalMode::Strict);
    }
    if impure {
        builder = builder.add_builtins(snix_eval::builtins::impure_builtins());
    } else {
        // Pure flake evaluation still exposes readFile, readDir, pathExists, hashFile, readFileType
        // scoped to store paths.
        builder = builder.add_builtins(snix_eval::builtins::impure_builtins());
    }

    builder = add_derivation_builtins(builder, Rc::clone(&io));
    builder = add_fetcher_builtins(builder, Rc::clone(&io));
    builder = add_import_builtins(builder, Rc::clone(&io));

    let eval = builder.build();
    let result = eval.evaluate(code, location);
    if !result.errors.is_empty() {
        let msgs: Vec<String> = result
            .errors
            .iter()
            .map(|e| e.fancy_format_str())
            .collect();
        return Err(io::Error::other(msgs.join("\n")));
    }
    result
        .value
        .ok_or_else(|| io::Error::other("evaluation produced no value"))
}

/// Extract declared input specs from a flake's `flake.nix` (evaluating only `.inputs` and `.description`
/// by parsing the static `inputs` attrset via Nix evaluation).
#[derive(Clone, Debug)]
struct DeclaredInput {
    url: Option<String>,
    attrs: Option<BTreeMap<String, JsonValue>>,
    follows: Option<Vec<String>>,
    is_flake: bool,
    nested_follows: BTreeMap<String, Vec<String>>,
}

fn try_parse_declared_inputs_static(
    content: &str,
) -> Option<(Option<String>, BTreeMap<String, DeclaredInput>)> {
    use snix_eval::rnix::ast::{self, HasEntry};

    fn extract_static_str(expr: &ast::Expr) -> Option<String> {
        let ast::Expr::Str(s) = expr else {
            return None;
        };
        let mut out = String::new();
        for part in s.normalized_parts() {
            match part {
                ast::InterpolPart::Literal(lit) => out.push_str(&lit),
                ast::InterpolPart::Interpolation(_) => return None,
            }
        }
        Some(out)
    }

    fn extract_static_bool(expr: &ast::Expr) -> Option<bool> {
        let ast::Expr::Ident(id) = expr else {
            return None;
        };
        match id.ident_token()?.text() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    }

    fn attr_key_static(attr: ast::Attr) -> Option<String> {
        match attr {
            ast::Attr::Ident(id) => Some(id.ident_token()?.text().to_string()),
            ast::Attr::Str(s) => {
                let mut out = String::new();
                for part in s.normalized_parts() {
                    match part {
                        ast::InterpolPart::Literal(lit) => out.push_str(&lit),
                        ast::InterpolPart::Interpolation(_) => return None,
                    }
                }
                Some(out)
            }
            ast::Attr::Dynamic(_) => None,
        }
    }

    fn set_input_field(
        input: &mut DeclaredInput,
        path: &[String],
        val: &ast::Expr,
    ) -> Option<()> {
        match path {
            [field] => match field.as_str() {
                "url" => {
                    input.url = Some(extract_static_str(val)?);
                }
                "type" | "owner" | "repo" | "ref" | "rev" | "dir" | "id" | "narHash" => {
                    let s = extract_static_str(val)?;
                    input
                        .attrs
                        .get_or_insert_with(BTreeMap::new)
                        .insert(field.clone(), JsonValue::String(s));
                }
                "follows" => {
                    let s = extract_static_str(val)?;
                    input.follows = Some(
                        s.split('/')
                            .filter(|p| !p.is_empty())
                            .map(String::from)
                            .collect(),
                    );
                }
                "flake" => {
                    input.is_flake = extract_static_bool(val)?;
                }
                "inputs" => {
                    let ast::Expr::AttrSet(sub_set) = val else {
                        return None;
                    };
                    if sub_set.rec_token().is_some() || sub_set.inherits().next().is_some() {
                        return None;
                    }
                    for entry in sub_set.attrpath_values() {
                        let sub_keys: Vec<String> = entry
                            .attrpath()?
                            .attrs()
                            .map(attr_key_static)
                            .collect::<Option<_>>()?;
                        let sub_val = entry.value()?;
                        set_input_sub_field(input, &sub_keys, &sub_val)?;
                    }
                }
                // `path` requires resolving relative paths against flake dir; fall back to eval.
                _ => return None,
            },
            [first, rest @ ..] if first == "inputs" => {
                set_input_sub_field(input, rest, val)?;
            }
            _ => return None,
        }
        Some(())
    }

    fn set_input_sub_field(
        input: &mut DeclaredInput,
        path: &[String],
        val: &ast::Expr,
    ) -> Option<()> {
        match path {
            [sub_name] => {
                let ast::Expr::AttrSet(sub_set) = val else {
                    return None;
                };
                if sub_set.rec_token().is_some() || sub_set.inherits().next().is_some() {
                    return None;
                }
                for entry in sub_set.attrpath_values() {
                    let keys: Vec<String> = entry
                        .attrpath()?
                        .attrs()
                        .map(attr_key_static)
                        .collect::<Option<_>>()?;
                    if keys.as_slice() != ["follows"] {
                        return None;
                    }
                    let f_str = extract_static_str(&entry.value()?)?;
                    input.nested_follows.insert(
                        sub_name.clone(),
                        f_str
                            .split('/')
                            .filter(|p| !p.is_empty())
                            .map(String::from)
                            .collect(),
                    );
                }
                Some(())
            }
            [sub_name, field] if field == "follows" => {
                let f_str = extract_static_str(val)?;
                input.nested_follows.insert(
                    sub_name.clone(),
                    f_str
                        .split('/')
                        .filter(|p| !p.is_empty())
                        .map(String::from)
                        .collect(),
                );
                Some(())
            }
            _ => None,
        }
    }

    fn apply_input_entry(
        inputs: &mut BTreeMap<String, DeclaredInput>,
        path: &[String],
        val: &ast::Expr,
    ) -> Option<()> {
        let Some((name, rest)) = path.split_first() else {
            return None;
        };
        let entry = inputs.entry(name.clone()).or_insert_with(|| DeclaredInput {
            url: None,
            attrs: None,
            follows: None,
            is_flake: true,
            nested_follows: BTreeMap::new(),
        });
        if rest.is_empty() {
            let ast::Expr::AttrSet(in_set) = val else {
                return None;
            };
            if in_set.rec_token().is_some() || in_set.inherits().next().is_some() {
                return None;
            }
            for apv in in_set.attrpath_values() {
                let sub_keys: Vec<String> = apv
                    .attrpath()?
                    .attrs()
                    .map(attr_key_static)
                    .collect::<Option<_>>()?;
                let sub_val = apv.value()?;
                set_input_field(entry, &sub_keys, &sub_val)?;
            }
            Some(())
        } else {
            set_input_field(entry, rest, val)
        }
    }

    let parsed = snix_eval::rnix::ast::Root::parse(content);
    if !parsed.errors().is_empty() {
        return None;
    }
    let root_expr = parsed.tree().expr()?;
    let ast::Expr::AttrSet(top_set) = root_expr else {
        return None;
    };
    if top_set.rec_token().is_some() || top_set.inherits().next().is_some() {
        return None;
    }

    let mut description: Option<String> = None;
    let mut inputs: BTreeMap<String, DeclaredInput> = BTreeMap::new();

    for apv in top_set.attrpath_values() {
        let keys: Vec<String> = apv
            .attrpath()?
            .attrs()
            .map(attr_key_static)
            .collect::<Option<_>>()?;
        let val = apv.value()?;
        match keys.as_slice() {
            [k] if k == "description" => {
                description = Some(extract_static_str(&val)?);
            }
            [k] if k == "inputs" => {
                let ast::Expr::AttrSet(in_set) = val else {
                    return None;
                };
                if in_set.rec_token().is_some() || in_set.inherits().next().is_some() {
                    return None;
                }
                for in_apv in in_set.attrpath_values() {
                    let in_keys: Vec<String> = in_apv
                        .attrpath()?
                        .attrs()
                        .map(attr_key_static)
                        .collect::<Option<_>>()?;
                    let in_val = in_apv.value()?;
                    apply_input_entry(&mut inputs, &in_keys, &in_val)?;
                }
            }
            [k, rest @ ..] if k == "inputs" => {
                apply_input_entry(&mut inputs, rest, &val)?;
            }
            _ => {}
        }
    }

    Some((description, inputs))
}

fn parse_declared_inputs(
    io: Rc<SnixStoreIO>,
    flake_nix_path: &Path,
    impure: bool,
) -> io::Result<(Option<String>, BTreeMap<String, DeclaredInput>)> {
    if let Ok((phys, _)) = io.resolve_physical_store_path(flake_nix_path)
        && let Ok(content) = std::fs::read_to_string(phys.as_ref())
        && let Some(parsed) = try_parse_declared_inputs_static(&content)
    {
        return Ok(parsed);
    }

    let extract_expr = format!(
        r#"
let
  f = import {};
  extractInput = v: {{
    url = v.url or null;
    type = v.type or null;
    owner = v.owner or null;
    repo = v.repo or null;
    ref = v.ref or null;
    rev = v.rev or null;
    path = if v ? path then toString v.path else null;
    dir = v.dir or null;
    id = v.id or null;
    narHash = v.narHash or null;
    follows = v.follows or null;
    flake = v.flake or true;
    subInputs =
      if v ? inputs then
        builtins.mapAttrs (_: sub: sub.follows or null) v.inputs
      else {{ }};
  }};
in builtins.toJSON {{
  description = f.description or null;
  inputs = builtins.mapAttrs (_: extractInput) (f.inputs or {{ }});
}}
"#,
        flake_nix_path.display()
    );

    let val = eval_with_store_io(io, &extract_expr, None, impure, true)?;
    let json_str = val
        .to_contextful_str()
        .map_err(|e| io::Error::other(format!("failed to extract flake metadata: {e}")))?;
    let parsed: JsonValue = serde_json::from_slice(&json_str)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let description = parsed
        .get("description")
        .and_then(|v| v.as_str())
        .map(String::from);

    let mut inputs = BTreeMap::new();
    if let Some(obj) = parsed.get("inputs").and_then(|v| v.as_object()) {
        for (name, spec) in obj {
            let url = spec.get("url").and_then(|v| v.as_str()).map(String::from);
            let follows = spec
                .get("follows")
                .and_then(|v| v.as_str())
                .map(|s| s.split('/').filter(|p| !p.is_empty()).map(String::from).collect());
            let is_flake = spec.get("flake").and_then(|v| v.as_bool()).unwrap_or(true);

            let mut explicit_attrs = BTreeMap::new();
            for key in ["type", "owner", "repo", "ref", "rev", "path", "dir", "id", "narHash"] {
                if let Some(v) = spec.get(key)
                    && !v.is_null()
                {
                    explicit_attrs.insert(key.to_string(), v.clone());
                }
            }

            let mut nested_follows = BTreeMap::new();
            if let Some(sub) = spec.get("subInputs").and_then(|v| v.as_object()) {
                for (sub_name, sub_val) in sub {
                    if let Some(f_str) = sub_val.as_str() {
                        nested_follows.insert(
                            sub_name.clone(),
                            f_str.split('/').filter(|p| !p.is_empty()).map(String::from).collect(),
                        );
                    }
                }
            }

            inputs.insert(
                name.clone(),
                DeclaredInput {
                    url,
                    attrs: if explicit_attrs.is_empty() {
                        None
                    } else {
                        Some(explicit_attrs)
                    },
                    follows,
                    is_flake,
                    nested_follows,
                },
            );
        }
    }

    Ok((description, inputs))
}

/// Resolve a Nix flake graph (fetching root & inputs, reading/updating `flake.lock`,
/// resolving `follows` and overrides) and return the generated lazy Nix expression.
pub fn resolve_flake_graph(
    io: Rc<SnixStoreIO>,
    flake_ref_str: &str,
    options: &FlakeEvalOptions,
) -> io::Result<ResolvedFlake> {
    let registry = options
        .registry
        .clone()
        .unwrap_or_else(FlakeRegistry::load_default);

    let root_spec = parse_flake_ref_to_attrs(flake_ref_str, None)?;
    let local_dir = if root_spec.get("type").and_then(|v| v.as_str()) == Some("path") {
        root_spec
            .get("path")
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
    } else if root_spec.get("type").and_then(|v| v.as_str()) == Some("git") {
        root_spec
            .get("url")
            .and_then(|v| v.as_str())
            .and_then(|u| Url::parse(u).ok())
            .filter(|u| u.scheme() == "file")
            .and_then(|u| u.to_file_path().ok())
    } else {
        None
    };

    let source_info = io
        .tokio_handle
        .block_on(fetch_tree_spec(&io, &root_spec, &registry))?;

    let mut flake_dir_in_store = PathBuf::from(source_info.out_path.to_absolute_path());
    if let Some(ref d) = source_info.subdir {
        flake_dir_in_store.push(d.trim_start_matches('/'));
    }
    let flake_nix_path = flake_dir_in_store.join("flake.nix");

    // Load existing flake.lock if present (unless recreate_lock_file is requested)
    let mut lock_file = if !options.recreate_lock_file {
        if let Ok(lock_text) = read_flake_file(&io, &source_info, "flake.lock") {
            LockFile::from_json_str(&lock_text)?
        } else {
            LockFile::empty()
        }
    } else {
        LockFile::empty()
    };

    let (description, declared_inputs) =
        parse_declared_inputs(Rc::clone(&io), &flake_nix_path, options.impure)?;

    // Resolve and lock all root inputs (recursively handling transitive flake inputs)
    let mut fetched_nodes: BTreeMap<String, (FlakeSourceInfo, bool)> = BTreeMap::new();
    let mut lock_modified = options.recreate_lock_file;

    // Identify forced/stale root inputs and disconnect them + run lockfile GC BEFORE
    // allocating updated node names so canonical node keys (`ringo`, `nixpkgs`, ...) are reused.
    let mut forced_inputs: HashSet<String> = HashSet::new();
    for (input_name, decl) in &declared_inputs {
        let nested_prefix = format!("{input_name}/");
        if decl.follows.is_none()
            && (options.recreate_lock_file
                || options.update_inputs.iter().any(|u| u == input_name)
                || options.override_inputs.contains_key(input_name)
                || options
                    .override_inputs
                    .keys()
                    .any(|k| k.starts_with(&nested_prefix)))
        {
            forced_inputs.insert(input_name.clone());
        }
    }
    let mut preserved_specs: HashMap<
        String,
        (BTreeMap<String, JsonValue>, Option<BTreeMap<String, JsonValue>>),
    > = HashMap::new();
    if !options.recreate_lock_file {
        for input_name in &forced_inputs {
            let direct_update = options.update_inputs.iter().any(|u| u == input_name)
                || options.override_inputs.contains_key(input_name);
            if !direct_update
                && let Ok(old_key) = lock_file.resolve_input(&lock_file.root, input_name)
                && let Some(old_node) = lock_file.nodes.get(&old_key)
                && let Some(ref locked) = old_node.locked
            {
                preserved_specs.insert(
                    input_name.clone(),
                    (locked.clone(), old_node.original.clone()),
                );
            }
        }
    }
    if let Some(root_node) = lock_file.nodes.get_mut(&lock_file.root) {
        let mut removed = false;
        let stale_keys: Vec<String> = root_node
            .inputs
            .keys()
            .filter(|k| {
                !declared_inputs.contains_key(*k) || forced_inputs.contains(*k)
            })
            .cloned()
            .collect();
        for k in stale_keys {
            root_node.inputs.remove(&k);
            removed = true;
        }
        if removed {
            lock_modified = true;
        }
    }
    if lock_modified && !options.recreate_lock_file {
        lock_file.gc_unreachable();
    }

    // First pass: resolve direct (non-follows) inputs of root and recursively lock their child inputs
    let root_path_prefix: Vec<String> = Vec::new();
    let mut recursion_guard: HashSet<String> = HashSet::new();
    recursion_guard.insert(source_info.out_path.to_absolute_path());

    for (input_name, decl) in &declared_inputs {
        if decl.follows.is_some() {
            continue;
        }
        let force_update = forced_inputs.contains(input_name);

        let existing_node_key = if !force_update {
            lock_file
                .resolve_input(&lock_file.root, input_name)
                .ok()
        } else {
            None
        };

        let (node_key, input_source) = if let Some(ref key) = existing_node_key
            && let Some(locked_node) = lock_file.nodes.get(key)
            && let Some(ref locked_spec) = locked_node.locked
        {
            let info = io
                .tokio_handle
                .block_on(fetch_tree_spec(&io, locked_spec, &registry))?;
            (key.clone(), info)
        } else {
            let (orig_spec, preserved_locked) =
                if let Some(override_ref) = options.override_inputs.get(input_name) {
                    (
                        parse_flake_ref_to_attrs(override_ref, local_dir.as_deref())?,
                        None,
                    )
                } else if let Some((locked_spec, orig_opt)) = preserved_specs.get(input_name) {
                    (
                        orig_opt.clone().unwrap_or_else(|| locked_spec.clone()),
                        Some(locked_spec),
                    )
                } else if let Some(ref url) = decl.url {
                    (parse_flake_ref_to_attrs(url, local_dir.as_deref())?, None)
                } else if let Some(ref explicit) = decl.attrs {
                    (explicit.clone(), None)
                } else {
                    // Default to indirect registry lookup by input name (e.g. `inputs.nixpkgs = {};`)
                    let mut m = BTreeMap::new();
                    m.insert("type".into(), JsonValue::String("indirect".into()));
                    m.insert("id".into(), JsonValue::String(input_name.clone()));
                    (m, None)
                };

            let fetch_spec = preserved_locked.unwrap_or(&orig_spec);
            let info = io
                .tokio_handle
                .block_on(fetch_tree_spec(&io, fetch_spec, &registry))?;

            let node_key = lock_file.allocate_node_name(input_name);
            let mut node = LockNode {
                flake: if decl.is_flake { None } else { Some(false) },
                inputs: BTreeMap::new(),
                locked: Some(info.locked_attrs.clone()),
                original: Some(orig_spec),
            };
            for (sub_k, sub_follows) in &decl.nested_follows {
                node.inputs
                    .insert(sub_k.clone(), InputSpec::Follows(sub_follows.clone()));
            }
            lock_file.nodes.insert(node_key.clone(), node);
            if let Some(root_node) = lock_file.nodes.get_mut(&lock_file.root) {
                root_node
                    .inputs
                    .insert(input_name.clone(), InputSpec::Direct(node_key.clone()));
            }

            if decl.is_flake {
                let mut edge_path = root_path_prefix.clone();
                edge_path.push(input_name.clone());
                lock_child_flake(
                    Rc::clone(&io),
                    &registry,
                    options.impure,
                    &mut lock_file,
                    &node_key,
                    &info,
                    &edge_path,
                    &decl.nested_follows,
                    &options.override_inputs,
                    local_dir.as_deref(),
                    &mut fetched_nodes,
                    &mut recursion_guard,
                )?;
            }

            lock_modified = true;
            (node_key, info)
        };

        fetched_nodes.insert(node_key, (input_source, decl.is_flake));
    }

    // Second pass: record top-level `follows` inputs in lock_file
    for (input_name, decl) in &declared_inputs {
        if let Some(ref follows_path) = decl.follows
            && let Some(root_node) = lock_file.nodes.get_mut(&lock_file.root)
        {
            let spec = InputSpec::Follows(follows_path.clone());
            if root_node.inputs.get(input_name) != Some(&spec) {
                root_node.inputs.insert(input_name.clone(), spec);
                lock_modified = true;
            }
        }
    }

    if lock_modified {
        lock_file.gc_unreachable();
    }

    // Ensure every node referenced in lock_file (including transitive inputs of locked flakes) is fetched
    let all_node_keys: Vec<String> = lock_file
        .nodes
        .keys()
        .filter(|k| *k != &lock_file.root)
        .cloned()
        .collect();
    for key in all_node_keys {
        if !fetched_nodes.contains_key(&key)
            && let Some(node) = lock_file.nodes.get(&key)
            && let Some(ref locked_spec) = node.locked
        {
            let info = io
                .tokio_handle
                .block_on(fetch_tree_spec(&io, locked_spec, &registry))?;
            fetched_nodes.insert(key, (info, node.is_flake()));
        }
    }

    // Optionally persist updated `flake.lock` if requested and we have a writable local flake directory.
    if options.write_lock_file
        && lock_modified
        && let Some(ref dir) = local_dir
    {
        let mut lock_path = dir.clone();
        if let Some(ref d) = source_info.subdir {
            lock_path.push(d.trim_start_matches('/'));
        }
        lock_path.push("flake.lock");
        lock_file.write_to_file(&lock_path)?;
    }

    // Build a single Nix expression that ties the `self` and transitive input knots lazily,
    // matching C++ Nix's exact flake evaluation semantics!
    let eval_expr = build_flake_eval_expression(&source_info, &lock_file, &fetched_nodes)?;

    Ok(ResolvedFlake {
        eval_expr,
        flake_nix_path,
        source_info,
        lock_file,
        description,
        local_dir,
    })
}

/// Recursively lock a child flake node's inputs by adopting its bundled `flake.lock`
/// (with `follows` path rebasing and nested `--override-input` support) and/or locking any
/// declared inputs not yet locked.
#[allow(clippy::too_many_arguments)]
fn lock_child_flake(
    io: Rc<SnixStoreIO>,
    registry: &FlakeRegistry,
    impure: bool,
    parent_lock: &mut LockFile,
    parent_node_key: &str,
    child_source: &FlakeSourceInfo,
    edge_path_from_root: &[String],
    nested_follows: &BTreeMap<String, Vec<String>>,
    override_inputs: &BTreeMap<String, String>,
    root_local_dir: Option<&Path>,
    fetched_nodes: &mut BTreeMap<String, (FlakeSourceInfo, bool)>,
    recursion_guard: &mut HashSet<String>,
) -> io::Result<()> {
    let mut child_flake_nix = PathBuf::from(child_source.out_path.to_absolute_path());
    if let Some(ref d) = child_source.subdir {
        child_flake_nix.push(d.trim_start_matches('/'));
    }
    child_flake_nix.push("flake.nix");

    let child_lock_opt = read_flake_file(&io, child_source, "flake.lock")
        .ok()
        .and_then(|txt| LockFile::from_json_str(&txt).ok());

    let edge_prefix = edge_path_from_root.join("/");
    let mut adopted_inputs: HashSet<String> = HashSet::new();
    if let Some(ref child_lock) = child_lock_opt {
        let mut key_map: HashMap<String, String> = HashMap::new();
        if let Some(child_root) = child_lock.nodes.get(&child_lock.root) {
            for (sub_name, sub_spec) in &child_root.inputs {
                let full_input_path = format!("{edge_prefix}/{sub_name}");
                let nested_sub_prefix = format!("{full_input_path}/");
                let has_override = override_inputs.contains_key(&full_input_path)
                    || override_inputs
                        .keys()
                        .any(|k| k.starts_with(&nested_sub_prefix));
                if has_override {
                    continue;
                }
                adopted_inputs.insert(sub_name.clone());
                // Explicit `inputs.<parent>.inputs.<sub_name>.follows` overrides child's lock entry
                if nested_follows.contains_key(sub_name) {
                    continue;
                }
                let mapped_spec = match sub_spec {
                    InputSpec::Follows(path) => {
                        let mut rebased = edge_path_from_root.to_vec();
                        rebased.extend(path.iter().cloned());
                        InputSpec::Follows(rebased)
                    }
                    InputSpec::Direct(child_target) => {
                        let new_target = adopt_child_node_recursive(
                            parent_lock,
                            child_lock,
                            child_target,
                            sub_name,
                            edge_path_from_root,
                            &mut key_map,
                        );
                        InputSpec::Direct(new_target)
                    }
                };
                if let Some(pnode) = parent_lock.nodes.get_mut(parent_node_key) {
                    pnode.inputs.insert(sub_name.clone(), mapped_spec);
                }
            }
        }
    }

    // Also inspect child flake's `flake.nix` to lock any inputs not covered by `child_lock`
    // or overridden via `--override-input <parent>/<child> ...`.
    let child_store_str = child_source.out_path.to_absolute_path();
    let child_declared = parse_declared_inputs(Rc::clone(&io), &child_flake_nix, impure).ok();
    if let Some((_desc, declared)) = child_declared {
        let child_base_dir = child_flake_nix.parent().map(Path::to_path_buf);
        for (sub_name, decl) in declared {
            let full_input_path = format!("{edge_prefix}/{sub_name}");
            let override_ref = override_inputs.get(&full_input_path);
            if adopted_inputs.contains(&sub_name)
                || (override_ref.is_none() && nested_follows.contains_key(&sub_name))
            {
                continue;
            }
            if override_ref.is_none()
                && let Some(ref fpath) = decl.follows
            {
                let mut rebased = edge_path_from_root.to_vec();
                rebased.extend(fpath.iter().cloned());
                if let Some(pnode) = parent_lock.nodes.get_mut(parent_node_key) {
                    pnode.inputs.insert(sub_name, InputSpec::Follows(rebased));
                }
                continue;
            }

            let orig_spec = if let Some(ov) = override_ref {
                parse_flake_ref_to_attrs(ov, root_local_dir)?
            } else if let Some(ref url) = decl.url {
                parse_flake_ref_to_attrs(url, child_base_dir.as_deref())?
            } else if let Some(ref explicit) = decl.attrs {
                explicit.clone()
            } else {
                let mut m = BTreeMap::new();
                m.insert("type".into(), JsonValue::String("indirect".into()));
                m.insert("id".into(), JsonValue::String(sub_name.clone()));
                m
            };

            let sub_info = io
                .tokio_handle
                .block_on(fetch_tree_spec(&io, &orig_spec, registry))?;
            let sub_key = parent_lock.allocate_node_name(&sub_name);
            let mut sub_node = LockNode {
                flake: if decl.is_flake { None } else { Some(false) },
                inputs: BTreeMap::new(),
                locked: Some(sub_info.locked_attrs.clone()),
                original: Some(orig_spec),
            };
            for (k, fpath) in &decl.nested_follows {
                let mut rebased = edge_path_from_root.to_vec();
                rebased.extend(fpath.iter().cloned());
                sub_node.inputs.insert(k.clone(), InputSpec::Follows(rebased));
            }
            parent_lock.nodes.insert(sub_key.clone(), sub_node);
            if let Some(pnode) = parent_lock.nodes.get_mut(parent_node_key) {
                pnode
                    .inputs
                    .insert(sub_name.clone(), InputSpec::Direct(sub_key.clone()));
            }
            fetched_nodes.insert(sub_key.clone(), (sub_info.clone(), decl.is_flake));

            let sub_store_str = sub_info.out_path.to_absolute_path();
            if decl.is_flake && recursion_guard.insert(sub_store_str.clone()) {
                let mut sub_edge_path = edge_path_from_root.to_vec();
                sub_edge_path.push(sub_name);
                lock_child_flake(
                    Rc::clone(&io),
                    registry,
                    impure,
                    parent_lock,
                    &sub_key,
                    &sub_info,
                    &sub_edge_path,
                    &decl.nested_follows,
                    override_inputs,
                    root_local_dir,
                    fetched_nodes,
                    recursion_guard,
                )?;
            }
        }
    }
    let _ = child_store_str;
    Ok(())
}

/// Deep-copy `child_key` and its transitive closure from `child_lock` into `parent_lock`,
/// allocating non-colliding node names and rebasing any `follows` paths by `edge_path_from_root`.
fn adopt_child_node_recursive(
    parent_lock: &mut LockFile,
    child_lock: &LockFile,
    child_key: &str,
    preferred_name: &str,
    edge_path_from_root: &[String],
    key_map: &mut HashMap<String, String>,
) -> String {
    if let Some(existing) = key_map.get(child_key) {
        return existing.clone();
    }

    let base_pref = if preferred_name.is_empty() {
        child_key
    } else {
        preferred_name
    };
    let assigned_key = parent_lock.allocate_node_name(base_pref);
    key_map.insert(child_key.to_string(), assigned_key.clone());

    let Some(orig_node) = child_lock.nodes.get(child_key) else {
        parent_lock
            .nodes
            .insert(assigned_key.clone(), LockNode::default());
        return assigned_key;
    };

    // Reserve key before descending into children so allocations never collide
    parent_lock.nodes.insert(
        assigned_key.clone(),
        LockNode {
            flake: orig_node.flake,
            inputs: BTreeMap::new(),
            locked: orig_node.locked.clone(),
            original: orig_node.original.clone(),
        },
    );

    let mut remapped_inputs = BTreeMap::new();
    for (sub_k, sub_spec) in &orig_node.inputs {
        let mapped = match sub_spec {
            InputSpec::Follows(path) => {
                let mut rebased = edge_path_from_root.to_vec();
                rebased.extend(path.iter().cloned());
                InputSpec::Follows(rebased)
            }
            InputSpec::Direct(target) => {
                let mapped_target = adopt_child_node_recursive(
                    parent_lock,
                    child_lock,
                    target,
                    sub_k,
                    edge_path_from_root,
                    key_map,
                );
                InputSpec::Direct(mapped_target)
            }
        };
        remapped_inputs.insert(sub_k.clone(), mapped);
    }

    if let Some(slot) = parent_lock.nodes.get_mut(&assigned_key) {
        slot.inputs = remapped_inputs;
    }
    assigned_key
}

/// Evaluate a Nix flake end-to-end (fetching, reading/updating `flake.lock`, resolving inputs
/// and `follows`, and calling `outputs` with a lazily tied `self`!).
pub fn eval_flake(
    io: Rc<SnixStoreIO>,
    flake_ref_str: &str,
    options: &FlakeEvalOptions,
) -> io::Result<EvaluatedFlake> {
    let resolved = resolve_flake_graph(Rc::clone(&io), flake_ref_str, options)?;
    let value = eval_with_store_io(
        io,
        &resolved.eval_expr,
        resolved.flake_nix_path.parent().map(Path::to_path_buf),
        options.impure,
        false,
    )?;

    Ok(EvaluatedFlake {
        value,
        eval_expr: resolved.eval_expr,
        flake_nix_path: resolved.flake_nix_path,
        source_info: resolved.source_info,
        lock_file: resolved.lock_file,
        description: resolved.description,
        local_dir: resolved.local_dir,
    })
}

/// Evaluate a Nix expression referencing the resolved flake bound as `flake` inside a single VM
/// (e.g. `flake.packages.x86_64-linux.default`), ensuring all lazy thunks share the same live `GlobalsMap`.
pub fn eval_flake_expr(
    io: Rc<SnixStoreIO>,
    resolved: &ResolvedFlake,
    selector_expr: &str,
    impure: bool,
    strict: bool,
) -> io::Result<Value> {
    let combined = format!(
        "let flake = (\n{}\n); in (\n{}\n)",
        resolved.eval_expr, selector_expr
    );
    eval_with_store_io(
        io,
        &combined,
        resolved.flake_nix_path.parent().map(Path::to_path_buf),
        impure,
        strict,
    )
}

/// Generate a pure Nix expression that evaluates the entire flake graph (with lazy `self` knot-tying
/// and exact `sourceInfo`, `inputs`, `outputs`, `_type = "flake"` structure for every node).
fn build_flake_eval_expression(
    root_source: &FlakeSourceInfo,
    lock_file: &LockFile,
    fetched_nodes: &BTreeMap<String, (FlakeSourceInfo, bool)>,
) -> io::Result<String> {
    let mut expr = String::from("let\n");

    let emit_source_info = |info: &FlakeSourceInfo| -> String {
        let mut fields = vec![
            format!(
                "outPath = builtins.storePath {};",
                serde_json::to_string(&info.out_path.to_absolute_path()).unwrap()
            ),
            format!("narHash = {};", serde_json::to_string(&info.nar_hash_sri).unwrap()),
            format!("lastModified = {};", info.last_modified),
            format!(
                "lastModifiedDate = {};",
                serde_json::to_string(&info.last_modified_date).unwrap()
            ),
        ];
        if info.subdir.is_some() {
            fields[0] = format!(
                "outPath = \"${{builtins.storePath {}}}/{}\";",
                serde_json::to_string(&info.out_path.to_absolute_path()).unwrap(),
                info.subdir.as_deref().unwrap_or("").trim_start_matches('/')
            );
        }
        if let Some(ref rev) = info.rev {
            fields.push(format!("rev = {};", serde_json::to_string(rev).unwrap()));
        }
        if let Some(ref sr) = info.short_rev {
            fields.push(format!("shortRev = {};", serde_json::to_string(sr).unwrap()));
        }
        if let Some(rc) = info.rev_count {
            fields.push(format!("revCount = {rc};"));
        }
        if let Some(sub) = info.submodules {
            fields.push(format!("submodules = {sub};"));
        }
        format!("{{ {} }}", fields.join(" "))
    };

    // Define each non-root node in `nodes`
    expr.push_str("  __nodes = {\n");
    for (node_key, (info, is_flake)) in fetched_nodes {
        let src_nix = emit_source_info(info);
        let escaped_key = serde_json::to_string(node_key).unwrap();
        let node_lock = lock_file.nodes.get(node_key);

        let mut input_bindings = Vec::new();
        if let Some(nl) = node_lock {
            for input_name in nl.inputs.keys() {
                if let Ok(target) = lock_file.resolve_input(node_key, input_name) {
                    input_bindings.push(format!(
                        "{} = __nodes.{};",
                        serde_json::to_string(input_name).unwrap(),
                        serde_json::to_string(&target).unwrap()
                    ));
                }
            }
        }

        if *is_flake {
            expr.push_str(&format!(
                r#"    {escaped_key} = let
      sourceInfo = {src_nix};
      flake = import "${{sourceInfo.outPath}}/flake.nix";
      inputs = {{ {inputs} }};
      outputs = flake.outputs (inputs // {{ self = result; }});
      result = outputs // sourceInfo // {{
        inherit inputs outputs sourceInfo;
        _type = "flake";
      }};
    in result;
"#,
                inputs = input_bindings.join(" ")
            ));
        } else {
            expr.push_str(&format!(
                "    {escaped_key} = {src_nix};\n"
            ));
        }
    }
    expr.push_str("  };\n");

    // Define root flake with lazy `self` knot
    let root_src_nix = emit_source_info(root_source);
    let mut root_inputs = Vec::new();
    if let Some(root_node) = lock_file.nodes.get(&lock_file.root) {
        for input_name in root_node.inputs.keys() {
            if let Ok(target) = lock_file.resolve_input(&lock_file.root, input_name) {
                root_inputs.push(format!(
                    "{} = __nodes.{};",
                    serde_json::to_string(input_name).unwrap(),
                    serde_json::to_string(&target).unwrap()
                ));
            }
        }
    }

    expr.push_str(&format!(
        r#"  __root_sourceInfo = {root_src_nix};
  __root_flake = import "${{__root_sourceInfo.outPath}}/flake.nix";
  __root_inputs = {{ {root_inputs} }};
  __root_outputs = __root_flake.outputs (__root_inputs // {{ self = __root_self; }});
  __root_self = __root_outputs // __root_sourceInfo // {{
    inputs = __root_inputs;
    outputs = __root_outputs;
    sourceInfo = __root_sourceInfo;
    _type = "flake";
  }};
in __root_self
"#,
        root_inputs = root_inputs.join(" ")
    ));

    Ok(expr)
}
