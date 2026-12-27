//! Contains builtins that fetch paths from the Internet, or local filesystem.

use super::utils::select_string;
use crate::snix_store_io::SnixStoreIO;
use nix_compat::nixhash::{HashAlgo, NixHash};
use nix_compat::store_path::StorePathNameBuf;
use snix_build_glue::fetchers::FetcherError;
use snix_eval::builtin_macros::builtins;
use snix_eval::generators::Gen;
use snix_eval::generators::GenCo;
use snix_eval::{CatchableErrorKind, ErrorKind, Value, try_cek};
use std::{rc::Rc, sync::Arc};
use url::Url;

// Used as a return type for extract_fetch_args, which is sharing some
// parsing code between the fetchurl and fetchTarball builtins.
struct NixFetchArgs {
    url: Url,
    name: Option<StorePathNameBuf>,
    sha256: Option<[u8; 32]>,
}

// `fetchurl` and `fetchTarball` accept a single argument, which can either be the URL (as string),
// or an attrset, where `url`, `sha256` and `name` keys are allowed.
async fn extract_fetch_args(
    co: &GenCo,
    args: Value,
) -> Result<Result<NixFetchArgs, CatchableErrorKind>, ErrorKind> {
    if let Ok(url_str) = args.to_str() {
        // Get the raw bytes, not the ToString repr.
        let url_str =
            String::from_utf8(url_str.as_bytes().to_vec()).map_err(|_| ErrorKind::Utf8)?;

        // Parse the URL.
        let url = Url::parse(&url_str).map_err(|e| ErrorKind::SnixError(Arc::from(e)))?;

        return Ok(Ok(NixFetchArgs {
            url,
            name: None,
            sha256: None,
        }));
    }

    let attrs = args.to_attrs().map_err(|_| ErrorKind::TypeError {
        expected: "attribute set or contextless string",
        actual: args.type_of(),
    })?;

    // Reject disallowed attrset keys, to match Nix' behaviour.
    // We complain about the first unexpected key we find in the list.
    const VALID_KEYS: [&[u8]; 3] = [b"url", b"name", b"sha256"];
    if let Some(first_invalid_key) = attrs.keys().find(|k| !&VALID_KEYS.contains(&k.as_bytes())) {
        return Err(ErrorKind::UnexpectedArgumentBuiltin(
            first_invalid_key.clone(),
        ));
    }

    let url_str = try_cek!(select_string(co, &attrs, "url").await?)
        .ok_or_else(|| ErrorKind::AttributeNotFound { name: "url".into() })?;
    let name = try_cek!(select_string(co, &attrs, "name").await?);
    let name = name
        .map(|n| n.parse::<StorePathNameBuf>())
        .transpose()
        .map_err(|e| ErrorKind::SnixError(Arc::from(FetcherError::StorePath(e))))?;
    let sha256_str = try_cek!(select_string(co, &attrs, "sha256").await?);

    Ok(Ok(NixFetchArgs {
        url: Url::parse(&url_str).map_err(|e| ErrorKind::SnixError(Arc::from(e)))?,
        name,
        // parse the sha256 string into a digest, and bail out if it's not sha256.
        sha256: sha256_str
            .map(
                |sha256_str| match NixHash::from_str(&sha256_str, Some(HashAlgo::Sha256)) {
                    Ok(NixHash::Sha256(digest)) => Ok(digest),
                    _ => Err(ErrorKind::InvalidHash(sha256_str)),
                },
            )
            .transpose()?,
    }))
}

#[allow(unused_variables)] // for the `state` arg, for now
#[builtins(state = "Rc<SnixStoreIO>")]
pub(crate) mod fetcher_builtins {
    use bstr::ByteSlice;
    use nix_compat::{nixhash::NixHash, store_path::StorePathNameBuf};
    use snix_build_glue::fetchers::Fetch;
    use snix_eval::{NixContext, NixString, try_cek_to_value};
    use std::collections::BTreeMap;

    use super::*;

    /// Attempts to mimic `nix::libutil::baseNameOf`
    fn url_basename(url: &Url) -> &str {
        let s = url.path().trim_end_matches('/');

        match s.rsplit_once('/') {
            None => url.host_str().unwrap_or_default(),
            Some((_, basename)) => basename,
        }
    }

    /// Consumes a fetch.
    /// If there is enough info to calculate the store path without fetching,
    /// queue the fetch to be fetched lazily, and return the store path.
    /// If there's not enough info to calculate it, do the fetch now, and then
    /// return the store path.
    /// Note the builtins.typeof of fetchurl and fetchTarball are *not* "path", but "string",
    /// to stay bug-compatible with Nix.
    fn fetch_lazy(
        state: Rc<SnixStoreIO>,
        name: StorePathNameBuf,
        fetch: Fetch,
    ) -> Result<Value, ErrorKind> {
        let store_path = match fetch.store_path(&name) {
            Some(store_path) => {
                // Move the fetch to KnownPaths, so it can be actually fetched later.
                let sp = state.scheduler.known_paths.write().add_fetch(fetch, &name);

                debug_assert_eq!(
                    sp, store_path,
                    "calculated store path by KnownPaths should match"
                );
                sp
            }
            None => {
                // If we don't have enough info, do the fetch now.
                let (store_path, _path_info) = state
                    .tokio_handle
                    .block_on(async {
                        state
                            .scheduler
                            .fetcher
                            .ingest_and_persist_metadata(&name, fetch)
                            .await
                    })
                    .map_err(|e| ErrorKind::SnixError(Arc::from(e)))?;

                store_path
            }
        };

        let s = store_path.to_absolute_path();

        // Emit the calculated Store Path, which needs to have context.
        let context = NixContext::new().append(snix_eval::NixContextElement::Plain(s.clone()));
        Ok(Value::String(NixString::new_context_from(context, s)))
    }

    #[builtin("fetchurl")]
    async fn builtin_fetchurl(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        args: Value,
    ) -> Result<Value, ErrorKind> {
        let args = try_cek_to_value!(extract_fetch_args(&co, args).await?);

        // Derive the name from the URL basename if not set explicitly.
        let name = args
            .name
            .map_or_else(|| url_basename(&args.url).parse::<StorePathNameBuf>(), Ok)
            .map_err(|e| ErrorKind::SnixError(Arc::from(FetcherError::StorePath(e))))?;

        fetch_lazy(
            state,
            name,
            Fetch::URL {
                url: args.url,
                exp_hash: args.sha256.map(NixHash::Sha256),
            },
        )
    }

    #[builtin("fetchTarball")]
    async fn builtin_fetch_tarball(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        args: Value,
    ) -> Result<Value, ErrorKind> {
        let args = try_cek_to_value!(extract_fetch_args(&co, args).await?);

        // Name defaults to "source" if not set explicitly.
        let name = args.name.unwrap_or_default();

        fetch_lazy(
            state,
            name,
            Fetch::Tarball {
                url: args.url,
                exp_nar_sha256: args.sha256,
            },
        )
    }

    #[builtin("fetchGit")]
    async fn builtin_fetch_git(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        args: Value,
    ) -> Result<Value, ErrorKind> {
        let (url, name, rev, r#ref, submodules, shallow, all_refs, export_ignore, nar_hash) =
            if let Value::Path(p) = &args {
                (
                    p.to_string_lossy().into_owned(),
                    StorePathNameBuf::default(),
                    None,
                    None,
                    false,
                    false,
                    false,
                    false,
                    None,
                )
            } else if let Ok(url_str) = args.to_str() {
                (
                    url_str.to_str()?.to_owned(),
                    StorePathNameBuf::default(),
                    None,
                    None,
                    false,
                    false,
                    false,
                    false,
                    None,
                )
            } else {
                let attrs = args.to_attrs().map_err(|_| ErrorKind::TypeError {
                    expected: "attribute set, path, or contextless string",
                    actual: args.type_of(),
                })?;

                let url_val = match attrs.select("url") {
                    Some(v) => {
                        let forced = snix_eval::generators::request_force(&co, v.clone()).await;
                        if forced.is_catchable() {
                            return Ok(forced);
                        }
                        if let Value::Path(p) = forced {
                            p.to_string_lossy().into_owned()
                        } else {
                            let s = forced.to_str()?;
                            s.to_str()?.to_owned()
                        }
                    }
                    None => return Err(ErrorKind::AttributeNotFound { name: "url".into() }),
                };
                let name = match try_cek_to_value!(select_string(&co, &attrs, "name").await?) {
                    Some(n) => n
                        .parse::<StorePathNameBuf>()
                        .map_err(|e| ErrorKind::SnixError(Arc::from(FetcherError::StorePath(e))))?,
                    None => StorePathNameBuf::default(),
                };
                let rev = try_cek_to_value!(select_string(&co, &attrs, "rev").await?);
                let r#ref = try_cek_to_value!(select_string(&co, &attrs, "ref").await?);
                let select_bool = async |key: &str| -> Result<bool, ErrorKind> {
                    match attrs.select(key) {
                        Some(v) => snix_eval::generators::request_force(&co, v.clone())
                            .await
                            .as_bool(),
                        None => Ok(false),
                    }
                };
                let submodules = select_bool("submodules").await?;
                let shallow = select_bool("shallow").await?;
                let all_refs = select_bool("allRefs").await?;
                let export_ignore = select_bool("exportIgnore").await?;
                let nar_hash = match try_cek_to_value!(select_string(&co, &attrs, "narHash").await?)
                {
                    Some(h) => match NixHash::from_str(&h, Some(HashAlgo::Sha256)) {
                        Ok(NixHash::Sha256(d)) => Some(d),
                        _ => return Err(ErrorKind::InvalidHash(h)),
                    },
                    None => None,
                };
                (
                    url_val,
                    name,
                    rev,
                    r#ref,
                    submodules,
                    shallow,
                    all_refs,
                    export_ignore,
                    nar_hash,
                )
            };

        let git_args = snix_build_glue::fetchers::GitFetchArgs {
            url,
            rev,
            r#ref,
            submodules,
            shallow,
            all_refs,
            export_ignore,
            exp_nar_sha256: nar_hash,
        };

        let res = state
            .tokio_handle
            .block_on(state.scheduler.fetcher.fetch_git(name.as_name(), &git_args))
            .map_err(|e| ErrorKind::SnixError(Arc::from(e)))?;

        let out_path_str = res.store_path.to_absolute_path();
        let ctx = NixContext::new().append(snix_eval::NixContextElement::Plain(
            out_path_str.clone(),
        ));
        let nar_hash_sri = NixHash::Sha256(res.path_info.nar_sha256).to_sri_string();

        let mut out = BTreeMap::new();
        out.insert(
            "outPath".into(),
            Value::String(NixString::new_context_from(ctx, out_path_str)),
        );
        out.insert("rev".into(), Value::from(res.rev));
        out.insert("shortRev".into(), Value::from(res.short_rev));
        out.insert("revCount".into(), Value::Integer(res.rev_count));
        out.insert("lastModified".into(), Value::Integer(res.last_modified));
        out.insert(
            "lastModifiedDate".into(),
            Value::from(res.last_modified_date),
        );
        out.insert("submodules".into(), Value::Bool(res.submodules));
        out.insert("narHash".into(), Value::from(nar_hash_sri));
        Ok(Value::Attrs(out.into()))
    }

    #[builtin("fetchMercurial")]
    async fn builtin_fetch_mercurial(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        args: Value,
    ) -> Result<Value, ErrorKind> {
        let url_str = if let Ok(s) = args.to_str() {
            s.to_str()?.to_owned()
        } else {
            let attrs = args.to_attrs()?;
            try_cek_to_value!(select_string(&co, &attrs, "url").await?)
                .ok_or_else(|| ErrorKind::AttributeNotFound { name: "url".into() })?
        };
        Err(ErrorKind::SnixError(Arc::new(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("hg executable required for builtins.fetchMercurial ({url_str})"),
        ))))
    }

    #[builtin("parseFlakeRef")]
    async fn builtin_parse_flake_ref(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        value: Value,
    ) -> Result<Value, ErrorKind> {
        let flake_ref = value.to_str()?;
        let flake_ref_str = flake_ref.to_str()?;

        let map = crate::flakes::parse_flake_ref_to_attrs(flake_ref_str, None)
            .map_err(|err| ErrorKind::SnixError(Arc::new(err)))?;

        Ok(json_map_to_nix_attrs(map))
    }

    #[builtin("flakeRefToString")]
    async fn builtin_flake_ref_to_string(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        value: Value,
    ) -> Result<Value, ErrorKind> {
        let attrs = value.to_attrs()?;
        let mut map = BTreeMap::new();
        for (k, v) in attrs.iter_sorted() {
            let forced = snix_eval::generators::request_force(&co, v.clone()).await;
            if forced.is_catchable() {
                return Ok(forced);
            }
            let (json_v, _) = forced.into_contextful_json(&co).await?;
            map.insert(k.to_str()?.to_owned(), json_v);
        }

        let uri = crate::flakes::flake_ref_attrs_to_string(&map)
            .map_err(|err| ErrorKind::SnixError(Arc::new(err)))?;
        Ok(Value::from(uri))
    }

    #[builtin("fetchTree")]
    async fn builtin_fetch_tree(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        args: Value,
    ) -> Result<Value, ErrorKind> {
        let spec = if let Ok(s) = args.to_str() {
            crate::flakes::parse_flake_ref_to_attrs(s.to_str()?, None)
                .map_err(|e| ErrorKind::SnixError(Arc::new(e)))?
        } else {
            let attrs = args.to_attrs().map_err(|_| ErrorKind::TypeError {
                expected: "attribute set or contextless string",
                actual: args.type_of(),
            })?;
            let mut map = BTreeMap::new();
            for (k, v) in attrs.iter_sorted() {
                let forced = snix_eval::generators::request_force(&co, v.clone()).await;
                if forced.is_catchable() {
                    return Ok(forced);
                }
                let (json_v, _) = forced.into_contextful_json(&co).await?;
                map.insert(k.to_str()?.to_owned(), json_v);
            }
            map
        };

        let registry = crate::flakes::registry::FlakeRegistry::load_default();
        let source_info = state
            .tokio_handle
            .block_on(crate::flakes::fetch_tree_spec(&state, &spec, &registry))
            .map_err(|e| ErrorKind::SnixError(Arc::new(e)))?;

        Ok(Value::Attrs(source_info.to_nix_attrs()))
    }

    #[builtin("fetchClosure")]
    async fn builtin_fetch_closure(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        args: Value,
    ) -> Result<Value, ErrorKind> {
        let attrs = args.to_attrs()?;
        let from_store_str = try_cek_to_value!(select_string(&co, &attrs, "fromStore").await?)
            .ok_or_else(|| ErrorKind::AttributeNotFound {
                name: "fromStore".into(),
            })?;
        let from_path_str = try_cek_to_value!(select_string(&co, &attrs, "fromPath").await?)
            .ok_or_else(|| ErrorKind::AttributeNotFound {
                name: "fromPath".into(),
            })?;

        let from_store = Url::parse(&from_store_str)
            .map_err(|e| ErrorKind::SnixError(Arc::from(e)))?;
        let root_path = nix_compat::store_path::StorePath::from_absolute_path(
            from_path_str.as_bytes(),
        )
        .map_err(|e| ErrorKind::SnixError(Arc::from(e)))?;

        let info = state
            .tokio_handle
            .block_on(state.scheduler.fetcher.fetch_closure_metadata(&from_store, &root_path))
            .map_err(|e| ErrorKind::SnixError(Arc::from(e)))?;

        let out = info.store_path.to_absolute_path();
        let ctx = NixContext::new().append(snix_eval::NixContextElement::Plain(out.clone()));
        Ok(Value::String(NixString::new_context_from(ctx, out)))
    }

    #[builtin("getFlake")]
    async fn builtin_get_flake(
        state: Rc<SnixStoreIO>,
        co: GenCo,
        flake_ref: Value,
    ) -> Result<Value, ErrorKind> {
        let s = flake_ref.to_str()?;
        let ref_str = s.to_str()?;
        let opts = crate::flakes::FlakeEvalOptions {
            write_lock_file: false,
            impure: true,
            ..Default::default()
        };
        let resolved = crate::flakes::resolve_flake_graph(Rc::clone(&state), ref_str, &opts)
            .map_err(|e| ErrorKind::SnixError(Arc::new(e)))?;
        let thunk = snix_eval::generators::request_compile_expr(
            &co,
            resolved.eval_expr,
            format!("<flake:{ref_str}>"),
            Some(resolved.flake_nix_path),
        )
        .await;
        Ok(snix_eval::generators::request_force(&co, thunk).await)
    }

    fn json_map_to_nix_attrs(map: BTreeMap<String, serde_json::Value>) -> Value {
        let mut attrs = BTreeMap::new();
        for (k, v) in map {
            let nix_v = match v {
                serde_json::Value::Null => Value::Null,
                serde_json::Value::Bool(b) => Value::Bool(b),
                serde_json::Value::Number(n) => {
                    if let Some(i) = n.as_i64() {
                        Value::Integer(i)
                    } else if let Some(f) = n.as_f64() {
                        Value::Float(f)
                    } else {
                        Value::Null
                    }
                }
                serde_json::Value::String(s) => Value::from(s),
                other => Value::from(other.to_string()),
            };
            attrs.insert(k.into(), nix_v);
        }
        Value::Attrs(attrs.into())
    }

    #[cfg(test)]
    mod tests {
        mod url_basename {
            use super::super::*;
            use rstest::rstest;

            #[rstest]
            #[case::empty_path("", "localhost")]
            #[case::path_on_root("/dir", "dir")]
            #[case::relative_path("dir/foo", "foo")]
            #[case::root_with_trailing_slash("/", "localhost")]
            #[case::root_with_many_trailing_slashes("///", "localhost")]
            #[case::trailing_slash("/dir/", "dir")]
            #[case::many_trailing_slashes("/dir//", "dir")]
            fn test_url_basename(#[case] url_path: &str, #[case] exp_basename: &str) {
                let mut url = Url::parse("http://localhost").expect("invalid url");
                url.set_path(url_path);
                assert_eq!(url_basename(&url), exp_basename);
            }
        }
    }
}
