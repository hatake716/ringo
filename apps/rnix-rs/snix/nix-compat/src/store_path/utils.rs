use std::collections::BTreeSet;
use std::fmt::Display;

use super::{StorePath, StorePathRef, current_store_dir, normalize_store_dir};
use crate::derivation::{OutputHashMode, OutputName};
use crate::nixhash::{CAHash, HashAlgo, NixHash, Sha256};
use crate::store_path::StorePathName;
use crate::{format_sha256, nixbase32};

/// compress_hash takes an arbitrarily long sequence of bytes (usually
/// a hash digest), and returns a sequence of bytes of length
/// OUTPUT_SIZE.
///
/// It's calculated by rotating through the bytes in the output buffer
/// (zero- initialized), and XOR'ing with each byte of the passed
/// input. It consumes 1 byte at a time, and XOR's it with the current
/// value in the output buffer.
///
/// This mimics equivalent functionality in C++ Nix.
pub fn compress_hash<const OUTPUT_SIZE: usize>(input: &[u8]) -> [u8; OUTPUT_SIZE] {
    let mut output = [0; OUTPUT_SIZE];

    for (ii, ch) in input.iter().enumerate() {
        output[ii % OUTPUT_SIZE] ^= ch;
    }

    output
}

/// This builds a store path, for a CAHash::Text type store path, using an explicit `store_dir`.
pub fn build_text_path_in<'r, 'name>(
    store_dir: &str,
    name: &'name StorePathName,
    content: impl AsRef<[u8]>,
    references: impl IntoIterator<Item = StorePathRef<'r>> + 'r,
) -> StorePathRef<'name> {
    build_text_path_from_content_digest_in(
        store_dir,
        name,
        Sha256::digest_bytes(content.as_ref()),
        references,
    )
}

/// This builds a store path, for a CAHash::Text type store path.
/// If you don't want to have to pass the entire contents,
/// you might want to use [build_text_path_from_content_digest] instead.
pub fn build_text_path<'r, 'name>(
    name: &'name StorePathName,
    content: impl AsRef<[u8]>,
    references: impl IntoIterator<Item = StorePathRef<'r>> + 'r,
) -> StorePathRef<'name> {
    build_text_path_from_content_digest(name, Sha256::digest_bytes(content.as_ref()), references)
}

/// This builds a store path, for a CAHash::Text type store path, using an explicit `store_dir`.
/// `references` are sorted and deduplicated automatically.
pub fn build_text_path_from_content_digest_in<'r, 'n>(
    store_dir: &str,
    name: &'n StorePathName,
    content_digest: impl Into<Sha256>,
    references: impl IntoIterator<Item = StorePathRef<'r>> + 'r,
) -> StorePathRef<'n> {
    let sorted_refs: BTreeSet<StorePathRef<'r>> = references.into_iter().collect();
    let ty = format_references("text", &sorted_refs, false, store_dir);

    build_store_path_from_fingerprint_parts_in(store_dir, ty, &content_digest.into(), name)
}

/// This builds a store path, for a CAHash::Text type store path.
/// `content_digest` needs to be the sha256 digest of the contents.
/// If you have the contents as a byte slice, you can also use [build_text_path].
pub fn build_text_path_from_content_digest<'r, 'n>(
    name: &'n StorePathName,
    content_digest: impl Into<Sha256>,
    references: impl IntoIterator<Item = StorePathRef<'r>> + 'r,
) -> StorePathRef<'n> {
    let store_dir = current_store_dir();
    build_text_path_from_content_digest_in(&store_dir, name, content_digest, references)
}

/// Builds a content-addressed store path using an explicit `store_dir`.
/// `references` are sorted and deduplicated automatically.
pub fn build_ca_path_in<'r, 'n>(
    store_dir: &str,
    name: &'n StorePathName,
    is_recursive: bool,
    hash: &NixHash,
    references: impl IntoIterator<Item = StorePathRef<'r>> + 'r,
    has_self_ref: bool,
) -> StorePathRef<'n> {
    let inner_digest = if let NixHash::Sha256(digest) = hash
        && is_recursive
    {
        Sha256::new(*digest)
    } else {
        fod_digest_in(
            store_dir,
            if is_recursive {
                OutputHashMode::Recursive
            } else {
                OutputHashMode::Flat
            },
            hash,
            None,
        )
    };

    if hash.algo() == HashAlgo::Sha256 && is_recursive {
        let sorted_refs: BTreeSet<StorePathRef<'r>> = references.into_iter().collect();
        build_store_path_from_fingerprint_parts_in(
            store_dir,
            format_references("source", &sorted_refs, has_self_ref, store_dir),
            &inner_digest,
            name,
        )
    } else {
        build_store_path_from_fingerprint_parts_in(store_dir, "output:out", &inner_digest, name)
    }
}

/// This builds a store path for a content-addressed path (used for fetches and FODs).
pub fn build_ca_path<'r, 'n>(
    name: &'n StorePathName,
    is_recursive: bool,
    hash: &NixHash,
    references: impl IntoIterator<Item = StorePathRef<'r>> + 'r,
    has_self_ref: bool,
) -> StorePathRef<'n> {
    let store_dir = current_store_dir();
    build_ca_path_in(&store_dir, name, is_recursive, hash, references, has_self_ref)
}

/// Builds a content-addressed store path for `CAHash::Git` under `store_dir`.
pub fn build_git_ca_path_in<'n>(
    store_dir: &str,
    name: &'n StorePathName,
    hash: &NixHash,
) -> StorePathRef<'n> {
    let inner_digest = fod_digest_in(store_dir, OutputHashMode::Git, hash, None);
    build_store_path_from_fingerprint_parts_in(store_dir, "output:out", &inner_digest, name)
}

/// Builds a content-addressed store path for `CAHash::Git` in the current logical store directory.
pub fn build_git_ca_path<'n>(name: &'n StorePathName, hash: &NixHash) -> StorePathRef<'n> {
    let store_dir = current_store_dir();
    build_git_ca_path_in(&store_dir, name, hash)
}

/// Builds a content-addressed store path for any [`CAHash`] under `store_dir`.
pub fn build_ca_path_for_cahash_in<'r, 'n>(
    store_dir: &str,
    name: &'n StorePathName,
    ca_hash: &CAHash,
    references: &BTreeSet<StorePathRef<'r>>,
    has_self_ref: bool,
) -> StorePathRef<'n> {
    match ca_hash {
        CAHash::Text(digest) => build_text_path_from_content_digest_in(
            store_dir,
            name,
            *digest,
            references.iter().copied(),
        ),
        CAHash::Flat(hash) => {
            build_ca_path_in(store_dir, name, false, hash, references.iter().copied(), has_self_ref)
        }
        CAHash::Nar(hash) => {
            build_ca_path_in(store_dir, name, true, hash, references.iter().copied(), has_self_ref)
        }
        CAHash::Git(hash) => build_git_ca_path_in(store_dir, name, hash),
    }
}

/// Verify that `expected` matches the content-addressed store path derived from `ca_hash` and
/// `references` (automatically separating any self-reference to `expected`).
pub fn verify_ca_path_in(
    store_dir: &str,
    expected: StorePathRef<'_>,
    ca_hash: &CAHash,
    references: &[StorePath],
) -> bool {
    let mut other_refs = BTreeSet::new();
    let mut has_self_ref = false;
    for r in references {
        let rr = r.as_ref();
        if rr == expected {
            has_self_ref = true;
        } else {
            other_refs.insert(rr);
        }
    }
    if matches!(ca_hash, CAHash::Text(_)) && has_self_ref {
        return false;
    }
    let computed =
        build_ca_path_for_cahash_in(store_dir, expected.name(), ca_hash, &other_refs, has_self_ref);
    computed == expected
}

/// Builds an input-addressed store path using an explicit `store_dir`.
pub fn build_output_path_in<'n>(
    store_dir: &str,
    name: &'n StorePathName,
    hash_derivation_modulo: &Sha256,
    output_name: &OutputName,
) -> StorePathRef<'n> {
    build_store_path_from_fingerprint_parts_in(
        store_dir,
        format_args!("output:{output_name}"),
        hash_derivation_modulo,
        name,
    )
}

/// Builds an input-addressed store path.
///
/// Input-addresed store paths are always derivation outputs, the "input" in question is the
/// derivation and its closure.
pub fn build_output_path<'n>(
    name: &'n StorePathName,
    hash_derivation_modulo: &Sha256,
    output_name: &OutputName,
) -> StorePathRef<'n> {
    let store_dir = current_store_dir();
    build_output_path_in(&store_dir, name, hash_derivation_modulo, output_name)
}

/// This builds a store path from fingerprint parts under `store_dir`.
fn build_store_path_from_fingerprint_parts_in<'n>(
    store_dir: &str,
    ty: impl Display,
    inner_digest: &Sha256,
    name: &'n StorePathName,
) -> StorePathRef<'n> {
    let norm_store_dir = normalize_store_dir(store_dir);
    let fingerprint_hash =
        format_sha256!("{ty}:sha256:{inner_digest:x}:{norm_store_dir}:{name}");
    // name validation happens in here.
    StorePathRef::from_name_and_digest_fixed(name, compress_hash(&fingerprint_hash))
}

pub(crate) fn fod_digest_in(
    store_dir: &str,
    mode: OutputHashMode,
    hash: &NixHash,
    out_output_path: Option<StorePathRef<'_>>,
) -> Sha256 {
    let absolute_sp_optional = std::fmt::from_fn(|f| {
        if let Some(sp) = &out_output_path {
            write!(f, "{}", sp.to_absolute_path_in(store_dir))?
        }
        Ok(())
    });

    format_sha256!(
        "fixed:out:{}{}:{}",
        mode.as_mode_prefix(),
        hash.as_nix_lowerhex_string_fmt(),
        absolute_sp_optional
    )
}

/// This contains the Nix logic to create "reference strings", used for the
/// output path calculation of ca paths and text paths.
fn format_references<'a>(
    ty: &'a str,
    references: &'a BTreeSet<StorePathRef<'a>>,
    has_self_ref: bool,
    store_dir: &'a str,
) -> impl Display + 'a {
    struct ReferencesFormatter<'a> {
        ty: &'a str,
        references: &'a BTreeSet<StorePathRef<'a>>,
        has_self_ref: bool,
        store_dir: &'a str,
    }

    impl Display for ReferencesFormatter<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.ty)?;
            for reference in self.references {
                write!(f, ":{}", reference.to_absolute_path_in(self.store_dir))?;
            }

            if self.has_self_ref {
                write!(f, ":self")?;
            }

            Ok(())
        }
    }

    ReferencesFormatter {
        ty,
        references,
        has_self_ref,
        store_dir,
    }
}

/// Nix placeholders (i.e. values returned by `builtins.placeholder`)
/// are used to populate outputs with paths that must be
/// string-replaced with the actual placeholders later, at runtime.
///
/// The actual placeholder is basically just a SHA256 hash encoded in
/// cppnix format.
pub fn hash_placeholder(name: &str) -> String {
    format!(
        "/{}",
        nixbase32::encode(&format_sha256!("nix-output:{name}"))
    )
}

/// Computes the downstream placeholder for floating CA / impure / deferred derivation outputs.
///
/// Matches C++ Nix `DownstreamPlaceholder::render()`:
/// `'/' + nixbase32(sha256("nix-upstream-output:" + drvPathHashPart + ":" + outputPathName))`
pub fn downstream_placeholder(drv_path: &StorePath, output_name: &OutputName) -> String {
    let drv_hash = nixbase32::encode(drv_path.digest());
    let drv_name = drv_path.name().strip_drv_ext().unwrap_or(drv_path.name());
    let out_path_name = if *output_name == OutputName::out() {
        drv_name.to_string()
    } else {
        format!("{drv_name}-{output_name}")
    };
    let digest = format_sha256!("nix-upstream-output:{drv_hash}:{out_path_name}");
    format!("/{}", nixbase32::encode(&digest))
}

#[cfg(test)]
mod test {
    use hex_literal::hex;

    use super::*;
    use crate::{nixhash::NixHash, store_path::StorePathRef};

    fn into_name(name: &'static str) -> &'static StorePathName {
        StorePathName::from_str(name).expect("valid name {name}")
    }

    #[test]
    fn build_text_path_with_zero_references() {
        // This hash should match `builtins.toFile`, e.g.:
        //
        // nix-repl> builtins.toFile "foo" "bar"
        // "/nix/store/vxjiwkjkn7x4079qvh1jkl5pn05j2aw0-foo"

        let store_path: StorePathRef = build_text_path(into_name("foo"), "bar", []);
        assert_eq!(
            store_path.to_absolute_path().as_str(),
            "/nix/store/vxjiwkjkn7x4079qvh1jkl5pn05j2aw0-foo"
        );
    }

    #[test]
    fn build_text_path_with_non_zero_references() {
        // This hash should match:
        //
        // nix-repl> builtins.toFile "baz" "${builtins.toFile "foo" "bar"}"
        // "/nix/store/5xd714cbfnkz02h2vbsj4fm03x3f15nf-baz"

        let inner: StorePathRef = build_text_path(into_name("foo"), "bar", []);
        let outer: StorePathRef =
            build_text_path(into_name("baz"), inner.to_absolute_path(), [inner]);
        assert_eq!(
            outer.to_absolute_path().as_str(),
            "/nix/store/5xd714cbfnkz02h2vbsj4fm03x3f15nf-baz"
        );
    }

    #[test]
    fn build_sha1_path() {
        let outer: StorePathRef = build_ca_path(
            into_name("bar"),
            true,
            &NixHash::Sha1(hex!("0beec7b5ea3f0fdbc95d0dd47f3c5bc275da8a33")),
            [],
            false,
        );
        assert_eq!(
            outer.to_absolute_path().as_str(),
            "/nix/store/mp57d33657rf34lzvlbpfa1gjfv5gmpg-bar"
        );
    }

    #[test]
    fn build_store_path_with_non_zero_references() {
        // This hash should match:
        //
        // nix-repl> builtins.toFile "baz" "${builtins.toFile "foo" "bar"}"
        // "/nix/store/5xd714cbfnkz02h2vbsj4fm03x3f15nf-baz"
        //
        // $ nix store make-content-addressed /nix/store/5xd714cbfnkz02h2vbsj4fm03x3f15nf-baz
        // rewrote '/nix/store/5xd714cbfnkz02h2vbsj4fm03x3f15nf-baz' to '/nix/store/s89y431zzhmdn3k8r96rvakryddkpv2v-baz'
        let outer: StorePathRef = build_ca_path(
            into_name("baz"),
            true,
            &NixHash::Sha256(
                nixbase32::decode(b"1xqkzcb3909fp07qngljr4wcdnrh1gdam1m2n29i6hhrxlmkgkv1")
                    .expect("nixbase32 should decode")
                    .try_into()
                    .expect("should have right len"),
            ),
            [
                StorePathRef::from_bytes(b"dxwkwjzdaq7ka55pkk252gh32bgpmql4-foo")
                    .expect("to parse"),
            ],
            false,
        );
        assert_eq!(
            outer.to_absolute_path().as_str(),
            "/nix/store/s89y431zzhmdn3k8r96rvakryddkpv2v-baz"
        );
    }
}
