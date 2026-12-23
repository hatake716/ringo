use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{optional_sysfs, pci_driver, AUDIO, GPU, HOST_GPU};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VfioMode {
    Identity,
    Inspect,
    Check,
    Reserve,
}

impl VfioMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "identity" => Some(Self::Identity),
            "inspect" => Some(Self::Inspect),
            "check" => Some(Self::Check),
            "reserve" => Some(Self::Reserve),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Inspect => "inspect",
            Self::Check => "check",
            Self::Reserve => "reserve",
        }
    }
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

fn expect_attr(dev: &Path, attr: &str, expected: &str) -> Result<(), (i32, String)> {
    let path = dev.join(attr);
    let actual = fs::read_to_string(&path).ok();
    if actual.as_deref().map(str::trim) == Some(expected) {
        Ok(())
    } else {
        Err((
            1,
            format!(
                "{}/{} が期待値 {expected} と異なります",
                dev.display(),
                attr
            ),
        ))
    }
}

fn check_connected_monitors(gpu: &Path) -> Result<(), (i32, String)> {
    let Some(cards) = optional_sysfs(fs::read_dir(gpu.join("drm"))).map_err(|e| (1, e))? else {
        return Ok(());
    };
    for card in cards {
        let card = card.map_err(|e| (1, e.to_string()))?;
        if !card.file_name().to_string_lossy().starts_with("card") {
            continue;
        }
        let Some(connectors) = optional_sysfs(fs::read_dir(card.path())).map_err(|e| (1, e))?
        else {
            continue;
        };
        for connector in connectors {
            let connector = connector.map_err(|e| (1, e.to_string()))?;
            let name = connector.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("card") && name.contains('-') {
                let status = optional_sysfs(fs::read_to_string(connector.path().join("status")))
                    .map_err(|e| (1, e))?;
                if status.as_deref().map(str::trim) == Some("connected") {
                    return Err((1, "ASRock 側にモニターが接続されています".to_string()));
                }
            }
        }
    }
    Ok(())
}

pub fn run_args(args: &[String]) -> Result<String, (i32, String)> {
    if args.len() > 2 {
        return Err((
            2,
            "使用方法: win11-vfio {identity|inspect|check|reserve} [sysfs]".to_string(),
        ));
    }
    let mode_str = args.first().map(String::as_str).unwrap_or("check");
    let mode = VfioMode::parse(mode_str).ok_or_else(|| {
        (
            2,
            "使用方法: win11-vfio {identity|inspect|check|reserve} [sysfs]".to_string(),
        )
    })?;
    let sysfs = args
        .get(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/sys"));
    run(mode, &sysfs)
}

pub fn run(mode: VfioMode, sysfs: &Path) -> Result<String, (i32, String)> {
    let pci = sysfs.join("bus/pci/devices");
    let host = pci.join(HOST_GPU);
    let gpu = pci.join(GPU);
    let audio = pci.join(AUDIO);

    expect_attr(&host, "vendor", "0x1002")?;
    expect_attr(&host, "device", "0x747e")?;
    expect_attr(&host, "subsystem_vendor", "0x1043")?;
    expect_attr(&host, "subsystem_device", "0x060d")?;

    expect_attr(&gpu, "vendor", "0x1002")?;
    expect_attr(&gpu, "device", "0x747e")?;
    expect_attr(&gpu, "subsystem_vendor", "0x1849")?;
    expect_attr(&gpu, "subsystem_device", "0x5324")?;
    expect_attr(&gpu, "boot_vga", "0")?;

    expect_attr(&audio, "vendor", "0x1002")?;
    expect_attr(&audio, "device", "0xab30")?;

    let gpu_iommu = gpu.join("iommu_group");
    let audio_iommu = audio.join("iommu_group");
    let host_iommu = host.join("iommu_group");
    if !is_symlink(&gpu_iommu) || !is_symlink(&audio_iommu) || !is_symlink(&host_iommu) {
        return Err((1, "IOMMU が無効です".to_string()));
    }
    let group = fs::canonicalize(&gpu_iommu).map_err(|_| (1, "IOMMU が無効です".to_string()))?;
    let audio_group =
        fs::canonicalize(&audio_iommu).map_err(|_| (1, "IOMMU が無効です".to_string()))?;
    let host_group =
        fs::canonicalize(&host_iommu).map_err(|_| (1, "IOMMU が無効です".to_string()))?;

    if group != audio_group {
        return Err((1, "GPU と音声の IOMMU グループが異なります".to_string()));
    }
    if group == host_group {
        return Err((1, "ホスト GPU と同じ IOMMU グループです".to_string()));
    }

    let members_dir = group.join("devices");
    let members =
        fs::read_dir(&members_dir).map_err(|e| (1, format!("IOMMU グループを読めません: {e}")))?;
    let mut found_gpu = false;
    let mut found_audio = false;
    for entry in members {
        let entry = entry.map_err(|e| (1, format!("IOMMU グループの列挙に失敗: {e}")))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        match name.as_str() {
            GPU => {
                found_gpu = true;
                continue;
            }
            AUDIO => {
                found_audio = true;
                continue;
            }
            _ => {}
        }
        let class = fs::read_to_string(entry.path().join("class"))
            .map_err(|e| (1, format!("{name}/class を読めません: {e}")))?;
        let trimmed = class.trim();
        if trimmed != "0x060000" && trimmed != "0x060400" {
            return Err((
                1,
                format!("IOMMU グループに別のエンドポイントがあります: {name}"),
            ));
        }
    }

    if !found_gpu || !found_audio {
        return Err((
            1,
            "IOMMU グループ内の GPU と音声を確認できません".to_string(),
        ));
    }

    if mode != VfioMode::Identity {
        check_connected_monitors(&gpu)?;
    }

    if mode != VfioMode::Reserve {
        if pci_driver(&host).map_err(|e| (1, e))?.as_deref() != Some("amdgpu") {
            return Err((1, "ASUS 側が amdgpu で動作していません".to_string()));
        }
        if mode == VfioMode::Check {
            if pci_driver(&gpu).map_err(|e| (1, e))?.as_deref() != Some("vfio-pci") {
                return Err((1, format!("{GPU} が vfio-pci に接続されていません")));
            }
            if let Some(audio_drv) = pci_driver(&audio).map_err(|e| (1, e))? {
                if audio_drv != "pci-stub" {
                    return Err((
                        1,
                        format!("{AUDIO} が {audio_drv} です (引き渡し時は pci-stub が必要)"),
                    ));
                }
            }
        }
        return Ok(format!("win11-vfio: {} 検査に合格しました", mode.as_str()));
    }

    for (bdf, dev) in [(GPU, &gpu), (AUDIO, &audio)] {
        if pci_driver(dev).map_err(|e| (1, e))?.is_some() {
            return Err((1, format!("{bdf} には既にドライバーが接続されています")));
        }
    }

    fs::write(audio.join("driver_override"), "pci-stub\n").map_err(|e| {
        (
            1,
            format!("{AUDIO}/driver_override への書き込みに失敗: {e}"),
        )
    })?;
    fs::write(gpu.join("driver_override"), "vfio-pci\n")
        .map_err(|e| (1, format!("{GPU}/driver_override への書き込みに失敗: {e}")))?;

    for module in ["vfio-pci", "vfio_iommu_type1", "pci_stub"] {
        let status = Command::new("modprobe")
            .arg(module)
            .status()
            .map_err(|e| (1, format!("modprobe {module} の起動に失敗: {e}")))?;
        if !status.success() {
            return Err((1, format!("modprobe {module} が失敗しました")));
        }
    }

    let drivers_probe = sysfs.join("bus/pci/drivers_probe");
    for (bdf, dev) in [(GPU, &gpu), (AUDIO, &audio)] {
        if pci_driver(dev).map_err(|e| (1, e))?.is_none() {
            fs::write(&drivers_probe, format!("{bdf}\n"))
                .map_err(|e| (1, format!("drivers_probe ({bdf}) に失敗: {e}")))?;
        }
    }

    if pci_driver(&gpu).map_err(|e| (1, e))?.as_deref() != Some("vfio-pci") {
        return Err((1, format!("{GPU} の VFIO 予約に失敗しました")));
    }
    if pci_driver(&audio).map_err(|e| (1, e))?.as_deref() != Some("pci-stub") {
        return Err((1, format!("{AUDIO} の pci-stub 予約に失敗しました")));
    }

    Ok(
        "win11-vfio: ASRock の GPU を vfio-pci、音声を pci-stub に予約しました。ASUS 側は変更していません"
            .to_string(),
    )
}
