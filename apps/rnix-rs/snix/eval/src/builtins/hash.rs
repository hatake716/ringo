use bstr::ByteSlice;
use data_encoding::HEXLOWER;
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512, digest::Output};

use crate::ErrorKind;

/// Reads through all data from the passed reader, and returns the resulting [Digest].
/// The exact hash function used is left generic over all [Digest].
fn hash<D: Digest + std::io::Write>(mut r: impl std::io::Read) -> Result<Output<D>, ErrorKind> {
    let mut hasher = D::new();
    std::io::copy(&mut r, &mut hasher)?;
    Ok(hasher.finalize())
}

/// For a given algo "string" and reader for data, calculate the digest
/// and return it as a hexlower encoded [String].
pub fn hash_nix_string(algo: impl AsRef<[u8]>, s: impl std::io::Read) -> Result<String, ErrorKind> {
    match algo.as_ref() {
        b"md5" => Ok(HEXLOWER.encode(hash::<Md5>(s)?.as_bstr())),
        b"sha1" => Ok(HEXLOWER.encode(hash::<Sha1>(s)?.as_bstr())),
        b"sha256" => Ok(HEXLOWER.encode(hash::<Sha256>(s)?.as_bstr())),
        b"sha512" => Ok(HEXLOWER.encode(hash::<Sha512>(s)?.as_bstr())),
        _ => Err(ErrorKind::UnknownHashType(
            algo.as_ref().as_bstr().to_string(),
        )),
    }
}

const NIXBASE32_ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

fn nixbase32_encode(input: &[u8]) -> String {
    let len = (input.len() * 8).div_ceil(5);
    let mut out = Vec::with_capacity(len);
    for n in (0..len).rev() {
        let b = n * 5;
        let i = b / 8;
        let j = b % 8;
        let mut c = input[i] >> j;
        if j > 0 && i + 1 < input.len() {
            c |= input[i + 1] << (8 - j);
        }
        out.push(NIXBASE32_ALPHABET[(c & 0x1f) as usize]);
    }
    String::from_utf8(out).expect("nixbase32 is ASCII")
}

fn nixbase32_decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    let out_len = (bytes.len() * 5) / 8;
    let mut out = vec![0u8; out_len];

    for (n, &ch) in bytes.iter().rev().enumerate() {
        let digit = NIXBASE32_ALPHABET
            .iter()
            .position(|&c| c == ch)
            .ok_or_else(|| format!("invalid nixbase32 character '{}'", ch as char))?
            as u8;
        let b = n * 5;
        let i = b / 8;
        let j = b % 8;
        if i < out.len() {
            out[i] |= digit << j;
        } else if digit != 0 {
            return Err("invalid nixbase32 trailing bits".to_string());
        }
        if j > 0 {
            let carry = digit >> (8 - j);
            if i + 1 < out.len() {
                out[i + 1] |= carry;
            } else if carry != 0 {
                return Err("invalid nixbase32 overflow bits".to_string());
            }
        }
    }

    Ok(out)
}

fn algo_digest_len(algo: &str) -> Result<usize, ErrorKind> {
    match algo {
        "md5" => Ok(16),
        "sha1" => Ok(20),
        "sha256" => Ok(32),
        "sha512" => Ok(64),
        other => Err(ErrorKind::UnknownHashType(other.to_string())),
    }
}

/// Implements `builtins.convertHash { hash, toHashFormat, hashAlgo ? null }`.
pub fn convert_hash(
    hash_str: &str,
    hash_algo: Option<&str>,
    to_format: &str,
) -> Result<String, ErrorKind> {
    // Parse optional prefix (`algo:` or `algo-` for SRI)
    let (detected_algo, raw_part, is_sri) = if let Some((prefix, rest)) = hash_str.split_once('-') {
        if matches!(prefix, "md5" | "sha1" | "sha256" | "sha512") {
            (Some(prefix), rest, true)
        } else {
            (None, hash_str, false)
        }
    } else if let Some((prefix, rest)) = hash_str.split_once(':') {
        if matches!(prefix, "md5" | "sha1" | "sha256" | "sha512") {
            (Some(prefix), rest, false)
        } else {
            (None, hash_str, false)
        }
    } else {
        (None, hash_str, false)
    };

    let algo = match (detected_algo, hash_algo) {
        (Some(a), Some(b)) if a != b => {
            return Err(ErrorKind::InvalidHash(format!(
                "hash '{hash_str}' does not match specified algorithm '{b}'"
            )));
        }
        (Some(a), _) => a,
        (None, Some(b)) => b,
        (None, None) => {
            return Err(ErrorKind::InvalidHash(format!(
                "hash '{hash_str}' does not include a type, so 'hashAlgo' must be specified"
            )));
        }
    };

    let expected_len = algo_digest_len(algo)?;
    let nix32_len = (expected_len * 8).div_ceil(5);
    let base16_len = expected_len * 2;
    let base64_len = data_encoding::BASE64.encode_len(expected_len);

    let digest = if is_sri {
        data_encoding::BASE64
            .decode(raw_part.as_bytes())
            .or_else(|_| data_encoding::BASE64_NOPAD.decode(raw_part.as_bytes()))
            .map_err(|_| ErrorKind::InvalidHash(hash_str.to_string()))?
    } else if raw_part.len() == base16_len {
        data_encoding::HEXLOWER_PERMISSIVE
            .decode(raw_part.as_bytes())
            .map_err(|_| ErrorKind::InvalidHash(hash_str.to_string()))?
    } else if raw_part.len() == nix32_len {
        nixbase32_decode(raw_part).map_err(|_| ErrorKind::InvalidHash(hash_str.to_string()))?
    } else if raw_part.len() == base64_len
        || raw_part.len() == data_encoding::BASE64_NOPAD.encode_len(expected_len)
    {
        data_encoding::BASE64
            .decode(raw_part.as_bytes())
            .or_else(|_| data_encoding::BASE64_NOPAD.decode(raw_part.as_bytes()))
            .map_err(|_| ErrorKind::InvalidHash(hash_str.to_string()))?
    } else {
        return Err(ErrorKind::InvalidHash(hash_str.to_string()));
    };

    if digest.len() != expected_len {
        return Err(ErrorKind::InvalidHash(hash_str.to_string()));
    }

    match to_format {
        "base16" => Ok(HEXLOWER.encode(&digest)),
        "nix32" | "base32" => Ok(nixbase32_encode(&digest)),
        "base64" => Ok(data_encoding::BASE64.encode(&digest)),
        "sri" => Ok(format!("{algo}-{}", data_encoding::BASE64.encode(&digest))),
        other => Err(ErrorKind::InvalidHash(format!(
            "invalid hash format '{other}', expected one of: base16, base32, nix32, base64, sri"
        ))),
    }
}
