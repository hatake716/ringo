//! Resolve the saved Strata selection against the models installed on this host.

use crate::paths::{expand_tilde, xdg_config_home};
use serde_json::Value;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const Q4_K_S_ID: &str = "qwen4_q4_k_s";
pub const Q4_K_S_CONFIG: &str = "strata-qwen4-35b-a3b-gsq-rco-q4_k_s.json";
pub const ENPITSU_JA_ID: &str = "qwen4_enpitsu_ja";
pub const ENPITSU_JA_CONFIG: &str = "strata-qwen4-35b-a3b-enpitsu-ja.json";
pub const DEFAULT_MODEL_ID: &str = Q4_K_S_ID;
pub const MODEL_FAMILY_LABEL: &str = "Qwen4-35B-A3B";

struct Qwen4Pack {
    config: &'static str,
    model: &'static str,
    gguf_filename: &'static str,
    trunk_bytes: u64,
}

const Q4_K_S: Qwen4Pack = Qwen4Pack {
    config: Q4_K_S_CONFIG,
    model: "qwen4-35b-a3b-gsq-rco-q4_k_s",
    gguf_filename: "trunk40-GSQ-RCO-Q4_K_S.gguf",
    trunk_bytes: 20_437_597_504,
};

const ENPITSU_JA: Qwen4Pack = Qwen4Pack {
    config: ENPITSU_JA_CONFIG,
    model: "qwen4-35b-a3b-enpitsu-ja-v2.1",
    gguf_filename: "trunk40-Enpitsu-JA-v2.1-Q4_K_M.gguf",
    trunk_bytes: 23_498_153_120,
};

pub fn read_selected_model() -> Option<String> {
    let path = env::var_os("STRATA_SELECTED_FILE")
        .filter(|s| !s.is_empty())
        .map(|s| expand_tilde(&s.to_string_lossy()))
        .unwrap_or_else(|| xdg_config_home().join("strata/selected-model.json"));
    let value: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    value
        .get("model")?
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn check_asset(path: &Path, bytes: u64, header: &[u8]) -> Result<(), String> {
    let check = || -> std::io::Result<bool> {
        let mut file = fs::File::open(path)?;
        let metadata = file.metadata()?;
        let mut actual = vec![0; header.len()];
        file.read_exact(&mut actual)?;
        Ok(metadata.is_file() && metadata.len() == bytes && actual == header)
    };
    match check() {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!("incomplete Qwen4 asset: {}", path.display())),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn qwen4_config(source: &Path, pack: &Qwen4Pack) -> Result<PathBuf, String> {
    let path = source.join(pack.config);
    let raw = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let cfg: Value =
        serde_json::from_slice(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    if cfg["model_name"] != pack.model
        || cfg["arch"] != "qwen4exp_q4_lite"
        || cfg["backend"] != "hip"
    {
        return Err(format!(
            "{}: expected the {} HIP configuration",
            path.display(),
            pack.model
        ));
    }
    let cwd = source.join(cfg["cwd"].as_str().unwrap_or("."));
    let resolve = |key: &str| {
        cfg[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| cwd.join(s))
            .ok_or_else(|| format!("{}: missing {key}", path.display()))
    };
    let args = cfg["args"]
        .as_array()
        .ok_or_else(|| format!("{}: missing args", path.display()))?;
    let arg_path = |name: &str| {
        args.windows(2)
            .find(|pair| pair[0] == name)
            .and_then(|pair| pair[1].as_str())
            .map(|s| cwd.join(s))
            .ok_or_else(|| format!("{}: missing {name}", path.display()))
    };
    let tokenizer = resolve("tokenizer")?;
    let native = arg_path("--native")?;
    let dense = arg_path("--native-dense-gguf")?;
    let pack_dir = arg_path("--pack")?;
    let ple = arg_path("--ple-gguf")?;
    let exe = resolve("exe")?;
    if !native.ends_with(pack.gguf_filename) || !exe.ends_with("strata") {
        return Err(format!(
            "{}: expected {} with the q4-lite strata engine",
            path.display(),
            pack.gguf_filename
        ));
    }
    if !dense.ends_with(pack.gguf_filename) {
        return Err(format!(
            "{}: expected --native-dense-gguf {}",
            path.display(),
            pack.gguf_filename
        ));
    }
    let ple_size = match ple.file_name().and_then(|s| s.to_str()) {
        Some("Qwen4-35B-A3B-PLE-Q4.gguf") => 11_520_226_288,
        Some("Qwen4-35B-A3B-PLE-Q8_0.gguf") => 21_760_423_792,
        _ => return Err(format!("unexpected Qwen4 PLE file: {}", ple.display())),
    };
    check_asset(&native, pack.trunk_bytes, b"GGUF")?;
    check_asset(&dense, pack.trunk_bytes, b"GGUF")?;
    check_asset(&ple, ple_size, b"GGUF")?;

    let mut required = vec![
        exe,
        pack_dir.join("index.txt"),
        pack_dir.join("dense.bin"),
        pack_dir.join("native_experts.txt"),
    ];
    for name in [
        "vocab.json",
        "merges.txt",
        "token_type.json",
        "tokenizer.json",
        "chat_template.jinja",
    ] {
        required.push(tokenizer.join(name));
    }
    if let Ok(profile) = arg_path("--expert-profile") {
        required.push(profile);
    }
    if let Ok(mtp_dir) = arg_path("--mtp") {
        required.push(mtp_dir.join("dense.bin"));
        required.push(mtp_dir.join("dense.txt"));
        required.push(mtp_dir.join("experts.bin"));
        required.push(mtp_dir.join("experts.txt"));
    }
    if let Some(mtp_str) = cfg
        .get("qwen4_mtp")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let mtp_dir = cwd.join(mtp_str);
        required.push(mtp_dir.join("dense.bin"));
        required.push(mtp_dir.join("dense.txt"));
        required.push(mtp_dir.join("experts.bin"));
        required.push(mtp_dir.join("experts.txt"));
    }
    if let Some(vision) = cfg.get("vision").and_then(Value::as_object) {
        for key in ["exe", "mmproj", "model"] {
            let val = vision
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("{}: missing vision.{key}", path.display()))?;
            required.push(cwd.join(val));
        }
    }
    for file in required {
        let m = fs::metadata(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        if !m.is_file() || m.len() == 0 {
            return Err(format!("missing or empty model asset: {}", file.display()));
        }
    }
    Ok(path)
}

pub fn choose_config(source: &Path, selected: Option<&str>) -> Result<PathBuf, String> {
    let mut candidates = [Q4_K_S_ID, ENPITSU_JA_ID];
    if let Some(index) = candidates.iter().position(|&id| Some(id) == selected) {
        candidates[..=index].rotate_right(1);
    }
    let mut errors = Vec::new();
    for id in candidates {
        let result = match id {
            ENPITSU_JA_ID => qwen4_config(source, &ENPITSU_JA),
            _ => qwen4_config(source, &Q4_K_S),
        };
        match result {
            Ok(path) => return Ok(path),
            Err(error) => errors.push(error),
        }
    }
    Err(errors.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use tempfile::TempDir;

    fn write_gguf_fixture(root: &Path, pack: &Qwen4Pack, mmproj: &str) -> PathBuf {
        let ple = "Qwen4-35B-A3B-PLE-Q8_0.gguf";
        fs::write(root.join(pack.gguf_filename), b"GGUF").unwrap();
        File::options()
            .write(true)
            .open(root.join(pack.gguf_filename))
            .unwrap()
            .set_len(pack.trunk_bytes)
            .unwrap();
        fs::write(root.join(ple), b"GGUF").unwrap();
        File::options()
            .write(true)
            .open(root.join(ple))
            .unwrap()
            .set_len(21_760_423_792)
            .unwrap();

        fs::create_dir_all(root.join("pack")).unwrap();
        fs::create_dir_all(root.join("mtp")).unwrap();
        for file in [
            "strata",
            "strata-vision",
            mmproj,
            "pack/index.txt",
            "pack/dense.bin",
            "pack/native_experts.txt",
            "mtp/dense.bin",
            "mtp/dense.txt",
            "mtp/experts.bin",
            "mtp/experts.txt",
            "vocab.json",
            "merges.txt",
            "token_type.json",
            "tokenizer.json",
            "chat_template.jinja",
        ] {
            fs::write(root.join(file), "fixture").unwrap();
        }
        let config = serde_json::json!({
            "model_name": pack.model,
            "arch": "qwen4exp_q4_lite",
            "backend": "hip",
            "exe": "strata",
            "tokenizer": ".",
            "qwen4_mtp": "mtp",
            "vision": {
                "exe": "strata-vision",
                "mmproj": mmproj,
                "model": pack.gguf_filename
            },
            "args": [
                "--pack", "pack",
                "--native", pack.gguf_filename,
                "--native-dense-gguf", pack.gguf_filename,
                "--ple-gguf", ple,
                "--mtp", "mtp"
            ]
        });
        let cfg_path = root.join(pack.config);
        fs::write(&cfg_path, serde_json::to_vec(&config).unwrap()).unwrap();
        cfg_path
    }

    #[test]
    fn qwen4_q4_k_s_validates_gguf_assets_and_handles_retired_selections() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let q4ks = write_gguf_fixture(root, &Q4_K_S, "mmproj.gguf");

        for selected in [None, Some(Q4_K_S_ID), Some("qwen4_balanced"), Some("iq4_xs_v31")] {
            assert_eq!(choose_config(root, selected).unwrap(), q4ks);
        }

        // Wrong trunk size must reject Q4_K_S cleanly.
        fs::write(root.join(Q4_K_S.gguf_filename), b"GGUF").unwrap();
        assert!(
            choose_config(root, Some(Q4_K_S_ID))
                .unwrap_err()
                .contains(Q4_K_S.gguf_filename)
        );
    }

    #[test]
    fn qwen4_enpitsu_ja_validates_gguf_assets() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let enpitsu = write_gguf_fixture(root, &ENPITSU_JA, "mmproj-BF16.gguf");

        assert_eq!(choose_config(root, Some(ENPITSU_JA_ID)).unwrap(), enpitsu);
        assert_eq!(choose_config(root, None).unwrap(), enpitsu);

        // Wrong trunk size must reject Enpitsu-JA cleanly.
        fs::write(root.join(ENPITSU_JA.gguf_filename), b"GGUF").unwrap();
        assert!(
            choose_config(root, Some(ENPITSU_JA_ID))
                .unwrap_err()
                .contains(ENPITSU_JA.gguf_filename)
        );
    }
}
