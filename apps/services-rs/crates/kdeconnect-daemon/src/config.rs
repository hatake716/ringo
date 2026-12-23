use crate::crypto::{decode_pem_block, encode_pem};
use crate::packet::ALL_PLUGINS;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct TrustedDeviceEntry {
    #[allow(dead_code)]
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub protocol_version: i32,
    pub certificate_pem: String,
    pub certificate_der: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct KdeConnectConfig {
    pub base_dir: PathBuf,
    pub announced_name: String,
    pub key_algorithm: String,
    pub custom_devices: Vec<String>,
    pub disabled_providers: Vec<String>,
    pub trusted: BTreeMap<String, TrustedDeviceEntry>,
    pub plugin_overrides: BTreeMap<String, BTreeMap<String, bool>>,
}

impl KdeConnectConfig {
    pub fn default_base_dir() -> PathBuf {
        if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("kdeconnect");
            }
        }
        let home = env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        PathBuf::from(home).join(".config/kdeconnect")
    }

    pub fn private_key_path(&self) -> PathBuf {
        self.base_dir.join("privateKey.pem")
    }

    pub fn certificate_path(&self) -> PathBuf {
        self.base_dir.join("certificate.pem")
    }

    #[allow(dead_code)]
    pub fn device_config_path(&self, device_id: &str) -> PathBuf {
        self.base_dir.join(device_id).join("config")
    }

    pub fn load(base_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&base_dir);
        let main_ini = parse_ini(&base_dir.join("config"));
        let general = main_ini.get("General");

        let announced_name = general
            .and_then(|m| m.get("name"))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(default_hostname);

        let key_algorithm = general
            .and_then(|m| m.get("keyAlgorithm"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "EC".to_string());

        let custom_devices = general
            .and_then(|m| m.get("customDevices"))
            .map(|v| parse_qsettings_string_list(v))
            .unwrap_or_default();

        let disabled_providers = general
            .and_then(|m| m.get("disabled_providers_v2"))
            .map(|v| parse_qsettings_string_list(v))
            .unwrap_or_else(|| vec!["bluetooth".into(), "loopback".into()]);

        let trusted_ini = parse_ini(&base_dir.join("trusted_devices"));
        let mut trusted = BTreeMap::new();
        let mut plugin_overrides = BTreeMap::new();

        for (dev_id, map) in trusted_ini {
            if dev_id.is_empty() {
                continue;
            }
            let cert_raw = map.get("certificate").cloned().unwrap_or_default();
            let certificate_pem = unescape_qsettings_str(&cert_raw);
            let certificate_der = decode_pem_block(&certificate_pem, Some("CERTIFICATE"))
                .map(|(_, d)| d)
                .unwrap_or_default();
            if certificate_der.is_empty() {
                continue;
            }
            let name = map
                .get("name")
                .map(|s| unescape_qsettings_str(s))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unnamed".to_string());
            let device_type = map
                .get("type")
                .map(|s| unescape_qsettings_str(s))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".to_string());
            let protocol_version = map
                .get("protocolVersion")
                .and_then(|s| s.trim().parse::<i32>().ok())
                .unwrap_or(0);

            trusted.insert(
                dev_id.clone(),
                TrustedDeviceEntry {
                    id: dev_id.clone(),
                    name,
                    device_type,
                    protocol_version,
                    certificate_pem,
                    certificate_der,
                },
            );

            let dev_ini = parse_ini(&base_dir.join(&dev_id).join("config"));
            if let Some(plugins) = dev_ini.get("Plugins") {
                let mut overrides = BTreeMap::new();
                for (k, v) in plugins {
                    if let Some(plugin) = k.strip_suffix("Enabled") {
                        overrides.insert(plugin.to_string(), v.trim().eq_ignore_ascii_case("true"));
                    }
                }
                plugin_overrides.insert(dev_id, overrides);
            }
        }

        Self {
            base_dir,
            announced_name,
            key_algorithm,
            custom_devices,
            disabled_providers,
            trusted,
            plugin_overrides,
        }
    }

    pub fn save_main(&self) {
        let mut out = String::new();
        out.push_str("[General]\n");
        if !self.custom_devices.is_empty() {
            out.push_str(&format!(
                "customDevices={}\n",
                self.custom_devices.join(", ")
            ));
        }
        if !self.disabled_providers.is_empty() {
            out.push_str(&format!(
                "disabled_providers_v2={}\n",
                self.disabled_providers.join(", ")
            ));
        }
        out.push_str(&format!("keyAlgorithm={}\n", self.key_algorithm));
        out.push_str(&format!("name={}\n", self.announced_name));
        let _ = fs::create_dir_all(&self.base_dir);
        let _ = fs::write(self.base_dir.join("config"), out);
    }

    pub fn save_trusted(&self) {
        let mut out = String::new();
        for (id, entry) in &self.trusted {
            out.push_str(&format!("[{id}]\n"));
            let pem = if entry.certificate_pem.is_empty() {
                encode_pem("CERTIFICATE", &entry.certificate_der)
            } else {
                entry.certificate_pem.clone()
            };
            let escaped_pem = pem.replace('\n', "\\n");
            out.push_str(&format!("certificate={escaped_pem}\n"));
            out.push_str(&format!("name={}\n", entry.name));
            out.push_str(&format!("protocolVersion={}\n", entry.protocol_version));
            out.push_str(&format!("type={}\n\n", entry.device_type));
        }
        let _ = fs::create_dir_all(&self.base_dir);
        let _ = fs::write(self.base_dir.join("trusted_devices"), out);
    }

    pub fn is_plugin_enabled(&self, device_id: &str, plugin: &str) -> bool {
        if let Some(ov) = self.plugin_overrides.get(device_id).and_then(|m| m.get(plugin)) {
            return *ov;
        }
        ALL_PLUGINS.contains(&plugin)
    }

    pub fn set_plugin_enabled(&mut self, device_id: &str, plugin: &str, enabled: bool) {
        let map = self
            .plugin_overrides
            .entry(device_id.to_string())
            .or_default();
        map.insert(plugin.to_string(), enabled);
        self.save_device_plugins(device_id);
    }

    pub fn save_device_plugins(&self, device_id: &str) {
        let dir = self.base_dir.join(device_id);
        let _ = fs::create_dir_all(&dir);
        let mut out = String::from("[Plugins]\n");
        if let Some(map) = self.plugin_overrides.get(device_id) {
            for (plugin, enabled) in map {
                out.push_str(&format!("{plugin}Enabled={enabled}\n"));
            }
        }
        let path = dir.join("config");
        let _ = fs::write(&path, out);
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }

    #[allow(dead_code)]
    pub fn clear_trusted(&mut self) {
        self.trusted.clear();
        self.save_trusted();
    }
}

fn default_hostname() -> String {
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc == 0 {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let s = String::from_utf8_lossy(&buf[..len]).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    "nixos".to_string()
}

fn parse_ini(path: &Path) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let Ok(text) = fs::read_to_string(path) else {
        return sections;
    };
    let mut current = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('[') {
            if let Some(sec) = rest.strip_suffix(']') {
                current = sec.trim().to_string();
                sections.entry(current.clone()).or_default();
                continue;
            }
        }
        if let Some((k, v)) = line.split_once('=') {
            sections
                .entry(current.clone())
                .or_default()
                .insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    sections
}

fn unescape_qsettings_str(raw: &str) -> String {
    let mut s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s = &s[1..s.len() - 1];
    }
    s.replace("\\n", "\n")
}

fn parse_qsettings_string_list(raw: &str) -> Vec<String> {
    let s = unescape_qsettings_str(raw);
    if s.is_empty() || s.starts_with("@Invalid") {
        return Vec::new();
    }
    s.split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(ToString::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_style_trusted_devices_and_config() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("config"),
            "[General]\nkeyAlgorithm=EC\nname=nixos\ncustomDevices=192.168.0.55, 100.64.0.1\n",
        )
        .unwrap();
        let peer_pem = "-----BEGIN CERTIFICATE-----\\nMIIBizCCATGgAwIBAgIBATAKBggqhkjOPQQDBDBPMSkwJwYDVQQDDCBjY2U1MGNm\\nZDA2OGE0NjA0OGMxOTU3MTA0MTY5MTJiOTEUMBIGA1UECwwLS0RFIENvbm5lY3Qx\\nDDAKBgNVBAoMA0tERTAeFw0yNTA3MTIxNTAwMDBaFw0zNjA3MTIxNTAwMDBaME8x\\nKTAnBgNVBAMMIGNjZTUwY2ZkMDY4YTQ2MDQ4YzE5NTcxMDQxNjkxMmI5MRQwEgYD\\nVQQLDAtLREUgQ29ubmVjdDEMMAoGA1UECgwDS0RFMFkwEwYHKoZIzj0CAQYIKoZI\\nzj0DAQcDQgAEFtPt6oxkPz/epzpqPDEn22O7kDSbBhMyjs1Gu+K9wI/mV2COZzBB\\nVme7Nkn87wJnZ9a7+8TTvcRhcQeP5CwlhDAKBggqhkjOPQQDBANIADBFAiBxJyzr\\nGJaMjEFD8il7IZ9gxhE/6KZ+Hh9YGS50WFTfmwIhAOP3QLJGUzbbBDN5ycZeoeMj\\npC+/qdpbEN+GkWqRb59V\\n-----END CERTIFICATE-----\\n";
        fs::write(
            dir.path().join("trusted_devices"),
            format!("[cce50cfd068a46048c195710416912b9]\ncertificate={peer_pem}\nname=Pixel 10a\nprotocolVersion=8\ntype=phone\n"),
        )
        .unwrap();
        fs::create_dir_all(dir.path().join("cce50cfd068a46048c195710416912b9")).unwrap();
        fs::write(
            dir.path().join("cce50cfd068a46048c195710416912b9/config"),
            "[Plugins]\nkdeconnect_shareEnabled=false\n",
        )
        .unwrap();

        let cfg = KdeConnectConfig::load(dir.path().to_path_buf());
        assert_eq!(cfg.announced_name, "nixos");
        assert_eq!(cfg.custom_devices, vec!["192.168.0.55", "100.64.0.1"]);
        let td = cfg.trusted.get("cce50cfd068a46048c195710416912b9").unwrap();
        assert_eq!(td.name, "Pixel 10a");
        assert_eq!(td.protocol_version, 8);
        assert!(!cfg.is_plugin_enabled("cce50cfd068a46048c195710416912b9", "kdeconnect_share"));
        assert!(cfg.is_plugin_enabled("cce50cfd068a46048c195710416912b9", "kdeconnect_battery"));
    }
}
