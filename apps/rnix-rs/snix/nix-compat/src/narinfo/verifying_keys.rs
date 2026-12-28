//! This module defines data structures and parsers for the public key format
//! used inside Nix to verify signatures on .narinfo files.

use std::fmt::Display;

use data_encoding::BASE64;
use ed25519_dalek::PUBLIC_KEY_LENGTH;

use super::SignatureRef;

/// This represents a ed25519 public key and "name".
/// These are normally passed in the `trusted-public-keys` Nix config option,
/// and consist of a name and base64-encoded ed25519 pubkey, separated by a `:`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyingKey {
    name: String,
    verifying_key: ed25519_dalek::VerifyingKey,
}

impl VerifyingKey {
    pub fn new(name: String, verifying_key: ed25519_dalek::VerifyingKey) -> Self {
        Self {
            name,
            verifying_key,
        }
    }

    pub fn parse(input: &str) -> Result<Self, Error> {
        let (name, bytes64) = input.split_once(':').ok_or(Error::MissingSeparator)?;

        if name.is_empty()
            || !name
                .chars()
                .all(|c| char::is_alphanumeric(c) || c == '-' || c == '.')
        {
            return Err(Error::InvalidName(name.to_string()));
        }

        if bytes64.len() != BASE64.encode_len(PUBLIC_KEY_LENGTH) {
            return Err(Error::InvalidVerifyingKeyLen(bytes64.len()));
        }

        let mut buf = [0; PUBLIC_KEY_LENGTH + 1];
        let mut bytes = [0; PUBLIC_KEY_LENGTH];
        match BASE64.decode_mut(bytes64.as_bytes(), &mut buf) {
            Ok(PUBLIC_KEY_LENGTH) => {
                bytes.copy_from_slice(&buf[..PUBLIC_KEY_LENGTH]);
            }
            // keeping DecodePartial gets annoying lifetime-wise
            Ok(_) | Err(_) => return Err(Error::DecodeError(input.to_string())),
        }

        let verifying_key =
            ed25519_dalek::VerifyingKey::from_bytes(&bytes).map_err(Error::InvalidVerifyingKey)?;

        Ok(Self {
            name: name.to_string(),
            verifying_key,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Verify the passed in signature is a correct signature for the passed in fingerprint and is signed
    /// by the key material referred to by [Self],
    /// which means the name in the signature has to match,
    /// and the signature bytes themselves need to be a valid signature made by
    /// the signing key identified by [Self::verifying key].
    pub fn verify(&self, fingerprint: &str, signature: &SignatureRef<'_>) -> bool {
        if self.name() != *signature.name() {
            return false;
        }

        signature.verify(fingerprint.as_bytes(), &self.verifying_key)
    }

    /// Batch-verify multiple `(fingerprint, signature, verifying_key)` tuples using a single
    /// Straus/Pippenger multiscalar multiplication over Curve25519.
    ///
    /// Returns `true` iff every tuple passes strict Ed25519 verification and key-name matching
    /// (with probability `1 - 2^-128` for forged signatures, rejecting small-order `R`/`A` and
    /// non-canonical `s` upfront to match `verify_strict` semantics).
    pub fn verify_batch(items: &[(&str, &SignatureRef<'_>, &VerifyingKey)]) -> bool {
        if items.is_empty() {
            return true;
        }
        if items.len() < 4 {
            return items.iter().all(|(fp, sig, vk)| vk.verify(fp, sig));
        }

        use curve25519_dalek::{
            constants::ED25519_BASEPOINT_POINT,
            edwards::{CompressedEdwardsY, EdwardsPoint},
            scalar::Scalar,
            traits::{IsIdentity, VartimeMultiscalarMul},
        };
        use sha2::{Digest, Sha512};
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};

        let n = items.len();
        let mut s_scalars: Vec<Scalar> = Vec::with_capacity(n);
        let mut k_scalars: Vec<Scalar> = Vec::with_capacity(n);
        let mut r_points: Vec<EdwardsPoint> = Vec::with_capacity(n);
        let mut a_points: Vec<EdwardsPoint> = Vec::with_capacity(n);
        let mut seed_hasher = Sha512::new();

        // Mix fresh per-call entropy into the Fiat-Shamir seed.
        let rs = RandomState::new();
        let mut h1 = rs.build_hasher();
        h1.write_usize(n);
        h1.write_usize(items.as_ptr() as usize);
        seed_hasher.update(h1.finish().to_le_bytes());
        let mut h2 = RandomState::new().build_hasher();
        h2.write_u64(h1.finish());
        seed_hasher.update(h2.finish().to_le_bytes());

        for &(fp, sig, vk) in items {
            if vk.name() != *sig.name() {
                return false;
            }
            let sig_bytes = sig.bytes();
            let mut r_bytes = [0u8; 32];
            r_bytes.copy_from_slice(&sig_bytes[..32]);
            let mut s_bytes = [0u8; 32];
            s_bytes.copy_from_slice(&sig_bytes[32..]);

            let Some(s_scalar) = Option::from(Scalar::from_canonical_bytes(s_bytes)) else {
                return false;
            };
            let Some(r_point) = CompressedEdwardsY(r_bytes).decompress() else {
                return false;
            };
            if r_point.is_small_order() {
                return false;
            }
            let a_bytes = vk.verifying_key.as_bytes();
            let Some(a_point) = CompressedEdwardsY(*a_bytes).decompress() else {
                return false;
            };
            if a_point.is_small_order() {
                return false;
            }

            let mut h = Sha512::new();
            h.update(r_bytes);
            h.update(a_bytes);
            h.update(fp.as_bytes());
            let k_scalar = Scalar::from_hash(h);

            seed_hasher.update(r_bytes);
            seed_hasher.update(s_bytes);
            seed_hasher.update(a_bytes);
            seed_hasher.update((fp.len() as u64).to_le_bytes());
            seed_hasher.update(fp.as_bytes());

            s_scalars.push(s_scalar);
            k_scalars.push(k_scalar);
            r_points.push(r_point);
            a_points.push(a_point);
        }

        let seed = seed_hasher.finalize();
        let mut scalars: Vec<Scalar> = Vec::with_capacity(1 + 2 * n);
        scalars.push(Scalar::ZERO); // placeholder for -sum(z_i * s_i)
        let mut z_scalars: Vec<Scalar> = Vec::with_capacity(n);
        let mut sum_zs = Scalar::ZERO;

        for i in 0..n {
            let mut zh = Sha512::new();
            zh.update(&seed);
            zh.update((i as u64).to_le_bytes());
            let digest = zh.finalize();
            let mut z_lo = [0u8; 16];
            z_lo.copy_from_slice(&digest[..16]);
            let z = Scalar::from(u128::from_le_bytes(z_lo) | 1);
            sum_zs += z * s_scalars[i];
            z_scalars.push(z);
        }

        scalars[0] = -sum_zs;
        scalars.extend_from_slice(&z_scalars);
        for i in 0..n {
            scalars.push(z_scalars[i] * k_scalars[i]);
        }

        let points = std::iter::once(ED25519_BASEPOINT_POINT)
            .chain(r_points)
            .chain(a_points);

        EdwardsPoint::vartime_multiscalar_mul(scalars, points).is_identity()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Invalid name: {0}")]
    InvalidName(String),
    #[error("Missing separator")]
    MissingSeparator,
    #[error("Invalid pubkey len: {0}")]
    InvalidVerifyingKeyLen(usize),
    #[error("VerifyingKey error: {0}")]
    InvalidVerifyingKey(ed25519_dalek::SignatureError),
    #[error("Unable to base64-decode pubkey: {0}")]
    DecodeError(String),
}

impl Display for VerifyingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}",
            self.name,
            BASE64.encode(self.verifying_key.as_bytes())
        )
    }
}

#[cfg(test)]
mod test {
    use data_encoding::BASE64;
    use ed25519_dalek::PUBLIC_KEY_LENGTH;
    use rstest::rstest;

    use crate::narinfo::SignatureRef;

    use super::VerifyingKey;
    const FINGERPRINT: &str = "1;/nix/store/syd87l2rxw8cbsxmxl853h0r6pdwhwjr-curl-7.82.0-bin;sha256:1b4sb93wp679q4zx9k1ignby1yna3z7c4c2ri3wphylbc2dwsys0;196040;/nix/store/0jqd0rlxzra1rs38rdxl43yh6rxchgc6-curl-7.82.0,/nix/store/6w8g7njm4mck5dmjxws0z1xnrxvl81xa-glibc-2.34-115,/nix/store/j5jxw3iy7bbz4a57fh9g2xm2gxmyal8h-zlib-1.2.12,/nix/store/yxvjs9drzsphm9pcf42a4byzj1kb9m7k-openssl-1.1.1n";

    #[rstest]
    #[case::cache_nixos_org("cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=", "cache.nixos.org-1", &BASE64.decode(b"6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=").unwrap()[..].try_into().unwrap())]
    #[case::cache_nixos_org_different_name("cheesecake:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=", "cheesecake", &BASE64.decode(b"6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=").unwrap()[..].try_into().unwrap())]
    #[case::test_1("test1:tLAEn+EeaBUJYqEpTd2yeerr7Ic6+0vWe+aXL/vYUpE=", "test1", &BASE64.decode(b"tLAEn+EeaBUJYqEpTd2yeerr7Ic6+0vWe+aXL/vYUpE=").unwrap()[..].try_into().unwrap())]
    fn parse(
        #[case] input: &'static str,
        #[case] exp_name: &'static str,
        #[case] exp_verifying_key_bytes: &[u8; PUBLIC_KEY_LENGTH],
    ) {
        let pubkey = VerifyingKey::parse(input).expect("must parse");
        assert_eq!(exp_name, pubkey.name());
        assert_eq!(exp_verifying_key_bytes, pubkey.verifying_key.as_bytes());
    }

    #[rstest]
    #[case::empty_name("6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=")]
    #[case::missing_padding("cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY")]
    #[case::wrong_length("cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDS")]
    #[case::no_padding("cache.nixos.org-1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")]
    #[case::padding_inside("cache.nixos.org-1:AA==AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")]
    fn parse_fail(#[case] input: &'static str) {
        VerifyingKey::parse(input).expect_err("must fail");
    }

    #[rstest]
    #[case::correct_cache_nixos_org(
        "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=",
        FINGERPRINT,
        "cache.nixos.org-1:TsTTb3WGTZKphvYdBHXwo6weVILmTytUjLB+vcX89fOjjRicCHmKA4RCPMVLkj6TMJ4GMX3HPVWRdD1hkeKZBQ==",
        true
    )]
    #[case::wrong_name_mismatch(
        "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=",
        FINGERPRINT,
        "cache.nixos.org:TsTTb3WGTZKphvYdBHXwo6weVILmTytUjLB+vcX89fOjjRicCHmKA4RCPMVLkj6TMJ4GMX3HPVWRdD1hkeKZBQ==",
        false
    )]
    fn verify(
        #[case] pubkey_str: &'static str,
        #[case] fingerprint: &'static str,
        #[case] signature_str: &'static str,
        #[case] expected: bool,
    ) {
        let pubkey = VerifyingKey::parse(pubkey_str).expect("must parse");
        let signature = SignatureRef::parse(signature_str).expect("must parse");

        assert_eq!(expected, pubkey.verify(fingerprint, &signature));
    }

    #[test]
    fn verify_batch_valid_tampered_and_name_mismatch() {
        let vk = VerifyingKey::parse(
            "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=",
        )
        .unwrap();
        let good_sig = SignatureRef::parse(
            "cache.nixos.org-1:TsTTb3WGTZKphvYdBHXwo6weVILmTytUjLB+vcX89fOjjRicCHmKA4RCPMVLkj6TMJ4GMX3HPVWRdD1hkeKZBQ==",
        )
        .unwrap();
        let bad_name_sig = SignatureRef::parse(
            "cache.nixos.org-2:TsTTb3WGTZKphvYdBHXwo6weVILmTytUjLB+vcX89fOjjRicCHmKA4RCPMVLkj6TMJ4GMX3HPVWRdD1hkeKZBQ==",
        )
        .unwrap();
        let bad_sig = SignatureRef::parse(
            "cache.nixos.org-1:TsTTb000000000000000000000000ytUjLB+vcX89fOjjRicCHmKA4RCPMVLkj6TMJ4GMX3HPVWRdD1hkeKZBQ==",
        )
        .unwrap();

        assert!(VerifyingKey::verify_batch(&[]));
        assert!(VerifyingKey::verify_batch(&[(FINGERPRINT, &good_sig, &vk)]));

        let batch4 = vec![(FINGERPRINT, &good_sig, &vk); 4];
        assert!(VerifyingKey::verify_batch(&batch4));

        let batch32 = vec![(FINGERPRINT, &good_sig, &vk); 32];
        assert!(VerifyingKey::verify_batch(&batch32));

        let mut tampered = batch32.clone();
        tampered[17] = (FINGERPRINT, &bad_sig, &vk);
        assert!(!VerifyingKey::verify_batch(&tampered));

        let mut wrong_fp = batch32.clone();
        wrong_fp[0] = ("1;/nix/store/other;sha256:0000;0;", &good_sig, &vk);
        assert!(!VerifyingKey::verify_batch(&wrong_fp));

        let mut wrong_name = batch32;
        wrong_name[31] = (FINGERPRINT, &bad_name_sig, &vk);
        assert!(!VerifyingKey::verify_batch(&wrong_name));
    }
}
