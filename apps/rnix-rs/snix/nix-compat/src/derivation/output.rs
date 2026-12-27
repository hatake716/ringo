use std::str::FromStr;

use crate::nixhash;
use crate::nixhash::HashAlgo;
use crate::nixhash::NixHash;

/// Represents the information about the hash of a single-output FOD.
/// We store it in a [OutputHashMode] and [NixHash].
/// The serde model uses a different format, as we want to emit the same JSON:
/// There we use `hashAlgo` and `hash`:
///  - `hashAlgo`: optional `r:` prefix (for recursive),
///    followed by hash algo identifier (`sha1`, `sha256`, `sha512`, `md5`)
///  - `hash`: hexlower-encoded digest
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputHash {
    /// Hashing mode for this output. Either `Flat` or `Recursive`.
    pub mode: OutputHashMode,
    /// The expected hash for this output.
    pub hash: NixHash,
}

/// Whether the FOD or CA derivation describes the hash of raw contents,
/// a NAR representation, plain text, or a Git tree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OutputHashMode {
    /// The output uses flat hashing mode.
    #[default]
    Flat,
    /// The output uses recursive hashing mode (NAR).
    Recursive,
    /// The output uses text hashing mode (plain file content sha256).
    Text,
    /// The output uses git object hashing mode.
    Git,
}

impl OutputHashMode {
    /// Return the prefix for this `OutputHashMode` as used in ATerm representation.
    pub const fn as_mode_prefix(&self) -> &'static str {
        match self {
            OutputHashMode::Flat => "",
            OutputHashMode::Recursive => "r:",
            OutputHashMode::Text => "text:",
            OutputHashMode::Git => "git:",
        }
    }

    /// Return the combined mode + algo string (e.g. `"sha256"`, `"r:sha256"`, `"text:sha256"`, `"git:sha1"`).
    pub const fn mode_and_algo_str(self, algo: HashAlgo) -> &'static str {
        match self {
            OutputHashMode::Flat => algo.as_str(),
            OutputHashMode::Recursive => match algo {
                HashAlgo::Md5 => "r:md5",
                HashAlgo::Sha1 => "r:sha1",
                HashAlgo::Sha256 => "r:sha256",
                HashAlgo::Sha512 => "r:sha512",
            },
            OutputHashMode::Text => match algo {
                HashAlgo::Md5 => "text:md5",
                HashAlgo::Sha1 => "text:sha1",
                HashAlgo::Sha256 => "text:sha256",
                HashAlgo::Sha512 => "text:sha512",
            },
            OutputHashMode::Git => match algo {
                HashAlgo::Md5 => "git:md5",
                HashAlgo::Sha1 => "git:sha1",
                HashAlgo::Sha256 => "git:sha256",
                HashAlgo::Sha512 => "git:sha512",
            },
        }
    }
}

impl FromStr for OutputHashMode {
    type Err = ParseOutputHashModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "" | "flat" => Ok(Self::Flat),
            "recursive" => Ok(Self::Recursive),
            "text" => Ok(Self::Text),
            "git" => Ok(Self::Git),
            _ => Err(ParseOutputHashModeError::InvalidHashMode(s.to_owned())),
        }
    }
}

impl OutputHash {
    /// Parse `(OutputHashMode, HashAlgo)` from an ATerm mode+algo field such as `"sha256"`,
    /// `"r:sha256"`, `"text:sha256"`, or `"git:sha1"`.
    pub fn parse_mode_and_algo(mode_and_algo: &str) -> Result<(OutputHashMode, HashAlgo), nixhash::Error> {
        let (hash_mode, algo_str) = if let Some(algo_str) = mode_and_algo.strip_prefix("r:") {
            (OutputHashMode::Recursive, algo_str)
        } else if let Some(algo_str) = mode_and_algo.strip_prefix("text:") {
            (OutputHashMode::Text, algo_str)
        } else if let Some(algo_str) = mode_and_algo.strip_prefix("git:") {
            (OutputHashMode::Git, algo_str)
        } else {
            (OutputHashMode::Flat, mode_and_algo)
        };

        let algo: HashAlgo = algo_str.parse()?;
        if hash_mode == OutputHashMode::Text && algo != HashAlgo::Sha256 {
            return Err(nixhash::Error::InvalidAlgo(mode_and_algo.to_string()));
        }

        Ok((hash_mode, algo))
    }

    /// Construct from a string containing the algo (with an optional mode prefix), and a digest.
    pub fn from_mode_algo_and_digest(
        mode_and_algo: &str,
        digest: impl AsRef<[u8]>,
    ) -> Result<Self, nixhash::Error> {
        let (hash_mode, algo) = Self::parse_mode_and_algo(mode_and_algo)?;

        Ok(OutputHash {
            mode: hash_mode,
            hash: NixHash::from_algo_and_digest(algo, digest.as_ref())?,
        })
    }

    /// Returns the OutputHashMode prefix str and the algo, concatenated.
    /// This is used in the ATerm representation.
    pub const fn as_mode_and_algo_str(&self) -> &'static str {
        self.mode.mode_and_algo_str(self.hash.algo())
    }
}

/// Errors that can occur during the validation of a specific
// [crate::derivation::Output] of a [crate::derivation::Derivation].
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ParseOutputHashModeError {
    #[error("Invalid hash mode: {0}")]
    InvalidHashMode(String),
}

#[cfg(test)]
mod tests {
    use crate::nixhash::NixHash;

    use super::{OutputHash, OutputHashMode};
    use hex_literal::hex;
    use rstest::rstest;

    const DIGEST_SHA256: [u8; 32] =
        hex!("a5ce9c155ed09397614646c9717fc7cd94b1023d7b76b618d409e4fefd6e9d39");
    const NIXHASH_SHA256: NixHash = NixHash::Sha256(DIGEST_SHA256);

    #[rstest]
    #[case::sha256_flat("sha256", &DIGEST_SHA256, OutputHash { mode: OutputHashMode::Flat, hash: NIXHASH_SHA256.clone()})]
    #[case::sha256_recursive("r:sha256", &DIGEST_SHA256, OutputHash { mode: OutputHashMode::Recursive, hash: NIXHASH_SHA256.clone()})]
    fn test_from_algo_and_mode_and_digest(
        #[case] algo_and_mode: &str,
        #[case] digest: &[u8],
        #[case] expected: OutputHash,
    ) {
        assert_eq!(
            expected,
            OutputHash::from_mode_algo_and_digest(algo_and_mode, digest).expect("to parse")
        );
    }

    #[test]
    fn from_algo_and_mode_and_digest_failure() {
        assert!(OutputHash::from_mode_algo_and_digest("r:sha256", []).is_err());
        assert!(OutputHash::from_mode_algo_and_digest("ha256", DIGEST_SHA256).is_err());
    }
}
