use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use tempfile::Builder;
use win11_libvirt::xml_dom::{XmlElement, XmlNode};

use crate::{
    parse_int_auto, run_virsh_readonly, run_virt_xml_validate, sha256_bytes, DEFAULT_BASE_DIR,
    DISK_SRC, DOMAIN, NVRAM_PATH, UUID,
};

const DEFAULT_PIPEWIRE_SOCK: &str = "/run/user/1000/pipewire-0";
const DEFAULT_TPM_DIR: &str = "/var/lib/libvirt/swtpm/62d7971a-cb77-4a47-9386-c6b1e4d3a3fb/tpm2";
const DEFAULT_STRATA_JSON: &str =
    "/home/takeshi/.local/share/strata/source/strata-unsloth-ud-iq4_xs-v31.json";
const DEFAULT_IDLE_UNLOAD_S: i64 = 600;

fn write_restricted_file(path: &Path, content: &str) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{} の書き込みに失敗: {e}", path.display()))?;
    file.write_all(content.as_bytes())
        .map_err(|e| format!("{} の書き込みに失敗: {e}", path.display()))
}

fn review_directory(parent: &Path, prefix: &str) -> Result<tempfile::TempDir, String> {
    ensure_private_dir(parent)?;
    Builder::new()
        .prefix(prefix)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .map_err(|e| e.to_string())
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|e| format!("ディレクトリ作成失敗 ({}): {e}", path.display()))?;
    Ok(())
}

fn verify_shutoff() -> Result<(), String> {
    let state = run_virsh_readonly(&["domstate", DOMAIN], 15)?;
    if state.trim() != "shut off" {
        return Err(format!(
            "Domain {DOMAIN} is not shut off (state={}).",
            state.trim()
        ));
    }
    Ok(())
}

fn validate_base_identity(root: &XmlElement, label: &str) -> Result<(), String> {
    if root.attr("type") != Some("kvm") {
        return Err(format!("{label}: domain type is not kvm"));
    }
    if root
        .child_text("name")
        .map(|s| s.trim().to_string())
        .as_deref()
        != Some(DOMAIN)
    {
        return Err(format!("{label}: domain name mismatch"));
    }
    if root
        .child_text("uuid")
        .map(|s| s.trim().to_string())
        .as_deref()
        != Some(UUID)
    {
        return Err(format!("{label}: UUID mismatch"));
    }
    Ok(())
}

fn find_main_sata_disks<'a>(root: &'a XmlElement) -> Vec<&'a XmlElement> {
    root.descendants()
        .into_iter()
        .filter(|el| el.name == "disk" && el.attr("device") == Some("disk"))
        .collect()
}

fn has_valid_nvram(root: &XmlElement) -> bool {
    root.find_children("os").into_iter().any(|os_el| {
        os_el
            .find_children("nvram")
            .into_iter()
            .any(|nv| nv.trimmed_text() == NVRAM_PATH)
    })
}

// ============================================================================
// 1. audio (fix-audio.py)
// ============================================================================

pub fn patch_audio(xml_str: &str) -> Result<String, String> {
    let mut root = XmlElement::parse(xml_str)?;
    let dev = root
        .find_child_mut("devices")
        .ok_or_else(|| "ERROR: no devices element".to_string())?;
    let sound_count = dev.find_children("sound").len();
    let audio_count = dev.find_children("audio").len();
    if sound_count > 1 {
        return Err("more than one sound element".to_string());
    }
    if audio_count > 1 {
        return Err("more than one audio element".to_string());
    }

    if let Some(s) = dev.find_child_mut("sound") {
        if s.attr("model") != Some("ich9") {
            return Err(format!("sound model={:?} not ich9", s.attr("model")));
        }
        s.remove_children_named(&["codec", "audio"]);
        s.push_child(XmlElement::new("codec").with_attr("type", "output"));
        s.push_child(XmlElement::new("audio").with_attr("id", "1"));
    } else {
        let mut s = XmlElement::new("sound").with_attr("model", "ich9");
        s.push_child(XmlElement::new("codec").with_attr("type", "output"));
        s.push_child(XmlElement::new("audio").with_attr("id", "1"));
        dev.push_child(s);
    }

    dev.remove_children_named(&["audio"]);
    let mut audio = XmlElement::new("audio")
        .with_attr("id", "1")
        .with_attr("type", "pipewire")
        .with_attr("runtimeDir", "/run/user/1000");
    audio.push_child(XmlElement::new("output").with_attr("streamName", "Windows11"));
    dev.push_child(audio);

    Ok(root.to_xml_string(true))
}

fn run_audio(args: &[String]) -> Result<(), String> {
    let mut base = PathBuf::from(DEFAULT_BASE_DIR);
    let mut pw_sock = PathBuf::from(DEFAULT_PIPEWIRE_SOCK);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base-dir" => {
                i += 1;
                base = PathBuf::from(args.get(i).ok_or("--base-dir に値が必要")?);
            }
            "--pipewire-socket" => {
                i += 1;
                pw_sock = PathBuf::from(args.get(i).ok_or("--pipewire-socket に値が必要")?);
            }
            other => return Err(format!("不明な引数: {other}")),
        }
        i += 1;
    }

    if !pw_sock.exists() {
        return Err(format!("{} not found", pw_sock.display()));
    }
    let orig_xml = run_virsh_readonly(&["dumpxml", DOMAIN, "--inactive"], 10)?;
    let cur_path = base.join("win11-current.xml");
    if !cur_path.is_file() {
        return Err(format!("{} not found", cur_path.display()));
    }
    let cur_xml = fs::read_to_string(&cur_path).map_err(|e| e.to_string())?;
    for (label, xml) in [("virsh", &orig_xml), ("current", &cur_xml)] {
        let root = XmlElement::parse(xml)?;
        validate_base_identity(&root, label)?;
    }

    let review_dir = base.join("audio-review");
    let review = review_directory(&review_dir, "audio-")?;
    let outdir = review.path();

    let mut files = Vec::new();
    for (label, xml) in [("original", orig_xml), ("win11-current", cur_xml)] {
        let orig_file = outdir.join(format!("{label}.original.xml"));
        write_restricted_file(&orig_file, &xml)?;
        files.push(orig_file);

        let patched = patch_audio(&xml)?;
        let cand_file = outdir.join(format!("{label}.candidate.xml"));
        write_restricted_file(&cand_file, &patched)?;
        run_virt_xml_validate(&cand_file, 15)?;
        files.push(cand_file);
    }
    println!("{}", review.keep().display());
    for path in files {
        println!("{}", path.display());
    }
    Ok(())
}

// ============================================================================
// 2. bitlocker (prepare-bitlocker.py)
// ============================================================================

fn expected_tpm_element() -> XmlElement {
    let mut tpm = XmlElement::new("tpm").with_attr("model", "tpm-crb");
    tpm.push_child(
        XmlElement::new("backend")
            .with_attr("type", "emulator")
            .with_attr("version", "2.0")
            .with_attr("persistent_state", "yes"),
    );
    tpm
}

pub fn add_tpm_if_absent(xml_str: &str) -> Result<String, String> {
    let mut root = XmlElement::parse(xml_str)?;
    let devices = root
        .find_child_mut("devices")
        .ok_or_else(|| "missing devices element".to_string())?;
    if !devices.find_children("tpm").is_empty() {
        return Ok(xml_str.to_string());
    }
    devices.push_child(expected_tpm_element());
    Ok(root.to_xml_string(false))
}

fn validate_bitlocker_xml(xml: &str, label: &str) -> Result<(), String> {
    let root = XmlElement::parse(xml)?;
    validate_base_identity(&root, label)?;
    let found_disk = find_main_sata_disks(&root).into_iter().any(|d| {
        d.find_child("source").and_then(|s| s.attr("file")) == Some(DISK_SRC)
            && d.find_child("target").and_then(|t| t.attr("bus")) == Some("sata")
    });
    if !found_disk {
        return Err(format!("{label} XML missing SATA disk {DISK_SRC}."));
    }
    if !has_valid_nvram(&root) {
        return Err(format!("{label} XML missing nvram {NVRAM_PATH}."));
    }
    let devices = root
        .find_child("devices")
        .ok_or_else(|| format!("{label} XML missing devices element."))?;
    let tpms = devices.find_children("tpm");
    let expected = expected_tpm_element().canonical_compact();
    match tpms.len() {
        0 => Ok(()),
        1 => {
            if tpms[0].canonical_compact() != expected {
                Err(format!(
                    "{label} XML existing TPM does not match required spec exactly. Refusing to modify."
                ))
            } else {
                Ok(())
            }
        }
        n => Err(format!(
            "{label} XML has {n} TPM elements. Refusing to modify."
        )),
    }
}

fn run_bitlocker(args: &[String]) -> Result<(), String> {
    let mut base = PathBuf::from(DEFAULT_BASE_DIR);
    let mut tpm_dir = PathBuf::from(DEFAULT_TPM_DIR);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base-dir" => {
                i += 1;
                base = PathBuf::from(args.get(i).ok_or("--base-dir に値が必要")?);
            }
            "--tpm-dir" => {
                i += 1;
                tpm_dir = PathBuf::from(args.get(i).ok_or("--tpm-dir に値が必要")?);
            }
            _ => return Err("This subcommand accepts no extra arguments.".to_string()),
        }
        i += 1;
    }

    verify_shutoff()?;
    let tpm_meta = fs::metadata(&tpm_dir)
        .map_err(|_| format!("TPM state directory {} does not exist.", tpm_dir.display()))?;
    if !tpm_meta.is_dir() {
        return Err(format!("{} is not a directory.", tpm_dir.display()));
    }

    let inactive_xml = run_virsh_readonly(&["dumpxml", DOMAIN, "--inactive"], 15)?;
    let src_path = base.join("win11-current.xml");
    if !src_path.is_file() {
        return Err(format!("Source file {} not found.", src_path.display()));
    }
    let source_xml = fs::read_to_string(&src_path).map_err(|e| e.to_string())?;

    validate_bitlocker_xml(&inactive_xml, "inactive")?;
    validate_bitlocker_xml(&source_xml, "source")?;

    let review_dir = base.join("bitlocker-review");
    let review = review_directory(&review_dir, "tpm-")?;
    let stamp = review.path();

    let mut manifest = Map::new();
    for (label, stem, xml_str) in [
        ("libvirt:win11".to_string(), "libvirt_win11", &inactive_xml),
        (
            src_path.to_string_lossy().into_owned(),
            "local-current",
            &source_xml,
        ),
    ] {
        let orig_path = stamp.join(format!("{stem}-original.xml"));
        let cand_path = stamp.join(format!("{stem}-candidate.xml"));
        write_restricted_file(&orig_path, xml_str)?;
        let cand_xml = add_tpm_if_absent(xml_str)?;
        write_restricted_file(&cand_path, &cand_xml)?;
        run_virt_xml_validate(&cand_path, 15)?;
        manifest.insert(
            label,
            json!({
                "backup": orig_path.to_string_lossy(),
                "candidate": cand_path.to_string_lossy(),
                "original_sha256": sha256_bytes(xml_str.as_bytes()),
            }),
        );
    }

    let manifest_path = stamp.join("manifest.json");
    write_restricted_file(
        &manifest_path,
        &serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?,
    )?;

    println!("Staging complete: {}", review.keep().display());
    println!("Manifest: {}", manifest_path.display());
    println!("No changes applied to live libvirt config. Review candidates before applying.");
    Ok(())
}

// ============================================================================
// 3. display (prepare-display.py)
// ============================================================================

fn validate_display_xml(xml_text: &str, label: &str) -> Result<(), String> {
    let root = XmlElement::parse(xml_text)?;
    validate_base_identity(&root, label)?;
    let devices = root
        .find_child("devices")
        .ok_or_else(|| format!("{label}: no devices"))?;
    let videos = devices.find_children("video");
    if videos.len() != 1 {
        return Err(format!("{label}: expected 1 video, got {}", videos.len()));
    }
    let model = videos[0]
        .find_child("model")
        .ok_or_else(|| format!("{label}: video missing model"))?;
    if model.attr("type") != Some("vga") {
        return Err(format!("{label}: video model not vga"));
    }
    let accel = model
        .find_child("acceleration")
        .ok_or_else(|| format!("{label}: video missing acceleration"))?;
    if accel.attr("accel3d") != Some("no") {
        return Err(format!("{label}: acceleration accel3d not no"));
    }

    let disks = find_main_sata_disks(&root);
    if disks.len() != 1 {
        return Err(format!(
            "{label}: expected exactly 1 disk[@device='disk'], got {}",
            disks.len()
        ));
    }
    if disks[0].find_child("source").and_then(|s| s.attr("file")) != Some(DISK_SRC) {
        return Err(format!("{label}: disk source.file mismatch"));
    }
    if disks[0].find_child("target").and_then(|t| t.attr("bus")) != Some("sata") {
        return Err(format!("{label}: disk target.bus not sata"));
    }
    if !has_valid_nvram(&root) {
        return Err(format!("{label}: nvram not found"));
    }
    let tpms = devices.find_children("tpm");
    if tpms.len() != 1 || tpms[0].attr("model") != Some("tpm-crb") {
        return Err(format!("{label}: invalid tpm"));
    }
    let be = tpms[0]
        .find_child("backend")
        .ok_or_else(|| format!("{label}: tpm missing backend element"))?;
    if be.attr("type") != Some("emulator")
        || be.attr("version") != Some("2.0")
        || be.attr("persistent_state") != Some("yes")
    {
        return Err(format!("{label}: tpm backend attributes mismatch"));
    }
    Ok(())
}

pub fn patch_display_video(xml_text: &str) -> Result<String, String> {
    let mut root = XmlElement::parse(xml_text)?;
    let devices = root
        .find_child_mut("devices")
        .ok_or_else(|| "missing devices".to_string())?;
    let vid = devices
        .find_child_mut("video")
        .ok_or_else(|| "missing video".to_string())?;
    let model = vid
        .find_child_mut("model")
        .ok_or_else(|| "missing video model".to_string())?;
    model.set_attr("edid", "on");
    let res_count = model.find_children("resolution").len();
    if res_count > 1 {
        return Err("More than one resolution child".to_string());
    }
    if let Some(res) = model.find_child_mut("resolution") {
        res.set_attr("x", "1920");
        res.set_attr("y", "1080");
    } else {
        model.push_child(
            XmlElement::new("resolution")
                .with_attr("x", "1920")
                .with_attr("y", "1080"),
        );
    }
    Ok(root.to_xml_string(true))
}

fn run_display(args: &[String]) -> Result<(), String> {
    let mut base = PathBuf::from(DEFAULT_BASE_DIR);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base-dir" => {
                i += 1;
                base = PathBuf::from(args.get(i).ok_or("--base-dir に値が必要")?);
            }
            _ => return Err("No extra CLI args accepted".to_string()),
        }
        i += 1;
    }

    verify_shutoff()?;
    let virsh_xml = run_virsh_readonly(&["dumpxml", DOMAIN, "--inactive"], 15)?;
    let local_path = base.join("win11-current.xml");
    if !local_path.is_file() {
        return Err(format!("Local XML not found: {}", local_path.display()));
    }
    let local_xml = fs::read_to_string(&local_path).map_err(|e| e.to_string())?;
    validate_display_xml(&virsh_xml, "virsh")?;
    validate_display_xml(&local_xml, "local")?;

    let review_dir = base.join("display-review");
    let review = review_directory(&review_dir, "fhd-")?;
    let stage = review.path();

    let mut manifest = Map::new();
    for (label, xml_text) in [("virsh", virsh_xml), ("local", local_xml)] {
        let orig = stage.join(format!("{label}-original.xml"));
        let cand = stage.join(format!("{label}-candidate.xml"));
        write_restricted_file(&orig, &xml_text)?;
        let edited = patch_display_video(&xml_text)?;
        write_restricted_file(&cand, &edited)?;
        run_virt_xml_validate(&cand, 15)?;
        let key = if label == "virsh" {
            "libvirt:win11".to_string()
        } else {
            local_path.to_string_lossy().into_owned()
        };
        manifest.insert(
            key,
            json!({
                "backup": orig.to_string_lossy(),
                "candidate": cand.to_string_lossy(),
                "original_sha256": sha256_bytes(xml_text.as_bytes()),
            }),
        );
    }
    write_restricted_file(
        &stage.join("manifest.json"),
        &serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?,
    )?;
    println!("Staged: {}", review.keep().display());
    Ok(())
}

// ============================================================================
// 4. gpu-passthrough (prepare-gpu-passthrough.py)
// ============================================================================

fn build_gpu_hostdev(function: u32) -> XmlElement {
    let fn_hex = format!("0x{function:x}");
    let mut dev = XmlElement::new("hostdev")
        .with_attr("mode", "subsystem")
        .with_attr("type", "pci")
        .with_attr("managed", "yes");
    dev.push_child(XmlElement::new("driver").with_attr("name", "vfio"));
    let mut source = XmlElement::new("source");
    source.push_child(
        XmlElement::new("address")
            .with_attr("domain", "0x0000")
            .with_attr("bus", "0x0b")
            .with_attr("slot", "0x00")
            .with_attr("function", &fn_hex),
    );
    dev.push_child(source);
    let mut addr = XmlElement::new("address")
        .with_attr("type", "pci")
        .with_attr("domain", "0x0000")
        .with_attr("bus", "0x05")
        .with_attr("slot", "0x00")
        .with_attr("function", &fn_hex);
    if function == 0 {
        addr.set_attr("multifunction", "on");
    }
    dev.push_child(addr);
    dev
}

fn pci_number(addr: &XmlElement, key: &str) -> Result<u32, String> {
    let value = addr.attr(key).unwrap_or("0");
    parse_int_auto(value).ok_or_else(|| format!("PCI アドレスの {key} が不正です: {value}"))
}

pub fn gpu_passthrough_candidate(text: &str) -> Result<String, String> {
    let mut root = XmlElement::parse(text)?;
    validate_base_identity(&root, "target")
        .map_err(|_| "対象 VM の識別子が一致しません".to_string())?;
    if !has_valid_nvram(&root) {
        return Err("既存 NVRAM を維持できません".to_string());
    }
    let devices = root
        .find_child("devices")
        .ok_or_else(|| "devices がありません".to_string())?;
    let disks: Vec<_> = devices
        .child_elements()
        .filter(|el| el.name == "disk" && el.attr("device") == Some("disk"))
        .collect();
    if disks.len() != 1
        || disks[0].find_child("source").and_then(|s| s.attr("file")) != Some(DISK_SRC)
        || disks[0].find_child("target").and_then(|t| t.attr("bus")) != Some("sata")
    {
        return Err("既存 SATA ディスクと一致しません".to_string());
    }
    let tpms = devices.find_children("tpm");
    if tpms.len() != 1 || tpms[0].attr("model") != Some("tpm-crb") {
        return Err("既存 TPM の構成が異なります".to_string());
    }
    let be = tpms[0]
        .find_child("backend")
        .ok_or_else(|| "既存 TPM の構成が異なります".to_string())?;
    if be.attrs.len() != 3
        || be.attr("type") != Some("emulator")
        || be.attr("version") != Some("2.0")
        || be.attr("persistent_state") != Some("yes")
    {
        return Err("既存 TPM の構成が異なります".to_string());
    }
    let has_vnc = devices
        .child_elements()
        .any(|el| el.name == "graphics" && el.attr("type") == Some("vnc"));
    let has_vga = devices.child_elements().any(|el| {
        el.name == "video" && el.find_child("model").and_then(|m| m.attr("type")) == Some("vga")
    });
    if !has_vnc || !has_vga {
        return Err("保守用の VNC と VGA がありません".to_string());
    }
    let has_root_port_5 = devices.child_elements().any(|el| {
        el.name == "controller"
            && el.attr("type") == Some("pci")
            && el.attr("index") == Some("5")
            && el.attr("model") == Some("pcie-root-port")
    });
    if !has_root_port_5 {
        return Err("ゲストの PCIe root port 5 がありません".to_string());
    }

    let gpu_dev = build_gpu_hostdev(0);
    let gpu_canon = gpu_dev.canonical_compact();
    let audio_canon = build_gpu_hostdev(1).canonical_compact();

    let mut assigned: BTreeMap<u32, String> = BTreeMap::new();
    for dev in devices.child_elements() {
        if dev.name == "hostdev" {
            let canon = dev.canonical_compact();
            let func = if canon == gpu_canon {
                Some(0u32)
            } else if canon == audio_canon {
                Some(1u32)
            } else {
                None
            };
            let Some(f) = func else {
                return Err("未知または重複した hostdev があります".to_string());
            };
            if assigned.contains_key(&f) {
                return Err("未知または重複した hostdev があります".to_string());
            }
            assigned.insert(f, canon);
        } else {
            for addr in dev.find_children("address") {
                if addr.attr("type") == Some("pci") && pci_number(addr, "bus")? == 5 {
                    return Err("ゲスト PCI bus 5 は使用中です".to_string());
                }
            }
        }
    }

    if !assigned.is_empty() && !assigned.contains_key(&0) {
        return Err("GPU がなく音声だけが割り当てられています".to_string());
    }
    if root.child_text("on_crash").as_deref().unwrap_or("destroy") != "destroy" {
        return Err("既存の on_crash が destroy と異なります".to_string());
    }

    let mut changed = false;
    {
        let devs_mut = root.find_child_mut("devices").unwrap();
        if assigned.is_empty() {
            devs_mut.push_child(gpu_dev);
            changed = true;
        } else if assigned.contains_key(&1) {
            devs_mut.retain_children(|el| {
                !(el.name == "hostdev" && el.canonical_compact() == audio_canon)
            });
            changed = true;
        }
    }

    for policy in ["on_poweroff", "on_reboot"] {
        let action = root.ensure_child(policy);
        if action.direct_text() != "destroy" {
            action.set_text("destroy");
            changed = true;
        }
    }

    if !changed {
        return Ok(text.to_string());
    }
    root.indent("  ");
    Ok(format!("{}\n", root.to_xml_string(true)))
}

fn run_gpu_passthrough(args: &[String]) -> Result<(), String> {
    let mut base = PathBuf::from(DEFAULT_BASE_DIR);
    let mut output_parent: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base-dir" => {
                i += 1;
                base = PathBuf::from(args.get(i).ok_or("--base-dir に値が必要")?);
            }
            "--output-parent" => {
                i += 1;
                output_parent = Some(PathBuf::from(
                    args.get(i).ok_or("--output-parent に値が必要")?,
                ));
            }
            other => return Err(format!("不明な引数: {other}")),
        }
        i += 1;
    }

    let out_parent = output_parent.unwrap_or_else(|| base.join("gpu-passthrough-review"));
    let state = run_virsh_readonly(&["domstate", DOMAIN], 30)?;
    if state.trim() != "shut off" {
        return Err("VM を正常終了してから実行してください".to_string());
    }
    let libvirt_xml = run_virsh_readonly(&["dumpxml", DOMAIN, "--inactive"], 30)?;
    let local_xml =
        fs::read_to_string(base.join("win11-current.xml")).map_err(|e| e.to_string())?;

    let cand_libvirt = gpu_passthrough_candidate(&libvirt_xml)?;
    let cand_local = gpu_passthrough_candidate(&local_xml)?;

    let review = review_directory(&out_parent, "vfio-")?;
    let stage = review.path();
    let mut manifest = Map::new();
    for (label, orig_txt, cand_txt) in [
        ("libvirt", libvirt_xml, cand_libvirt),
        ("local-current", local_xml, cand_local),
    ] {
        let orig_path = stage.join(format!("{label}-original.xml"));
        let cand_path = stage.join(format!("{label}-candidate.xml"));
        write_restricted_file(&orig_path, &orig_txt)?;
        write_restricted_file(&cand_path, &cand_txt)?;
        run_virt_xml_validate(&cand_path, 30)?;
        manifest.insert(
            label.to_string(),
            json!({
                "backup": orig_path.to_string_lossy(),
                "candidate": cand_path.to_string_lossy(),
                "changed": orig_txt != cand_txt,
                "original_sha256": sha256_bytes(orig_txt.as_bytes()),
            }),
        );
    }
    write_restricted_file(
        &stage.join("manifest.json"),
        &serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?,
    )?;
    println!("{}", review.keep().display());
    Ok(())
}

// ============================================================================
// 5. looking-glass (prepare-looking-glass.py)
// ============================================================================

pub fn looking_glass_candidate(text: &str, iso: Option<&Path>) -> Result<String, String> {
    let mut root = XmlElement::parse(text)?;
    if root.child_text("name").as_deref() != Some(DOMAIN)
        || root.child_text("uuid").as_deref() != Some(UUID)
    {
        return Err("対象VMが一致しません".to_string());
    }
    {
        let devices = root
            .find_child("devices")
            .ok_or_else(|| "対象VMが一致しません".to_string())?;
        let has_tpm = devices.find_children("tpm").into_iter().any(|t| {
            t.find_child("backend")
                .and_then(|b| b.attr("persistent_state"))
                == Some("yes")
        });
        if !has_tpm {
            return Err("既存TPMがありません".to_string());
        }
        if !devices
            .child_elements()
            .any(|el| el.name == "graphics" && el.attr("type") == Some("vnc"))
        {
            return Err("保守用VNCがありません".to_string());
        }
        if devices
            .child_elements()
            .any(|el| el.name == "input" && el.attr("type") == Some("tablet"))
        {
            return Err(
                "Looking Glass は絶対座標タブレットに非対応です。PS/2 マウス・キーボードを残し、タブレットを別途取り外してください"
                    .to_string(),
            );
        }
        if devices.find_child("shmem").is_some()
            || devices
                .child_elements()
                .any(|el| el.name == "graphics" && el.attr("type") == Some("spice"))
        {
            return Err("共有メモリまたはSPICEが既にあります。二重追加しません".to_string());
        }
        for dev in devices.child_elements() {
            for addr in dev.find_children("address") {
                if addr.attr("type") == Some("pci")
                    && pci_number(addr, "bus")? == 0
                    && pci_number(addr, "slot")? == 5
                {
                    return Err("追加先のPCIスロットが使用中です".to_string());
                }
            }
        }
        if let Some(_iso_path) = iso {
            if devices
                .child_elements()
                .any(|el| el.name == "disk" && el.attr("device") == Some("cdrom"))
            {
                return Err("既存のCDドライブがあります。上書きしません".to_string());
            }
            for disk in devices.find_children("disk") {
                let uses_sdb = disk.find_child("target").and_then(|t| t.attr("dev")) == Some("sdb");
                let uses_unit1 = disk
                    .find_children("address")
                    .into_iter()
                    .any(|a| a.attr("type") == Some("drive") && a.attr("unit") == Some("1"));
                if uses_sdb || uses_unit1 {
                    return Err("導入CDの追加先は使用中です".to_string());
                }
            }
        }
    }

    let baseline = root.clone();
    let original_count = baseline.find_child("devices").unwrap().children.len();
    {
        let devs = root.find_child_mut("devices").unwrap();
        let mut shmem = XmlElement::new("shmem").with_attr("name", "looking-glass-win11");
        shmem.push_child(XmlElement::new("model").with_attr("type", "ivshmem-plain"));
        shmem.push_child(
            XmlElement::new("size")
                .with_attr("unit", "M")
                .with_text("128"),
        );
        shmem.push_child(
            XmlElement::new("address")
                .with_attr("type", "pci")
                .with_attr("domain", "0x0000")
                .with_attr("bus", "0x00")
                .with_attr("slot", "0x05")
                .with_attr("function", "0x0"),
        );
        devs.push_child(shmem);

        let mut spice = XmlElement::new("graphics")
            .with_attr("type", "spice")
            .with_attr("autoport", "yes")
            .with_attr("listen", "127.0.0.1");
        spice.push_child(
            XmlElement::new("listen")
                .with_attr("type", "address")
                .with_attr("address", "127.0.0.1"),
        );
        spice.push_child(XmlElement::new("image").with_attr("compression", "off"));
        devs.push_child(spice);

        if let Some(iso_path) = iso {
            let resolved = fs::canonicalize(iso_path).unwrap_or_else(|_| iso_path.to_path_buf());
            let mut cd = XmlElement::new("disk")
                .with_attr("type", "file")
                .with_attr("device", "cdrom");
            cd.push_child(
                XmlElement::new("driver")
                    .with_attr("name", "qemu")
                    .with_attr("type", "raw"),
            );
            cd.push_child(
                XmlElement::new("source").with_attr("file", resolved.to_string_lossy().as_ref()),
            );
            cd.push_child(
                XmlElement::new("target")
                    .with_attr("dev", "sdb")
                    .with_attr("bus", "sata"),
            );
            cd.push_child(XmlElement::new("readonly"));
            cd.push_child(
                XmlElement::new("address")
                    .with_attr("type", "drive")
                    .with_attr("controller", "0")
                    .with_attr("bus", "0")
                    .with_attr("target", "0")
                    .with_attr("unit", "1"),
            );
            devs.push_child(cd);
        }
    }

    let mut stripped = root.clone();
    stripped
        .find_child_mut("devices")
        .unwrap()
        .children
        .truncate(original_count);
    if stripped != baseline {
        return Err("追加要素以外の設定が変更されました".to_string());
    }

    root.indent("  ");
    Ok(format!("{}\n", root.to_xml_string(true)))
}

fn run_looking_glass(args: &[String]) -> Result<(), String> {
    let mut pos = Vec::new();
    let mut iso: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--iso" => {
                i += 1;
                iso = Some(PathBuf::from(args.get(i).ok_or("--iso に値が必要")?));
            }
            other if other.starts_with('-') => return Err(format!("不明なオプション: {other}")),
            other => pos.push(PathBuf::from(other)),
        }
        i += 1;
    }
    if pos.len() != 2 {
        return Err(
            "使用方法: win11-prepare looking-glass <original> <output> [--iso ISO]".to_string(),
        );
    }
    if let Some(iso_path) = &iso {
        if !iso_path.is_file() {
            return Err("導入ISOがありません".to_string());
        }
    }
    let original_text = fs::read_to_string(&pos[0]).map_err(|e| e.to_string())?;
    let cand = looking_glass_candidate(&original_text, iso.as_deref())?;
    write_restricted_file(&pos[1], &cand)?;
    Ok(())
}

// ============================================================================
// 6. performance (prepare-performance.py)
// ============================================================================

pub fn patch_performance_xml(xml_text: &str) -> Result<String, String> {
    let mut root = XmlElement::parse(xml_text)?;
    validate_base_identity(&root, "performance")?;

    {
        let devices = root
            .find_child_mut("devices")
            .ok_or_else(|| "missing devices".to_string())?;
        let mut disk_idx = None;
        let mut disk_count = 0;
        for (idx, child) in devices.children.iter().enumerate() {
            if let XmlNode::Element(el) = child {
                if el.name == "disk" && el.attr("device") == Some("disk") {
                    disk_count += 1;
                    disk_idx = Some(idx);
                }
            }
        }
        if disk_count != 1 {
            return Err(format!("expected exactly 1 disk, got {disk_count}"));
        }
        let disk = match &mut devices.children[disk_idx.unwrap()] {
            XmlNode::Element(el) => el,
            _ => unreachable!(),
        };
        if disk.find_child("source").and_then(|s| s.attr("file")) != Some(DISK_SRC) {
            return Err("disk source mismatch".to_string());
        }
        if disk.find_child("target").and_then(|t| t.attr("bus")) != Some("sata") {
            return Err("disk target bus is not sata".to_string());
        }
        let drv = disk
            .find_child_mut("driver")
            .ok_or_else(|| "disk missing driver element".to_string())?;
        drv.set_attr("cache", "none");
        drv.set_attr("io", "native");
        drv.set_attr("discard", "unmap");
    }

    {
        let features = root
            .find_child_mut("features")
            .ok_or_else(|| "missing features element".to_string())?;
        let hyperv = features
            .find_child_mut("hyperv")
            .ok_or_else(|| "missing hyperv element".to_string())?;
        if hyperv.attr("mode") != Some("custom") {
            return Err(format!(
                "hyperv mode is {:?}, expected custom",
                hyperv.attr("mode")
            ));
        }
        for name in ["vpindex", "runtime", "synic", "stimer", "tlbflush", "ipi"] {
            let el = hyperv.ensure_child(name);
            el.set_attr("state", "on");
        }
        if let Some(stimer) = hyperv.find_child_mut("stimer") {
            let direct = stimer.ensure_child("direct");
            direct.set_attr("state", "on");
        }
    }

    let op = root
        .find_child_mut("on_poweroff")
        .ok_or_else(|| "missing on_poweroff".to_string())?;
    op.set_text("destroy");

    Ok(root.to_xml_string(true))
}

pub fn patch_performance_json(orig_content: &str) -> Result<String, String> {
    let mut data: Value = serde_json::from_str(orig_content).map_err(|e| e.to_string())?;
    let obj = data
        .as_object_mut()
        .ok_or_else(|| "Expected JSON object".to_string())?;
    if !obj.contains_key("idle_unload_s") {
        obj.insert("idle_unload_s".to_string(), json!(DEFAULT_IDLE_UNLOAD_S));
    }
    let text = serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?;
    Ok(format!("{text}\n"))
}

fn run_performance(args: &[String]) -> Result<(), String> {
    let mut base = PathBuf::from(DEFAULT_BASE_DIR);
    let mut json_paths: Vec<PathBuf> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base-dir" => {
                i += 1;
                base = PathBuf::from(args.get(i).ok_or("--base-dir に値が必要")?);
            }
            "--strata-json" => {
                i += 1;
                json_paths.push(PathBuf::from(
                    args.get(i).ok_or("--strata-json に値が必要")?,
                ));
            }
            other => return Err(format!("不明な引数: {other}")),
        }
        i += 1;
    }
    if json_paths.is_empty() {
        json_paths.push(PathBuf::from(DEFAULT_STRATA_JSON));
    }

    let review_dir = base.join("performance-review");
    let review = review_directory(&review_dir, "perf-")?;
    let perf_dir = review.path();

    let mut manifest = Map::new();
    let virsh_xml = run_virsh_readonly(&["dumpxml", DOMAIN, "--inactive"], 10)?;
    let local_xml_path = base.join("win11-current.xml");
    if !local_xml_path.is_file() {
        return Err(format!("missing {}", local_xml_path.display()));
    }
    let local_xml = fs::read_to_string(&local_xml_path).map_err(|e| e.to_string())?;

    for (label, xml_text) in [("virsh-inactive", virsh_xml), ("local-current", local_xml)] {
        let orig_path = perf_dir.join(format!("{label}-original.xml"));
        let cand_path = perf_dir.join(format!("{label}-candidate.xml"));
        write_restricted_file(&orig_path, &xml_text)?;
        let patched = patch_performance_xml(&xml_text)?;
        write_restricted_file(&cand_path, &patched)?;
        run_virt_xml_validate(&cand_path, 15)?;
        let key = if label == "virsh-inactive" {
            "libvirt:win11".to_string()
        } else {
            local_xml_path.to_string_lossy().into_owned()
        };
        manifest.insert(
            key,
            json!({
                "backup": orig_path.to_string_lossy(),
                "candidate": cand_path.to_string_lossy(),
            }),
        );
    }

    for jpath in json_paths {
        if !jpath.is_file() {
            return Err(format!("missing JSON config: {}", jpath.display()));
        }
        let orig_content = fs::read_to_string(&jpath).map_err(|e| e.to_string())?;
        let stem = jpath
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("strata");
        let orig_path = perf_dir.join(format!("{stem}-original.json"));
        let cand_path = perf_dir.join(format!("{stem}-candidate.json"));
        write_restricted_file(&orig_path, &orig_content)?;
        let cand_content = patch_performance_json(&orig_content)?;
        write_restricted_file(&cand_path, &cand_content)?;
        manifest.insert(
            jpath.to_string_lossy().into_owned(),
            json!({
                "backup": orig_path.to_string_lossy(),
                "candidate": cand_path.to_string_lossy(),
            }),
        );
    }

    println!("{}", review.keep().display());
    println!(
        "{}",
        serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?
    );
    Ok(())
}

// ============================================================================
// 7. migrate-to-virtio (migrate-to-virtio.sh GUARD)
// ============================================================================

const VIRTIO_GUARD_MSG: &str = "\
[GUARD] migrate-to-virtio は移行を実行しません。

理由:
  - 現在の VM に iothreads が未定義 (旧スクリプトは iothread='1' を参照)
  - PCI アドレスがハードコード (衝突リスク)
  - バックアップを上書き (既存バックアップ消失)
  - viostor boot-start が start=system と誤記 (正: start=boot / Start=0)

安全な virtio-blk 移行の前提条件:
  - SATA ブートを維持しつつ、補助 virtio ディスクをアタッチし、
    署名済み viostor ドライバーが実際にバインドすることを検証済みであること。
  - sc.exe config viostor start=boot (Start=0) が適用済みであること。
  - 一意なバックアップが保持されていること。
  - オフライン移行時に有効な <iothreads> 宣言と PCI アドレス明示割り当て、
    およびテスト済みロールバック手順が用意されていること。

現在の SATA 構成はそのまま利用可能です。このコマンドは何も変更しません。";

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!(
            "使用方法: win11-prepare {{audio|bitlocker|display|gpu-passthrough|looking-glass|performance|migrate-to-virtio}} [args...]"
        );
        return if args.is_empty() { 2 } else { 0 };
    }

    let sub = args[0].as_str();
    let rest = &args[1..];
    let res = match sub {
        "audio" => run_audio(rest),
        "bitlocker" => run_bitlocker(rest),
        "display" => run_display(rest),
        "gpu-passthrough" => run_gpu_passthrough(rest),
        "looking-glass" => run_looking_glass(rest),
        "performance" => run_performance(rest),
        "migrate-to-virtio" => {
            eprintln!("{VIRTIO_GUARD_MSG}");
            return 1;
        }
        other => Err(format!("不明なサブコマンド: {other}")),
    };

    match res {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("ERROR: {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE_XML: &str = r#"<?xml version='1.0' encoding='utf-8'?>
<domain xmlns:ns0="http://libosinfo.org/xmlns/libvirt/domain/1.0" type="kvm">
  <name>win11</name>
  <uuid>62d7971a-cb77-4a47-9386-c6b1e4d3a3fb</uuid>
  <metadata>
    <ns0:libosinfo>
      <ns0:os id="http://microsoft.com/win/11" />
    </ns0:libosinfo>
  </metadata>
  <os firmware="efi">
    <nvram>/var/lib/libvirt/qemu/nvram/win11_VARS.fd</nvram>
  </os>
  <features>
    <acpi />
    <hyperv mode="custom">
      <relaxed state="on" />
    </hyperv>
  </features>
  <on_poweroff>restart</on_poweroff>
  <on_crash>destroy</on_crash>
  <devices>
    <disk type="file" device="disk">
      <driver name="qemu" type="qcow2" />
      <source file="/home/takeshi/vms/Windows11/Windows11.qcow2" />
      <target dev="sda" bus="sata" />
    </disk>
    <controller type="pci" index="5" model="pcie-root-port" />
    <interface type="network">
      <address type="pci" domain="0x0000" bus="0x01" slot="0x00" function="0x0" />
    </interface>
    <input type="mouse" bus="ps2" />
    <input type="keyboard" bus="ps2" />
    <tpm model="tpm-crb">
      <backend type="emulator" version="2.0" persistent_state="yes" />
    </tpm>
    <graphics type="vnc" port="-1" autoport="yes" listen="127.0.0.1" />
    <sound model="ich9">
      <address type="pci" domain="0x0000" bus="0x00" slot="0x04" function="0x0" />
    </sound>
    <video>
      <model type="vga" vram="16384" heads="1" primary="yes">
        <acceleration accel3d="no" />
      </model>
      <address type="pci" domain="0x0000" bus="0x00" slot="0x01" function="0x0" />
    </video>
  </devices>
</domain>"#;

    #[test]
    fn gpu_passthrough_adds_only_gpu_and_handles_legacy_pair_idempotently() {
        let cand = gpu_passthrough_candidate(BASE_XML).unwrap();
        let root = XmlElement::parse(&cand).unwrap();
        assert_eq!(root.child_text("on_poweroff").as_deref(), Some("destroy"));
        assert_eq!(root.child_text("on_reboot").as_deref(), Some("destroy"));
        let hostdevs = root.find_child("devices").unwrap().find_children("hostdev");
        assert_eq!(hostdevs.len(), 1);
        assert_eq!(hostdevs[0].attr("managed"), Some("yes"));

        // Second application is byte-for-byte idempotent
        assert_eq!(gpu_passthrough_candidate(&cand).unwrap(), cand);

        // Legacy audio function 0x1 is stripped while preserving GPU function 0x0
        let audio = build_gpu_hostdev(1).to_xml_string(false);
        let with_audio = cand.replace("</devices>", &format!("{audio}</devices>"));
        let migrated = gpu_passthrough_candidate(&with_audio).unwrap();
        let migrated_root = XmlElement::parse(&migrated).unwrap();
        assert_eq!(
            migrated_root
                .find_child("devices")
                .unwrap()
                .find_children("hostdev")
                .len(),
            1
        );

        // Conflicting on_crash fails
        let bad_crash = BASE_XML.replace(
            "<on_crash>destroy</on_crash>",
            "<on_crash>restart</on_crash>",
        );
        assert!(gpu_passthrough_candidate(&bad_crash).is_err());

        // Occupied PCI bus 5 fails
        let bad_bus = BASE_XML.replace("bus=\"0x01\"", "bus=\"0x05\"");
        assert!(gpu_passthrough_candidate(&bad_bus).is_err());

        let bad_tpm = BASE_XML.replace(
            "persistent_state=\"yes\"",
            "persistent_state=\"yes\" debug=\"1\"",
        );
        assert!(gpu_passthrough_candidate(&bad_tpm).is_err());
    }

    #[test]
    fn looking_glass_candidate_adds_shmem_spice_and_optional_iso() {
        let base_doc = XmlElement::parse(BASE_XML).unwrap();
        let cand_text = looking_glass_candidate(BASE_XML, None).unwrap();
        let mut cand_doc = XmlElement::parse(&cand_text).unwrap();
        let devs = cand_doc.find_child_mut("devices").unwrap();
        assert_eq!(devs.find_children("shmem").len(), 1);
        assert_eq!(
            devs.find_children("graphics")
                .into_iter()
                .filter(|g| g.attr("type") == Some("spice"))
                .count(),
            1
        );
        devs.retain_children(|el| {
            !(el.name == "shmem" || (el.name == "graphics" && el.attr("type") == Some("spice")))
        });
        assert!(cand_doc.structural_eq(&base_doc));

        // Duplicate rejection
        assert!(looking_glass_candidate(&cand_text, None).is_err());

        let occupied = BASE_XML.replace("bus=\"0x00\" slot=\"0x01\"", "slot=\"0x05\"");
        assert!(looking_glass_candidate(&occupied, None).is_err());
        let invalid = BASE_XML.replace("bus=\"0x00\" slot=\"0x01\"", "bus=\"?\" slot=\"0x05\"");
        assert!(looking_glass_candidate(&invalid, None).is_err());

        // Rejects tablet
        let with_tablet = BASE_XML.replace(
            "</devices>",
            "<input type=\"tablet\" bus=\"usb\"/></devices>",
        );
        assert!(looking_glass_candidate(&with_tablet, None)
            .unwrap_err()
            .contains("タブレット"));

        // Optional ISO mounts read-only SATA sdb
        let with_iso =
            looking_glass_candidate(BASE_XML, Some(Path::new("/example/setup.iso"))).unwrap();
        let iso_doc = XmlElement::parse(&with_iso).unwrap();
        let cd = iso_doc
            .find_child("devices")
            .unwrap()
            .find_children("disk")
            .into_iter()
            .find(|d| d.attr("device") == Some("cdrom"))
            .unwrap();
        assert!(cd.find_child("readonly").is_some());
        assert_eq!(
            cd.find_child("target").and_then(|t| t.attr("bus")),
            Some("sata")
        );
    }

    #[test]
    fn audio_display_bitlocker_and_performance_patch_cleanly() {
        let audio_patched = patch_audio(BASE_XML).unwrap();
        let a_doc = XmlElement::parse(&audio_patched).unwrap();
        let a_devs = a_doc.find_child("devices").unwrap();
        assert_eq!(
            a_devs.find_child("audio").and_then(|a| a.attr("type")),
            Some("pipewire")
        );

        validate_display_xml(BASE_XML, "test").unwrap();
        let disp_patched = patch_display_video(BASE_XML).unwrap();
        let d_doc = XmlElement::parse(&disp_patched).unwrap();
        let model = d_doc
            .find_child("devices")
            .unwrap()
            .find_child("video")
            .unwrap()
            .find_child("model")
            .unwrap();
        assert_eq!(model.attr("edid"), Some("on"));
        assert_eq!(
            model.find_child("resolution").and_then(|r| r.attr("x")),
            Some("1920")
        );

        let no_tpm = BASE_XML.replace(
            "<tpm model=\"tpm-crb\">\n      <backend type=\"emulator\" version=\"2.0\" persistent_state=\"yes\" />\n    </tpm>",
            "",
        );
        validate_bitlocker_xml(&no_tpm, "no_tpm").unwrap();
        let with_tpm = add_tpm_if_absent(&no_tpm).unwrap();
        validate_bitlocker_xml(&with_tpm, "with_tpm").unwrap();

        let perf_xml = patch_performance_xml(BASE_XML).unwrap();
        let p_doc = XmlElement::parse(&perf_xml).unwrap();
        assert_eq!(p_doc.child_text("on_poweroff").as_deref(), Some("destroy"));

        let filled = patch_performance_json("{\"model\": \"v31\"}\n").unwrap();
        assert!(filled.contains("\"idle_unload_s\": 600"));
        let preserved = patch_performance_json("{\"idle_unload_s\": 900}\n").unwrap();
        assert!(preserved.contains("\"idle_unload_s\": 900"));
    }
}
