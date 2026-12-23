use crate::packet::filter_non_exportable_characters;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ring::digest::{digest, Context, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::ring::default_provider;
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error as RustlsError, ServerConfig, SignatureScheme};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const OID_CN: &[u8] = &[0x55, 0x04, 0x03];
const OID_O: &[u8] = &[0x55, 0x04, 0x0a];
const OID_OU: &[u8] = &[0x55, 0x04, 0x0b];
const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_ECDSA_WITH_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];

#[derive(Clone)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub cert_der: Vec<u8>,
    pub spki_der: Vec<u8>,
    pub pkcs8_der: Vec<u8>,
    pub is_pkcs8_ec: bool,
    pub priv_key_pem: String,
    pub cert_pem: String,
}

impl DeviceIdentity {
    pub fn private_key_der(&self) -> PrivateKeyDer<'static> {
        if self.is_pkcs8_ec {
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.pkcs8_der.clone()))
        } else {
            PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(self.pkcs8_der.clone()))
        }
    }

    pub fn certificate_der(&self) -> CertificateDer<'static> {
        CertificateDer::from(self.cert_der.clone())
    }
}

pub fn decode_pem_block(pem: &str, expected_label: Option<&str>) -> Result<(String, Vec<u8>), String> {
    let mut label = None;
    let mut b64 = String::new();
    let mut inside = false;
    for line in pem.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("-----BEGIN ") {
            if let Some(lbl) = rest.strip_suffix("-----") {
                if expected_label.is_none() || expected_label == Some(lbl) {
                    label = Some(lbl.to_string());
                    inside = true;
                    b64.clear();
                    continue;
                }
            }
        } else if t.starts_with("-----END ") && inside {
            break;
        } else if inside {
            b64.push_str(t);
        }
    }
    let lbl = label.ok_or_else(|| "PEM block not found".to_string())?;
    let der = BASE64
        .decode(b64.as_bytes())
        .map_err(|e| format!("invalid base64 in PEM: {e}"))?;
    Ok((lbl, der))
}

pub fn encode_pem(label: &str, der: &[u8]) -> String {
    let b64 = BASE64.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

pub fn read_tlv(buf: &[u8], pos: usize) -> Result<(u8, &[u8], usize), String> {
    if pos >= buf.len() {
        return Err("DER truncated at tag".into());
    }
    let tag = buf[pos];
    if pos + 1 >= buf.len() {
        return Err("DER truncated at length".into());
    }
    let b = buf[pos + 1];
    let (len, hdr_len) = if (b & 0x80) == 0 {
        (b as usize, 2)
    } else {
        let n = (b & 0x7f) as usize;
        if n == 0 || n > 4 || pos + 2 + n > buf.len() {
            return Err("DER invalid length octets".into());
        }
        let mut v = 0usize;
        for i in 0..n {
            v = (v << 8) | (buf[pos + 2 + i] as usize);
        }
        (v, 2 + n)
    };
    let end = pos
        .checked_add(hdr_len)
        .and_then(|p| p.checked_add(len))
        .ok_or("DER length overflow")?;
    if end > buf.len() {
        return Err("DER value exceeds buffer".into());
    }
    Ok((tag, &buf[pos + hdr_len..end], end))
}

fn wrap_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 5);
    out.push(tag);
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xff) as u8);
    } else {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push(((len >> 8) & 0xff) as u8);
        out.push((len & 0xff) as u8);
    }
    out.extend_from_slice(content);
    out
}

pub struct ParsedCertInfo {
    pub common_name: String,
    pub spki_der: Vec<u8>,
    pub public_key_bitstring_body: Vec<u8>,
    pub not_before_epoch: Option<i64>,
    pub not_after_epoch: Option<i64>,
}

pub fn parse_x509_info(cert_der: &[u8]) -> Result<ParsedCertInfo, String> {
    let (tag, cert_seq, _) = read_tlv(cert_der, 0)?;
    if tag != 0x30 {
        return Err("X.509 certificate outer tag is not SEQUENCE".into());
    }
    let (tbs_tag, tbs_body, _) = read_tlv(cert_seq, 0)?;
    if tbs_tag != 0x30 {
        return Err("tbsCertificate is not SEQUENCE".into());
    }
    let mut pos = 0usize;
    if pos < tbs_body.len() && tbs_body[pos] == 0xa0 {
        let (_, _, next) = read_tlv(tbs_body, pos)?;
        pos = next;
    }
    let (_, _serial, p1) = read_tlv(tbs_body, pos)?;
    let (_, _sigalg, p2) = read_tlv(tbs_body, p1)?;
    let (_, _issuer, p3) = read_tlv(tbs_body, p2)?;
    let (val_tag, validity, p4) = read_tlv(tbs_body, p3)?;
    let (not_before_epoch, not_after_epoch) = if val_tag == 0x30 {
        parse_validity(validity)
    } else {
        (None, None)
    };
    let (_, subject, p5) = read_tlv(tbs_body, p4)?;
    let spki_start = p5;
    let (spki_tag, spki_body, spki_end) = read_tlv(tbs_body, spki_start)?;
    if spki_tag != 0x30 {
        return Err("subjectPublicKeyInfo is not SEQUENCE".into());
    }
    let spki_der = tbs_body[spki_start..spki_end].to_vec();

    // Extract BIT STRING inside SPKI (algorithm, subjectPublicKey BIT STRING)
    let (_, _spki_alg, bit_pos) = read_tlv(spki_body, 0)?;
    let (bit_tag, bit_val, _) = read_tlv(spki_body, bit_pos)?;
    let public_key_bitstring_body = if bit_tag == 0x03 && !bit_val.is_empty() {
        bit_val[1..].to_vec()
    } else {
        Vec::new()
    };

    let mut common_name = None;
    let mut spos = 0usize;
    while spos < subject.len() {
        let (_, rdn_set, next_s) = read_tlv(subject, spos)?;
        spos = next_s;
        let mut rpos = 0usize;
        while rpos < rdn_set.len() {
            let (_, atv, next_r) = read_tlv(rdn_set, rpos)?;
            rpos = next_r;
            let (_, oid, apos) = read_tlv(atv, 0)?;
            let (_, val, _) = read_tlv(atv, apos)?;
            if oid == OID_CN {
                common_name = Some(String::from_utf8_lossy(val).into_owned());
            }
        }
    }

    let common_name = common_name.ok_or_else(|| "certificate missing Subject CN".to_string())?;
    Ok(ParsedCertInfo {
        common_name,
        spki_der,
        public_key_bitstring_body,
        not_before_epoch,
        not_after_epoch,
    })
}

fn parse_validity(validity: &[u8]) -> (Option<i64>, Option<i64>) {
    let Ok((t1, b1, p1)) = read_tlv(validity, 0) else {
        return (None, None);
    };
    let Ok((t2, b2, _)) = read_tlv(validity, p1) else {
        return (None, None);
    };
    (parse_asn1_time(t1, b1), parse_asn1_time(t2, b2))
}

fn parse_asn1_time(tag: u8, bytes: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(bytes).ok()?;
    let (year, rest) = if tag == 0x17 && s.len() >= 13 && s.ends_with('Z') {
        let yy: i32 = s[0..2].parse().ok()?;
        let y = if yy >= 50 { 1900 + yy } else { 2000 + yy };
        (y, &s[2..12])
    } else if tag == 0x18 && s.len() >= 15 && s.ends_with('Z') {
        let y: i32 = s[0..4].parse().ok()?;
        (y, &s[4..14])
    } else {
        return None;
    };
    let mon: u32 = rest[0..2].parse().ok()?;
    let day: u32 = rest[2..4].parse().ok()?;
    let hour: i64 = rest[4..6].parse().ok()?;
    let min: i64 = rest[6..8].parse().ok()?;
    let sec: i64 = rest[8..10].parse().ok()?;
    let days = days_from_civil(year as i64, mon, day);
    Some(days * 86400 + hour * 3600 + min * 60 + sec)
}

fn days_from_civil(mut y: i64, m: u32, d: u32) -> i64 {
    let m = m as i64;
    let d = d as i64;
    if m <= 2 {
        y -= 1;
    }
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (mp + if mp < 10 { 3 } else { -9 }) as u32;
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m, d)
}

fn format_asn1_time(epoch_secs: i64) -> Vec<u8> {
    let days = epoch_secs.div_euclid(86400);
    let rem = epoch_secs.rem_euclid(86400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let (year, mon, day) = civil_from_days(days);
    if (1950..2050).contains(&year) {
        let s = format!("{:02}{:02}{:02}{:02}{:02}{:02}Z", year % 100, mon, day, hour, min, sec);
        wrap_tlv(0x17, s.as_bytes())
    } else {
        let s = format!("{:04}{:02}{:02}{:02}{:02}{:02}Z", year, mon, day, hour, min, sec);
        wrap_tlv(0x18, s.as_bytes())
    }
}

/// Convert SEC1 EC PRIVATE KEY (RFC 5915, as written by OpenSSL / KDE Connect Qt6) into PKCS#8 v1
/// compatible with `ring::signature::EcdsaKeyPair::from_pkcs8` (no `[0]` namedCurve inside ECPrivateKey,
/// `[1]` publicKey BIT STRING required).
pub fn sec1_ec_to_pkcs8(sec1_der: &[u8], fallback_pubkey: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let (tag, body, _) = read_tlv(sec1_der, 0)?;
    if tag != 0x30 {
        return Err("SEC1 ECPrivateKey is not SEQUENCE".into());
    }
    let (ver_tag, _ver, mut pos) = read_tlv(body, 0)?;
    if ver_tag != 0x02 {
        return Err("SEC1 missing version".into());
    }
    let (priv_tag, priv_octets, next) = read_tlv(body, pos)?;
    if priv_tag != 0x04 {
        return Err("SEC1 missing privateKey OCTET STRING".into());
    }
    pos = next;
    let mut pub_bits: Option<Vec<u8>> = None;
    while pos < body.len() {
        let (t, inner, n) = read_tlv(body, pos)?;
        pos = n;
        if t == 0xa1 {
            let (bt, bval, _) = read_tlv(inner, 0)?;
            if bt == 0x03 && !bval.is_empty() {
                pub_bits = Some(bval[1..].to_vec());
            }
        }
    }
    let pub_key = pub_bits
        .or_else(|| fallback_pubkey.filter(|p| !p.is_empty()).map(|p| p.to_vec()))
        .ok_or_else(|| "SEC1 ECPrivateKey missing public key".to_string())?;

    let mut ec_inner = Vec::new();
    ec_inner.extend_from_slice(&wrap_tlv(0x02, &[1]));
    ec_inner.extend_from_slice(&wrap_tlv(0x04, priv_octets));
    let mut bit_content = Vec::with_capacity(1 + pub_key.len());
    bit_content.push(0x00);
    bit_content.extend_from_slice(&pub_key);
    let bit_str = wrap_tlv(0x03, &bit_content);
    ec_inner.extend_from_slice(&wrap_tlv(0xa1, &bit_str));
    let ec_private_key = wrap_tlv(0x30, &ec_inner);

    let mut alg_inner = Vec::new();
    alg_inner.extend_from_slice(&wrap_tlv(0x06, OID_EC_PUBLIC_KEY));
    alg_inner.extend_from_slice(&wrap_tlv(0x06, OID_PRIME256V1));
    let alg_id = wrap_tlv(0x30, &alg_inner);

    let mut pkcs8_inner = Vec::new();
    pkcs8_inner.extend_from_slice(&wrap_tlv(0x02, &[0]));
    pkcs8_inner.extend_from_slice(&alg_id);
    pkcs8_inner.extend_from_slice(&wrap_tlv(0x04, &ec_private_key));
    Ok(wrap_tlv(0x30, &pkcs8_inner))
}

fn build_rdn_attr(oid: &[u8], val: &str) -> Vec<u8> {
    let mut seq = Vec::new();
    seq.extend_from_slice(&wrap_tlv(0x06, oid));
    seq.extend_from_slice(&wrap_tlv(0x0c, val.as_bytes()));
    wrap_tlv(0x31, &wrap_tlv(0x30, &seq))
}

fn generate_ec_identity(device_id: &str) -> Result<DeviceIdentity, String> {
    let rng = SystemRandom::new();
    let pkcs8_doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| "failed to generate EC P-256 keypair".to_string())?;
    let pkcs8_der = pkcs8_doc.as_ref().to_vec();
    let keypair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8_der, &rng)
        .map_err(|e| format!("failed to parse generated PKCS#8 keypair: {e}"))?;

    let mut serial = [0u8; 8];
    rng.fill(&mut serial)
        .map_err(|_| "random fill failed".to_string())?;
    serial[0] = (serial[0] & 0x7f) | 0x01;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(1_760_000_000);
    let not_before = format_asn1_time(now - 86_400);
    let not_after = format_asn1_time(now + 10 * 365 * 86_400);

    let sig_alg = wrap_tlv(0x30, &wrap_tlv(0x06, OID_ECDSA_WITH_SHA256));

    let mut name_inner = Vec::new();
    name_inner.extend_from_slice(&build_rdn_attr(OID_CN, device_id));
    name_inner.extend_from_slice(&build_rdn_attr(OID_O, "KDE"));
    name_inner.extend_from_slice(&build_rdn_attr(OID_OU, "KDE Connect"));
    let name_seq = wrap_tlv(0x30, &name_inner);

    let mut validity_inner = Vec::new();
    validity_inner.extend_from_slice(&not_before);
    validity_inner.extend_from_slice(&not_after);
    let validity_seq = wrap_tlv(0x30, &validity_inner);

    let mut spki_alg_inner = Vec::new();
    spki_alg_inner.extend_from_slice(&wrap_tlv(0x06, OID_EC_PUBLIC_KEY));
    spki_alg_inner.extend_from_slice(&wrap_tlv(0x06, OID_PRIME256V1));
    let mut spki_bit = Vec::with_capacity(1 + keypair.public_key().as_ref().len());
    spki_bit.push(0x00);
    spki_bit.extend_from_slice(keypair.public_key().as_ref());
    let mut spki_inner = Vec::new();
    spki_inner.extend_from_slice(&wrap_tlv(0x30, &spki_alg_inner));
    spki_inner.extend_from_slice(&wrap_tlv(0x03, &spki_bit));
    let spki_der = wrap_tlv(0x30, &spki_inner);

    let mut tbs_inner = Vec::new();
    tbs_inner.extend_from_slice(&wrap_tlv(0xa0, &wrap_tlv(0x02, &[2])));
    tbs_inner.extend_from_slice(&wrap_tlv(0x02, &serial));
    tbs_inner.extend_from_slice(&sig_alg);
    tbs_inner.extend_from_slice(&name_seq);
    tbs_inner.extend_from_slice(&validity_seq);
    tbs_inner.extend_from_slice(&name_seq);
    tbs_inner.extend_from_slice(&spki_der);
    let tbs_der = wrap_tlv(0x30, &tbs_inner);

    let sig = keypair
        .sign(&rng, &tbs_der)
        .map_err(|_| "failed to sign certificate".to_string())?;
    let mut sig_bit = Vec::with_capacity(1 + sig.as_ref().len());
    sig_bit.push(0x00);
    sig_bit.extend_from_slice(sig.as_ref());

    let mut cert_inner = Vec::new();
    cert_inner.extend_from_slice(&tbs_der);
    cert_inner.extend_from_slice(&sig_alg);
    cert_inner.extend_from_slice(&wrap_tlv(0x03, &sig_bit));
    let cert_der = wrap_tlv(0x30, &cert_inner);

    let priv_key_pem = encode_pem("PRIVATE KEY", &pkcs8_der);
    let cert_pem = encode_pem("CERTIFICATE", &cert_der);

    Ok(DeviceIdentity {
        device_id: device_id.to_string(),
        cert_der,
        spki_der,
        pkcs8_der,
        is_pkcs8_ec: true,
        priv_key_pem,
        cert_pem,
    })
}

pub fn load_or_generate_identity(
    key_path: &Path,
    cert_path: &Path,
) -> Result<(DeviceIdentity, bool), String> {
    if key_path.exists() && cert_path.exists() {
        if let (Ok(key_pem), Ok(cert_pem)) =
            (fs::read_to_string(key_path), fs::read_to_string(cert_path))
        {
            if let Ok((_clbl, cert_der)) = decode_pem_block(&cert_pem, Some("CERTIFICATE")) {
                if let Ok(info) = parse_x509_info(&cert_der) {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let valid_time = info.not_before_epoch.is_none_or(|nb| nb <= now)
                        && info.not_after_epoch.is_none_or(|na| na > now);
                    if valid_time {
                        if let Ok((klbl, kder)) = decode_pem_block(&key_pem, None) {
                            let (pkcs8_der, is_pkcs8_ec) = match klbl.as_str() {
                                "EC PRIVATE KEY" => (
                                    sec1_ec_to_pkcs8(&kder, Some(&info.public_key_bitstring_body))?,
                                    true,
                                ),
                                "PRIVATE KEY" => (kder, true),
                                "RSA PRIVATE KEY" => (kder, false),
                                other => {
                                    return Err(format!("unsupported private key type: {other}"));
                                }
                            };
                            let device_id = filter_non_exportable_characters(&info.common_name);
                            let id = DeviceIdentity {
                                device_id,
                                cert_der,
                                spki_der: info.spki_der,
                                pkcs8_der,
                                is_pkcs8_ec,
                                priv_key_pem: key_pem,
                                cert_pem,
                            };
                            // Verify rustls accepts this cert + private key pair
                            if build_server_config_unverified(&id).is_ok() {
                                return Ok((id, false));
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(parent) = key_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir config dir failed: {e}"))?;
    }
    let uuid = generate_uuid_hex32();
    let id = generate_ec_identity(&uuid)?;
    write_strict_file(key_path, id.priv_key_pem.as_bytes())?;
    write_strict_file(cert_path, id.cert_pem.as_bytes())?;
    Ok((id, true))
}

fn write_strict_file(path: &Path, data: &[u8]) -> Result<(), String> {
    fs::write(path, data).map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(())
}

fn generate_uuid_hex32() -> String {
    let rng = SystemRandom::new();
    let mut b = [0u8; 16];
    let _ = rng.fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    hex::encode(b)
}

pub fn verification_key(
    my_spki: &[u8],
    peer_spki: &[u8],
    pairing_timestamp: Option<i64>,
) -> String {
    let (a, b) = if my_spki < peer_spki {
        (peer_spki, my_spki)
    } else {
        (my_spki, peer_spki)
    };
    let mut ctx = Context::new(&SHA256);
    ctx.update(a);
    ctx.update(b);
    if let Some(ts) = pairing_timestamp {
        ctx.update(ts.to_string().as_bytes());
    }
    let d = ctx.finish();
    hex::encode(&d.as_ref()[..4]).to_ascii_uppercase()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(digest(&SHA256, data).as_ref())
}

#[derive(Debug)]
struct KdePeerCertVerifier {
    expected_device_id: String,
    pinned_cert_der: Option<Vec<u8>>,
    supported: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl KdePeerCertVerifier {
    fn new(expected_device_id: String, pinned_cert_der: Option<Vec<u8>>) -> Self {
        Self {
            expected_device_id,
            pinned_cert_der,
            supported: default_provider().signature_verification_algorithms,
        }
    }

    fn check_peer_cert(&self, end_entity: &CertificateDer<'_>) -> Result<(), RustlsError> {
        let info = parse_x509_info(end_entity.as_ref())
            .map_err(|_| RustlsError::InvalidCertificate(CertificateError::BadEncoding))?;
        let cn = filter_non_exportable_characters(&info.common_name);
        if cn != self.expected_device_id {
            return Err(RustlsError::InvalidCertificate(
                CertificateError::NotValidForName,
            ));
        }
        if let Some(pinned) = &self.pinned_cert_der {
            if end_entity.as_ref() != pinned.as_slice() {
                return Err(RustlsError::InvalidCertificate(
                    CertificateError::BadSignature,
                ));
            }
        }
        Ok(())
    }
}

impl ServerCertVerifier for KdePeerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        self.check_peer_cert(end_entity)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(message, cert, dss, &self.supported)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(message, cert, dss, &self.supported)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

impl ClientCertVerifier for KdePeerCertVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, RustlsError> {
        self.check_peer_cert(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(message, cert, dss, &self.supported)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(message, cert, dss, &self.supported)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

fn build_server_config_unverified(id: &DeviceIdentity) -> Result<Arc<ServerConfig>, String> {
    let verifier = Arc::new(KdePeerCertVerifier::new(id.device_id.clone(), None));
    let provider = Arc::new(default_provider());
    let cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("rustls versions error: {e}"))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![id.certificate_der()], id.private_key_der())
        .map_err(|e| format!("rustls server cert error: {e}"))?;
    Ok(Arc::new(cfg))
}

pub fn build_server_config(
    id: &DeviceIdentity,
    expected_device_id: &str,
    pinned_cert_der: Option<Vec<u8>>,
) -> Result<Arc<ServerConfig>, String> {
    let verifier = Arc::new(KdePeerCertVerifier::new(
        expected_device_id.to_string(),
        pinned_cert_der,
    ));
    let provider = Arc::new(default_provider());
    let cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("rustls versions error: {e}"))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![id.certificate_der()], id.private_key_der())
        .map_err(|e| format!("rustls server cert error: {e}"))?;
    Ok(Arc::new(cfg))
}

pub fn build_client_config(
    id: &DeviceIdentity,
    expected_device_id: &str,
    pinned_cert_der: Option<Vec<u8>>,
) -> Result<Arc<ClientConfig>, String> {
    let verifier = Arc::new(KdePeerCertVerifier::new(
        expected_device_id.to_string(),
        pinned_cert_der,
    ));
    let provider = Arc::new(default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("rustls versions error: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![id.certificate_der()], id.private_key_der())
        .map_err(|e| format!("rustls client cert error: {e}"))?;
    Ok(Arc::new(cfg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_identity_and_parses_self_cert() {
        let dir = tempfile::tempdir().unwrap();
        let kp = dir.path().join("privateKey.pem");
        let cp = dir.path().join("certificate.pem");
        let (id1, generated) = load_or_generate_identity(&kp, &cp).unwrap();
        assert!(generated);
        assert_eq!(id1.device_id.len(), 32);

        let (id2, generated2) = load_or_generate_identity(&kp, &cp).unwrap();
        assert!(!generated2);
        assert_eq!(id1.device_id, id2.device_id);
        assert_eq!(id1.cert_der, id2.cert_der);
    }

    #[test]
    fn parses_real_kdeconnect_sec1_and_verification_key() {
        // Real non-secret public certificates (my cert & Pixel 10a cert from ~/.config/kdeconnect)
        let my_cert_pem = "-----BEGIN CERTIFICATE-----\n\
MIIBnzCCAUWgAwIBAgIVAMtbgBUwWOmZmvoPdalsIQp3aB4nMAoGCCqGSM49BAME\n\
ME8xKTAnBgNVBAMMIDZiNjM3MzUyMWMxNzQ4ZmI5ZjAxYWZmOWJmNDM1ZjNkMQww\n\
CgYDVQQKDANLREUxFDASBgNVBAsMC0tERSBDb25uZWN0MB4XDTI1MDYwNDA5NDIy\n\
OVoXDTM2MDYwMTA5NDIyOVowTzEpMCcGA1UEAwwgNmI2MzczNTIxYzE3NDhmYjlm\n\
MDFhZmY5YmY0MzVmM2QxDDAKBgNVBAoMA0tERTEUMBIGA1UECwwLS0RFIENvbm5l\n\
Y3QwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAQRlw+W9m6la0xbIlM8dd6RAMUv\n\
4aA7fSu2PVRw6efmxzYGrUpoPAAJUCxlO8ahx+uwznq370cmHtJHtYYRCAikMAoG\n\
CCqGSM49BAMEA0gAMEUCIQDEtL0mO0pD8fn/sW83jBuhD6nAj7ls0FPA7tS6coCW\n\
CgIgLrTkF0LYvpnARJrTuYT3Htbs0fzwVfL3vd2NEKI3WaA=\n\
-----END CERTIFICATE-----\n";
        let peer_cert_pem = "-----BEGIN CERTIFICATE-----\n\
MIIBizCCATGgAwIBAgIBATAKBggqhkjOPQQDBDBPMSkwJwYDVQQDDCBjY2U1MGNm\n\
ZDA2OGE0NjA0OGMxOTU3MTA0MTY5MTJiOTEUMBIGA1UECwwLS0RFIENvbm5lY3Qx\n\
DDAKBgNVBAoMA0tERTAeFw0yNTA3MTIxNTAwMDBaFw0zNjA3MTIxNTAwMDBaME8x\n\
KTAnBgNVBAMMIGNjZTUwY2ZkMDY4YTQ2MDQ4YzE5NTcxMDQxNjkxMmI5MRQwEgYD\n\
VQQLDAtLREUgQ29ubmVjdDEMMAoGA1UECgwDS0RFMFkwEwYHKoZIzj0CAQYIKoZI\n\
zj0DAQcDQgAEFtPt6oxkPz/epzpqPDEn22O7kDSbBhMyjs1Gu+K9wI/mV2COZzBB\n\
Vme7Nkn87wJnZ9a7+8TTvcRhcQeP5CwlhDAKBggqhkjOPQQDBANIADBFAiBxJyzr\n\
GJaMjEFD8il7IZ9gxhE/6KZ+Hh9YGS50WFTfmwIhAOP3QLJGUzbbBDN5ycZeoeMj\n\
pC+/qdpbEN+GkWqRb59V\n\
-----END CERTIFICATE-----\n";
        let (_, my_der) = decode_pem_block(my_cert_pem, Some("CERTIFICATE")).unwrap();
        let (_, peer_der) = decode_pem_block(peer_cert_pem, Some("CERTIFICATE")).unwrap();
        let my_info = parse_x509_info(&my_der).unwrap();
        let peer_info = parse_x509_info(&peer_der).unwrap();
        assert_eq!(my_info.common_name, "6b6373521c1748fb9f01aff9bf435f3d");
        assert_eq!(peer_info.common_name, "cce50cfd068a46048c195710416912b9");
        assert_eq!(verification_key(&my_info.spki_der, &peer_info.spki_der, None), "26C52FF0");
    }

    #[test]
    fn sec1_to_pkcs8_loads_into_rustls() {
        // Synthetic SEC1 EC P-256 key (same structure as OpenSSL/Qt6)
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
        // Extract raw scalar from ring's generated PKCS8
        let (_, outer, _) = read_tlv(pkcs8.as_ref(), 0).unwrap();
        let (_, _v, p1) = read_tlv(outer, 0).unwrap();
        let (_, _alg, p2) = read_tlv(outer, p1).unwrap();
        let (_, oct, _) = read_tlv(outer, p2).unwrap();
        let (_, ec_inner, _) = read_tlv(oct, 0).unwrap();
        let (_, _ecv, e1) = read_tlv(ec_inner, 0).unwrap();
        let (_, priv_bytes, _) = read_tlv(ec_inner, e1).unwrap();

        let mut sec1 = Vec::new();
        sec1.extend_from_slice(&wrap_tlv(0x02, &[1]));
        sec1.extend_from_slice(&wrap_tlv(0x04, priv_bytes));
        sec1.extend_from_slice(&wrap_tlv(0xa0, &wrap_tlv(0x06, OID_PRIME256V1)));
        let mut bit = vec![0x00];
        bit.extend_from_slice(kp.public_key().as_ref());
        sec1.extend_from_slice(&wrap_tlv(0xa1, &wrap_tlv(0x03, &bit)));
        let sec1_der = wrap_tlv(0x30, &sec1);

        let converted = sec1_ec_to_pkcs8(&sec1_der, None).unwrap();
        assert!(EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &converted, &rng).is_ok());
    }
}
