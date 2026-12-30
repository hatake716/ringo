//! Single-binary Rust wrapper for Steam dual-GPU rendering + Lossless Scaling FG.

mod gpu;
mod lossless_dll;
mod vdf;
mod vulkan_uuid;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};

use gpu::{
    gpu_ready, normalize_pci, pci_to_dri_prime, pci_to_lsfg, read_pcie_bandwidth_score,
    read_pcie_link_info, read_power_profile, scan_render_nodes, validate_gpu_class, validate_pci,
    GpuLease, DEFAULT_GPU_LOCK_PATH, DEFAULT_SYSFS_ROOT,
};
use lossless_dll::{find_dll_from_env, run_find_dll_cli};
use vulkan_uuid::{resolve_render_gpu_uuid, run_gpu_uuid_cli};

const DEFAULT_LAYER_DIR: &str = "/run/current-system/sw/share/lsfg-vk-dual-gpu/implicit_layer.d";
const DEFAULT_EXCLUDE_PROCESSES: &str = "msedgewebview2.exe,explorer.exe,services.exe,\
winedevice.exe,plugplay.exe,svchost.exe,rpcss.exe,tabtip.exe,conhost.exe,wineboot.exe,\
rundll32.exe,steam.exe,steamwebhelper,gameoverlayui,crashhandler,fossilize_replay,\
xalia.exe,ffxivlauncher64.exe,ffxivlauncher.exe,ffxivboot64.exe,ffxivboot.exe";

const SIGHUP: i32 = 1;
const SIGINT: i32 = 2;
const SIGQUIT: i32 = 3;
const SIGTERM: i32 = 15;
const SIG_IGN: usize = 1;
const SA_RESTART: i32 = 0x1000_0000;

#[repr(C)]
struct Sigaction {
    sa_handler: usize,
    sa_mask: [u64; 16],
    sa_flags: i32,
    sa_restorer: usize,
}

extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
    fn sigaction(sig: i32, act: *const Sigaction, oldact: *mut Sigaction) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

static CHILD_PID: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward_term_signal(sig: i32) {
    let pid = CHILD_PID.load(Ordering::Acquire);
    if pid > 0 {
        unsafe {
            kill(pid, sig);
        }
    }
}

fn install_child_signal_handlers() {
    unsafe {
        signal(SIGINT, SIG_IGN);
        signal(SIGQUIT, SIG_IGN);
        let sa = Sigaction {
            sa_handler: forward_term_signal as *const () as usize,
            sa_mask: [0; 16],
            sa_flags: SA_RESTART,
            sa_restorer: 0,
        };
        sigaction(SIGTERM, &sa, std::ptr::null_mut());
        sigaction(SIGHUP, &sa, std::ptr::null_mut());
    }
}

fn layer_dir() -> &'static str {
    option_env!("STEAM_DUAL_GPU_LAYER_DIR").unwrap_or(DEFAULT_LAYER_DIR)
}

fn cli_bin() -> Option<&'static str> {
    option_env!("STEAM_DUAL_GPU_CLI").filter(|s| !s.is_empty())
}

fn gamemoderun_bin() -> &'static str {
    option_env!("STEAM_DUAL_GPU_GAMEMODERUN").unwrap_or("gamemoderun")
}

fn print_usage() {
    print!(
        "\
使い方: steam-dual-gpu [オプション] -- <コマンド>
       steam-dual-gpu [オプション] %command%   (Steam 起動オプション用)
       steam-dual-gpu --doctor                 (動作環境診断)

オプション:
  --role <mode>                   GPU 役割分担 (auto|display-render|compute-render|single-fg|single-native)
                                  - auto:           PCIe 帯域を検出し最適構成を自動選択 [既定]
                                                    (B550 PCIe 3.0 x4 時は single-native で無加工・低遅延起動、
                                                     広帯域 PCIe 時は display-render で分担)
                                  - display-render: 表示側(ASUS)で描画・ASRockでFG
                                  - compute-render: ASRockで描画・ASUSでFG
                                  - single-fg:      単体GPUで描画+FG (PCIe転送なし)
                                  - single-native:  表示側GPUのみでネイティブ起動 (FG 無効)
  --render-pci <PCI>              描画 GPU を指定 (既定は --role に従う、VM 使用中は ASUS)
  --fg-pci <PCI>                  FG GPU を指定 (既定は --role に従う、VM 使用時は FG なし)
  --fg                            狭帯域 PCIe 環境でも auto 時に単体 FG を強制有効化
  --multiplier <2..8>             フレーム生成の倍率 (デフォルト: 2)
  --flow-scale <0.25..1.0>        オプティカルフロー解像度倍率 (デフォルト: 1.0、単体FG最適化時は 0.75)
  --performance-mode              パフォーマンスモードを有効化 (デフォルト)
  --quality-mode                  クオリティモード (performance_mode=0)
  --no-fp16                       FP16 演算を無効化 (LSFGVK_NO_FP16=1)
  --pacing <vsync>                フレームペーシング方式 (デフォルト: vsync)
  --no-override-present-mode      PresentMode の FIFO 強制上書きを無効化
  --preserve-swapchain-image-count スワップチェーン画像数を増やさない
  --color-space <mode>            色空間 (srgb|hdr10|scrgb|dcip3)
  --transfer-function <mode>      伝達関数 (srgb|linear|pq|hlg|scrgbnl|dcip3)
  --hdr                           HDR10 + PQ ショートカット (--color-space hdr10 --transfer-function pq)
  --log-level <level>             ログレベル (debug|info|warning|error)
  --log-file <path>               ログ出力ファイル
  --exclude <csv>                 FG を無効化する補助プロセス名 (カンマ区切りで追加)
  --no-exclude                    既定の補助プロセス除外リストを無効化
  --use-config                    LSFGVK_ENV=1 を使わず conf.toml のプロファイルを使用
  --dll <path>                    lsfg-vk.dll / Lossless.dll のパス (省略時は自動検出)
  --no-fg                         FG を無効化し描画 GPU だけで通常起動
  --no-gamemode                   gamemoderun を使わない
  --no-dxvk-filter                DXVK の描画 GPU 絞り込みを無効化 (個別対処用)
  --print-env                     設定を表示して終了 (dry run)
  --doctor                        GPU・リース・DLL・レイヤーを診断して終了
  --help                          このヘルプを表示

例:
  # Steam 起動オプション (ホストの Radeon を自動検出、GameMode 有効)
  steam-dual-gpu %command%

  # 3 倍生成 + クオリティモード
  steam-dual-gpu --multiplier 3 --quality-mode %command%

  # FG なしで環境だけ確認
  steam-dual-gpu --no-fg --print-env -- echo ok
"
    );
}

#[derive(Debug)]
struct CliOptions {
    role: String,
    render_pci: String,
    fg_pci: String,
    multiplier: String,
    flow_scale: String,
    explicit_flow_scale: bool,
    performance_mode: bool,
    no_fp16: bool,
    pacing: String,
    no_override_present_mode: bool,
    preserve_swapchain_image_count: bool,
    color_space: Option<String>,
    transfer_function: Option<String>,
    log_level: Option<String>,
    log_file: Option<String>,
    exclude: Vec<String>,
    no_exclude: bool,
    use_config: bool,
    dll_path: String,
    fg: bool,
    no_fg: bool,
    no_gamemode: bool,
    no_dxvk_filter: bool,
    print_env: bool,
    game_cmd: Vec<OsString>,
}

impl Default for CliOptions {
    fn default() -> Self {
        Self {
            role: "auto".to_string(),
            render_pci: String::new(),
            fg_pci: String::new(),
            multiplier: "2".to_string(),
            flow_scale: "1.0".to_string(),
            explicit_flow_scale: false,
            performance_mode: true,
            no_fp16: false,
            pacing: "vsync".to_string(),
            no_override_present_mode: false,
            preserve_swapchain_image_count: false,
            color_space: None,
            transfer_function: None,
            log_level: None,
            log_file: None,
            exclude: Vec::new(),
            no_exclude: false,
            use_config: false,
            dll_path: String::new(),
            fg: false,
            no_fg: false,
            no_gamemode: false,
            no_dxvk_filter: false,
            print_env: false,
            game_cmd: Vec::new(),
        }
    }
}

fn take_opt_value(
    args: &[OsString],
    idx: &mut usize,
    flag: &str,
    err_msg: &str,
) -> Result<String, String> {
    *idx += 1;
    let Some(val) = args.get(*idx) else {
        return Err(format!("{flag}: {err_msg}"));
    };
    let s = val.to_string_lossy().into_owned();
    if s.is_empty() {
        return Err(format!("{flag}: {err_msg}"));
    }
    Ok(s)
}

enum ParsedMode {
    Help,
    Doctor,
    FindDll,
    GpuUuid(Option<String>),
    Run(CliOptions),
}

fn parse_args(args: &[OsString]) -> Result<ParsedMode, String> {
    if args.get(1).and_then(|s| s.to_str()) == Some("--find-dll") && args.len() == 2 {
        return Ok(ParsedMode::FindDll);
    }
    if args.get(1).and_then(|s| s.to_str()) == Some("--gpu-uuid") && args.len() <= 3 {
        let arg = args.get(2).map(|s| s.to_string_lossy().into_owned());
        return Ok(ParsedMode::GpuUuid(arg));
    }
    if args.get(1).and_then(|s| s.to_str()) == Some("--doctor") && args.len() == 2 {
        return Ok(ParsedMode::Doctor);
    }

    let mut opts = CliOptions::default();

    let mut i = 1usize;
    while i < args.len() {
        let arg = &args[i];
        match arg.to_str() {
            Some("--role") => {
                opts.role = take_opt_value(
                    args,
                    &mut i,
                    "--role",
                    "--role にモード名 (auto|display-render|compute-render|single-fg|single-native) が必要",
                )?;
            }
            Some("--render-pci") => {
                opts.render_pci = take_opt_value(
                    args,
                    &mut i,
                    "--render-pci",
                    "--render-pci に PCI アドレスが必要",
                )?;
            }
            Some("--fg-pci") => {
                opts.fg_pci =
                    take_opt_value(args, &mut i, "--fg-pci", "--fg-pci に PCI アドレスが必要")?;
            }
            Some("--multiplier") => {
                opts.multiplier =
                    take_opt_value(args, &mut i, "--multiplier", "--multiplier に数値が必要")?;
            }
            Some("--flow-scale") => {
                opts.flow_scale =
                    take_opt_value(args, &mut i, "--flow-scale", "--flow-scale に数値が必要")?;
                opts.explicit_flow_scale = true;
            }
            Some("--performance-mode") => opts.performance_mode = true,
            Some("--quality-mode") => opts.performance_mode = false,
            Some("--no-fp16") => opts.no_fp16 = true,
            Some("--pacing") => {
                opts.pacing =
                    take_opt_value(args, &mut i, "--pacing", "--pacing にモード名が必要")?;
            }
            Some("--no-override-present-mode") => opts.no_override_present_mode = true,
            Some("--preserve-swapchain-image-count") => opts.preserve_swapchain_image_count = true,
            Some("--color-space") => {
                opts.color_space = Some(take_opt_value(
                    args,
                    &mut i,
                    "--color-space",
                    "--color-space に値が必要",
                )?);
            }
            Some("--transfer-function") => {
                opts.transfer_function = Some(take_opt_value(
                    args,
                    &mut i,
                    "--transfer-function",
                    "--transfer-function に値が必要",
                )?);
            }
            Some("--hdr") => {
                opts.color_space = Some("hdr10".to_string());
                opts.transfer_function = Some("pq".to_string());
            }
            Some("--log-level") => {
                opts.log_level = Some(take_opt_value(
                    args,
                    &mut i,
                    "--log-level",
                    "--log-level に値が必要",
                )?);
            }
            Some("--log-file") => {
                opts.log_file = Some(take_opt_value(
                    args,
                    &mut i,
                    "--log-file",
                    "--log-file にパスが必要",
                )?);
            }
            Some("--exclude") => {
                let raw = take_opt_value(
                    args,
                    &mut i,
                    "--exclude",
                    "--exclude にプロセス名リストが必要",
                )?;
                for item in raw.split(',') {
                    let trimmed = item.trim();
                    if !trimmed.is_empty() {
                        opts.exclude.push(trimmed.to_string());
                    }
                }
            }
            Some("--no-exclude") => opts.no_exclude = true,
            Some("--use-config") => opts.use_config = true,
            Some("--dll") => {
                opts.dll_path = take_opt_value(args, &mut i, "--dll", "--dll にパスが必要")?;
            }
            Some("--fg") => opts.fg = true,
            Some("--no-fg") => opts.no_fg = true,
            Some("--no-gamemode") => opts.no_gamemode = true,
            Some("--no-dxvk-filter") => opts.no_dxvk_filter = true,
            Some("--print-env") => opts.print_env = true,
            Some("--doctor") => return Ok(ParsedMode::Doctor),
            Some("--help") | Some("-h") => return Ok(ParsedMode::Help),
            Some("--") => {
                opts.game_cmd = args[i + 1..].to_vec();
                break;
            }
            _ => {
                // First non-wrapper argument begins the game command verbatim.
                opts.game_cmd = args[i..].to_vec();
                break;
            }
        }
        i += 1;
    }

    Ok(ParsedMode::Run(opts))
}

fn check_dll_readable_nonempty(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut byte = [0u8; 1];
    file.read(&mut byte).ok() == Some(1)
}

fn append_layer_path(inherited: Option<String>, layer: &str) -> String {
    match inherited.filter(|s| !s.is_empty()) {
        Some(prev) => {
            if prev.split(':').any(|entry| entry == layer) {
                prev
            } else {
                format!("{prev}:{layer}")
            }
        }
        None => layer.to_string(),
    }
}

fn build_exclude_list(no_exclude: bool, extra: &[String]) -> Option<String> {
    let mut items: Vec<&str> = Vec::new();
    if !no_exclude {
        items.extend(DEFAULT_EXCLUDE_PROCESSES.split(','));
    }
    for e in extra {
        items.push(e.as_str());
    }
    if items.is_empty() {
        None
    } else {
        Some(items.join(","))
    }
}

fn validate_multiplier(raw: &str) -> Result<String, String> {
    let parsed = raw
        .parse::<u32>()
        .ok()
        .filter(|&v| (2..=8).contains(&v))
        .ok_or_else(|| {
            format!("エラー: --multiplier は 2〜8 の整数を指定してください (指定: {raw})")
        })?;
    Ok(parsed.to_string())
}

fn validate_flow_scale(raw: &str) -> Result<String, String> {
    let parsed = raw
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && (0.25..=1.0).contains(v))
        .ok_or_else(|| {
            format!("エラー: --flow-scale は 0.25〜1.0 の範囲で指定してください (指定: {raw})")
        })?;
    let _ = parsed;
    Ok(raw.to_string())
}

fn validate_enum(raw: &str, flag: &str, allowed: &[&str]) -> Result<String, String> {
    let lower = raw.to_ascii_lowercase();
    if allowed.iter().any(|&a| a == lower) {
        Ok(lower)
    } else {
        Err(format!(
            "エラー: {flag} は {} のいずれかを指定してください (指定: {raw})",
            allowed.join(", ")
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EnvPlan {
    role: String,
    render_pci: String,
    fg_pci: Option<String>,
    no_fg: bool,
    no_gamemode: bool,
    use_config: bool,
    multiplier: String,
    flow_scale: String,
    performance_mode: bool,
    no_fp16: bool,
    pacing: String,
    override_present_mode: bool,
    preserve_swapchain_image_count: bool,
    color_space: Option<String>,
    transfer_function: Option<String>,
    log_level: Option<String>,
    log_file: Option<String>,
    exclude_processes: Option<String>,
    dll_path: String,
    lsfg_gpu: Option<String>,
    dri_prime: String,
    mesa_force_default: Option<String>,
    dxvk_filter_uuid: Option<String>,
    vk_implicit_layer_path: Option<String>,
}

#[derive(Debug, Default)]
struct ResolvedLaunch {
    plan: EnvPlan,
    unset_vars: Vec<&'static str>,
    set_vars: Vec<(&'static str, String)>,
}

impl Default for EnvPlan {
    fn default() -> Self {
        Self {
            role: "auto".to_string(),
            render_pci: String::new(),
            fg_pci: None,
            no_fg: false,
            no_gamemode: false,
            use_config: false,
            multiplier: "2".to_string(),
            flow_scale: "1.0".to_string(),
            performance_mode: true,
            no_fp16: false,
            pacing: "vsync".to_string(),
            override_present_mode: true,
            preserve_swapchain_image_count: false,
            color_space: None,
            transfer_function: None,
            log_level: None,
            log_file: None,
            exclude_processes: None,
            dll_path: String::new(),
            lsfg_gpu: None,
            dri_prime: String::new(),
            mesa_force_default: None,
            dxvk_filter_uuid: None,
            vk_implicit_layer_path: None,
        }
    }
}

fn resolve_launch<F1, F2>(
    mut opts: CliOptions,
    sysfs_root: &Path,
    lease: &mut GpuLease,
    inherited_mesa_force: Option<String>,
    inherited_implicit_layer_path: Option<String>,
    find_dll_fn: F1,
    resolve_uuid_fn: F2,
) -> Result<(ResolvedLaunch, Vec<String>), String>
where
    F1: FnOnce() -> Option<String>,
    F2: FnOnce(&str) -> Result<String, String>,
{
    let mut warnings = Vec::new();
    let requested_role = validate_enum(
        &opts.role,
        "--role",
        &["auto", "display-render", "compute-render", "single-fg", "single-native"],
    )?;
    let explicit_fg_opt = opts.fg
        || opts.use_config
        || !opts.fg_pci.is_empty()
        || !opts.performance_mode
        || opts.explicit_flow_scale
        || opts.multiplier != "2";
    let scan = scan_render_nodes(sysfs_root);
    let asus = scan.asus;
    let mut asrock = scan.asrock;
    let display_pci = scan.display_pci.or_else(|| asus.clone());

    if lease.vm_switching {
        // Never pick ASRock while win11-gpu is actively detaching/switching it.
        asrock = None;
        opts.render_pci = display_pci.clone().unwrap_or_default();
        opts.fg_pci.clear();
        opts.no_fg = true;
    }

    const NARROW_PCIE_THRESHOLD: f64 = 40.0;
    let pick_other_gpu = |target: &str| -> Option<String> {
        [asrock.as_deref(), asus.as_deref(), display_pci.as_deref()]
            .into_iter()
            .flatten()
            .find(|&cand| cand != target)
            .map(ToString::to_string)
    };

    let effective_role = if requested_role == "auto" {
        if !opts.render_pci.is_empty() || !opts.fg_pci.is_empty() {
            "display-render".to_string()
        } else if let Some(ref disp) = display_pci {
            if let Some(ref other) = pick_other_gpu(disp) {
                match (
                    read_pcie_bandwidth_score(sysfs_root, disp),
                    read_pcie_bandwidth_score(sysfs_root, other),
                ) {
                    (Some(a), Some(b)) if a.min(b) <= NARROW_PCIE_THRESHOLD => {
                        if explicit_fg_opt {
                            "single-fg".to_string()
                        } else {
                            "single-native".to_string()
                        }
                    }
                    _ => "display-render".to_string(),
                }
            } else {
                // Only one GPU visible (e.g. ASRock passed to Windows VM) -> preserve ASUS no-FG fallback.
                "display-render".to_string()
            }
        } else {
            "display-render".to_string()
        }
    } else {
        requested_role
    };

    let raw_render = if !opts.render_pci.is_empty() {
        opts.render_pci
    } else if effective_role == "compute-render" {
        asrock.clone().or_else(|| asus.clone()).unwrap_or_default()
    } else {
        display_pci.clone().or_else(|| asrock.clone()).unwrap_or_default()
    };
    let mut render_pci = normalize_pci(&raw_render);
    if render_pci.is_empty() {
        return Err("エラー: ホスト上に使用可能な ASUS / ASRock Radeon がありません".to_string());
    }

    let mut no_fg = opts.no_fg || effective_role == "single-native";
    let fg_pci = if opts.fg_pci.is_empty() {
        if no_fg {
            String::new()
        } else if effective_role == "single-fg" {
            render_pci.clone()
        } else if let Some(other) = pick_other_gpu(&render_pci) {
            other
        } else {
            no_fg = true;
            String::new()
        }
    } else {
        normalize_pci(&opts.fg_pci)
    };

    validate_pci(&render_pci, "描画 GPU")?;

    if !gpu_ready(sysfs_root, &render_pci) {
        let fallback_opt = [fg_pci.as_str(), asus.as_deref().unwrap_or(""), display_pci.as_deref().unwrap_or(""), asrock.as_deref().unwrap_or("")]
            .into_iter()
            .find(|&cand| !cand.is_empty() && cand != render_pci && gpu_ready(sysfs_root, cand))
            .map(ToString::to_string);
        if let Some(fallback) = fallback_opt {
            warnings.push(format!(
                "注意: 描画 GPU {render_pci} はホストで使用できません (Windows VM 用の可能性)。 {fallback} だけで FG なしで起動します"
            ));
            render_pci = fallback;
            no_fg = true;
        } else {
            return Err(format!(
                "エラー: 描画 GPU {render_pci} はホストで使用できません"
            ));
        }
    } else if !no_fg && fg_pci != render_pci && !gpu_ready(sysfs_root, &fg_pci) {
        warnings.push(format!(
            "注意: FG GPU {fg_pci} はホストで使用できないため FG なしで起動します"
        ));
        no_fg = true;
    }

    validate_gpu_class(sysfs_root, &render_pci, "描画 GPU")?;

    let multiplier = validate_multiplier(&opts.multiplier)?;
    let raw_flow_scale = if !opts.explicit_flow_scale
        && opts.performance_mode
        && !no_fg
        && fg_pci == render_pci
    {
        "0.75"
    } else {
        opts.flow_scale.as_str()
    };
    let flow_scale = validate_flow_scale(raw_flow_scale)?;
    let pacing = validate_enum(&opts.pacing, "--pacing", &["vsync"])?;
    let color_space = opts
        .color_space
        .as_deref()
        .map(|v| validate_enum(v, "--color-space", &["srgb", "hdr10", "scrgb", "dcip3"]))
        .transpose()?;
    let transfer_function = opts
        .transfer_function
        .as_deref()
        .map(|v| {
            validate_enum(
                v,
                "--transfer-function",
                &["srgb", "linear", "pq", "hlg", "scrgbnl", "dcip3"],
            )
        })
        .transpose()?;
    let log_level = opts
        .log_level
        .as_deref()
        .map(|v| validate_enum(v, "--log-level", &["debug", "info", "warning", "error"]))
        .transpose()?;

    let mut dll_path = opts.dll_path;
    if !no_fg {
        validate_pci(&fg_pci, "FG GPU")?;
        validate_gpu_class(sysfs_root, &fg_pci, "FG GPU")?;

        if dll_path.is_empty() {
            dll_path = find_dll_fn().ok_or_else(|| {
                "エラー: Steam ライブラリ内に lsfg-vk.dll / Lossless.dll が見つかりません。\
                 Lossless Scaling のインストールを確認するか、--dll PATH で指定してください。"
                    .to_string()
            })?;
        }

        if !check_dll_readable_nonempty(Path::new(&dll_path)) {
            return Err(format!(
                "エラー: Lossless Scaling DLL を読み込めません: {dll_path}\n  --dll で正しいパスを指定してください"
            ));
        }
    }

    let mut unset_vars: Vec<&'static str> = vec![
        "STEAM_DUAL_GPU_UUID_HELPER",
        "MESA_VK_DEVICE_SELECT",
    ];
    let mut set_vars: Vec<(&'static str, String)> = Vec::new();

    let dri_prime = pci_to_dri_prime(&render_pci);
    set_vars.push(("DRI_PRIME", dri_prime.clone()));

    let mut no_dxvk_filter = opts.no_dxvk_filter;
    let mesa_force_default = if no_fg
        && (asus.as_deref() == Some(render_pci.as_str())
            || display_pci.as_deref() == Some(render_pci.as_str()))
    {
        set_vars.push(("MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE", "1".to_string()));
        no_dxvk_filter = true;
        Some("1".to_string())
    } else if !no_fg {
        unset_vars.push("MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE");
        None
    } else {
        inherited_mesa_force
    };

    if lease.has_lease()
        && asrock.as_deref() != Some(render_pci.as_str())
        && (no_fg || asrock.as_deref() != Some(fg_pci.as_str()))
    {
        lease.release();
    }

    let dxvk_filter_uuid = if no_dxvk_filter || scan.render_node_count <= 1 {
        unset_vars.push("DXVK_FILTER_DEVICE_UUID");
        None
    } else {
        let uuid = resolve_uuid_fn(&render_pci)?;
        set_vars.push(("DXVK_FILTER_DEVICE_UUID", uuid.clone()));
        Some(uuid)
    };

    // Both the stock and dual-GPU layers can be present in Steam's runtime.
    // Only the dual-GPU manifest responds to DISABLE_LSFGVK_DUAL_GPU.
    set_vars.push(("DISABLE_LSFG", "1".to_string()));
    set_vars.push(("DISABLE_LSFGVK", "1".to_string()));

    let override_present_mode = !opts.no_override_present_mode;
    let exclude_processes = if !no_fg {
        build_exclude_list(opts.no_exclude, &opts.exclude)
    } else {
        None
    };

    let (lsfg_gpu, vk_implicit_layer_path) = if !no_fg {
        unset_vars.push("DISABLE_LSFGVK_DUAL_GPU");
        let new_layer_path = append_layer_path(inherited_implicit_layer_path, layer_dir());
        set_vars.push(("VK_ADD_IMPLICIT_LAYER_PATH", new_layer_path.clone()));
        let lsfg = if render_pci == fg_pci {
            // Same-GPU FG: omit LSFGVK_GPU so lsfg-vk takes the zero-copy single-GPU path
            // and skips reserving unused async compute queues.
            unset_vars.push("LSFGVK_GPU");
            None
        } else {
            let id = pci_to_lsfg(&fg_pci);
            set_vars.push(("LSFGVK_GPU", id.clone()));
            Some(id)
        };
        set_vars.push(("LSFGVK_DLL_PATH", dll_path.clone()));

        if let Some(ref exc) = exclude_processes {
            set_vars.push(("LSFGVK_EXCLUDE_PROCESSES", exc.clone()));
        } else {
            unset_vars.push("LSFGVK_EXCLUDE_PROCESSES");
        }

        if let Some(ref lvl) = log_level {
            set_vars.push(("LSFGVK_LOG_LEVEL", lvl.clone()));
        } else {
            unset_vars.push("LSFGVK_LOG_LEVEL");
        }
        if let Some(ref lf) = opts.log_file {
            set_vars.push(("LSFGVK_LOG_FILE", lf.clone()));
        } else {
            unset_vars.push("LSFGVK_LOG_FILE");
        }

        if opts.use_config {
            unset_vars.extend([
                "LSFGVK_ENV",
                "LSFGVK_MULTIPLIER",
                "LSFGVK_FLOW_SCALE",
                "LSFGVK_PERFORMANCE_MODE",
                "LSFGVK_NO_FP16",
                "LSFGVK_PACING_MODE",
                "LSFGVK_OVERRIDE_PRESENT_MODE",
                "LSFGVK_PRESERVE_SWAPCHAIN_IMAGE_COUNT",
                "LSFGVK_COLOR_SPACE",
                "LSFGVK_TRANSFER_FUNCTION",
            ]);
        } else {
            set_vars.push(("LSFGVK_ENV", "1".to_string()));
            set_vars.push(("LSFGVK_MULTIPLIER", multiplier.clone()));
            set_vars.push(("LSFGVK_FLOW_SCALE", flow_scale.clone()));
            set_vars.push((
                "LSFGVK_PERFORMANCE_MODE",
                if opts.performance_mode { "1" } else { "0" }.to_string(),
            ));
            set_vars.push(("LSFGVK_PACING_MODE", pacing.clone()));
            set_vars.push((
                "LSFGVK_OVERRIDE_PRESENT_MODE",
                if override_present_mode { "1" } else { "0" }.to_string(),
            ));
            set_vars.push((
                "LSFGVK_PRESERVE_SWAPCHAIN_IMAGE_COUNT",
                if opts.preserve_swapchain_image_count {
                    "1"
                } else {
                    "0"
                }
                .to_string(),
            ));

            if opts.no_fp16 {
                set_vars.push(("LSFGVK_NO_FP16", "1".to_string()));
            } else {
                unset_vars.push("LSFGVK_NO_FP16");
            }
            if let Some(ref cs) = color_space {
                set_vars.push(("LSFGVK_COLOR_SPACE", cs.clone()));
            } else {
                unset_vars.push("LSFGVK_COLOR_SPACE");
            }
            if let Some(ref tf) = transfer_function {
                set_vars.push(("LSFGVK_TRANSFER_FUNCTION", tf.clone()));
            } else {
                unset_vars.push("LSFGVK_TRANSFER_FUNCTION");
            }
        }

        (lsfg, Some(new_layer_path))
    } else {
        set_vars.push(("DISABLE_LSFGVK_DUAL_GPU", "1".to_string()));
        unset_vars.extend([
            "LSFGVK_ENV",
            "LSFGVK_GPU",
            "LSFGVK_DLL_PATH",
            "LSFGVK_MULTIPLIER",
            "LSFGVK_FLOW_SCALE",
            "LSFGVK_PERFORMANCE_MODE",
            "LSFGVK_NO_FP16",
            "LSFGVK_PACING_MODE",
            "LSFGVK_OVERRIDE_PRESENT_MODE",
            "LSFGVK_PRESERVE_SWAPCHAIN_IMAGE_COUNT",
            "LSFGVK_COLOR_SPACE",
            "LSFGVK_TRANSFER_FUNCTION",
            "LSFGVK_LOG_LEVEL",
            "LSFGVK_LOG_FILE",
            "LSFGVK_EXCLUDE_PROCESSES",
        ]);
        (None, None)
    };

    let plan = EnvPlan {
        role: effective_role,
        render_pci,
        fg_pci: if no_fg { None } else { Some(fg_pci) },
        no_fg,
        no_gamemode: opts.no_gamemode,
        use_config: opts.use_config,
        multiplier,
        flow_scale,
        performance_mode: opts.performance_mode,
        no_fp16: opts.no_fp16,
        pacing,
        override_present_mode,
        preserve_swapchain_image_count: opts.preserve_swapchain_image_count,
        color_space,
        transfer_function,
        log_level,
        log_file: opts.log_file,
        exclude_processes,
        dll_path,
        lsfg_gpu,
        dri_prime,
        mesa_force_default,
        dxvk_filter_uuid,
        vk_implicit_layer_path,
    };

    Ok((
        ResolvedLaunch {
            plan,
            unset_vars,
            set_vars,
        },
        warnings,
    ))
}

fn print_env_summary(plan: &EnvPlan, game_cmd: &[OsString]) {
    println!("# steam-dual-gpu 環境設定");
    println!("ROLE={}", plan.role);
    println!("RENDER_PCI={}", plan.render_pci);
    println!("DRI_PRIME={}", plan.dri_prime);
    println!(
        "MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE={}",
        plan.mesa_force_default.as_deref().unwrap_or("")
    );
    println!(
        "DXVK_FILTER_DEVICE_UUID={}",
        plan.dxvk_filter_uuid.as_deref().unwrap_or("")
    );
    if !plan.no_fg {
        println!("FG_PCI={}", plan.fg_pci.as_deref().unwrap_or(""));
        println!("LSFGVK_GPU={}", plan.lsfg_gpu.as_deref().unwrap_or(""));
        println!("LSFGVK_DLL_PATH={}", plan.dll_path);
        println!(
            "VK_ADD_IMPLICIT_LAYER_PATH={}",
            plan.vk_implicit_layer_path.as_deref().unwrap_or("")
        );
        if plan.use_config {
            println!("LSFGVK_ENV=");
            println!("LSFGVK_MODE=conf.toml");
        } else {
            println!("LSFGVK_ENV=1");
            println!("LSFGVK_MULTIPLIER={}", plan.multiplier);
            println!("LSFGVK_FLOW_SCALE={}", plan.flow_scale);
            println!(
                "LSFGVK_PERFORMANCE_MODE={}",
                if plan.performance_mode { "1" } else { "0" }
            );
            println!("LSFGVK_NO_FP16={}", if plan.no_fp16 { "1" } else { "" });
            println!("LSFGVK_PACING_MODE={}", plan.pacing);
            println!(
                "LSFGVK_OVERRIDE_PRESENT_MODE={}",
                if plan.override_present_mode { "1" } else { "0" }
            );
            println!(
                "LSFGVK_PRESERVE_SWAPCHAIN_IMAGE_COUNT={}",
                if plan.preserve_swapchain_image_count {
                    "1"
                } else {
                    "0"
                }
            );
            println!(
                "LSFGVK_COLOR_SPACE={}",
                plan.color_space.as_deref().unwrap_or("")
            );
            println!(
                "LSFGVK_TRANSFER_FUNCTION={}",
                plan.transfer_function.as_deref().unwrap_or("")
            );
        }
        println!(
            "LSFGVK_LOG_LEVEL={}",
            plan.log_level.as_deref().unwrap_or("")
        );
        println!(
            "LSFGVK_LOG_FILE={}",
            plan.log_file.as_deref().unwrap_or("")
        );
        println!(
            "LSFGVK_EXCLUDE_PROCESSES={}",
            plan.exclude_processes.as_deref().unwrap_or("")
        );
    } else {
        println!("FG=無効 (--no-fg / single-native)");
    }
    println!("DISABLE_LSFG=1");
    println!("DISABLE_LSFGVK=1");
    println!("DISABLE_LSFGVK_DUAL_GPU={}", if plan.no_fg { "1" } else { "" });
    println!(
        "GAMEMODE={}",
        if plan.no_gamemode { "無効" } else { "有効" }
    );
    if !game_cmd.is_empty() {
        let joined: Vec<String> = game_cmd
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        println!("COMMAND={}", joined.join(" "));
    }
}

fn run_doctor() -> i32 {
    println!("# steam-dual-gpu 診断レポート");
    let mut healthy = true;

    let sysfs = Path::new(DEFAULT_SYSFS_ROOT);
    let scan = scan_render_nodes(sysfs);
    println!("DRM renderD* 数: {}", scan.render_node_count);
    println!(
        "表示接続 GPU: {}",
        scan.display_pci.as_deref().unwrap_or("未検出")
    );
    let format_gpu_extra = |pci_opt: &Option<String>| -> String {
        let Some(pci) = pci_opt.as_deref() else {
            return String::new();
        };
        let pcie = read_pcie_link_info(sysfs, pci)
            .map(|(s, w)| format!("{s} x{w}"))
            .unwrap_or_else(|| "?".to_string());
        let profile = read_power_profile(sysfs, pci).unwrap_or_else(|| "?".to_string());
        format!(", PCIe={pcie}, profile=[{profile}]")
    };
    println!(
        "ASUS (表示 / 既定描画 GPU): {} (ready={}{})",
        scan.asus.as_deref().unwrap_or("未検出"),
        scan.asus
            .as_deref()
            .is_some_and(|p| gpu_ready(sysfs, p)),
        format_gpu_extra(&scan.asus)
    );
    println!(
        "ASRock (PCIe 4.0 x16 / 既定 FG GPU): {} (ready={}{})",
        scan.asrock.as_deref().unwrap_or("未検出"),
        scan.asrock
            .as_deref()
            .is_some_and(|p| gpu_ready(sysfs, p)),
        format_gpu_extra(&scan.asrock)
    );
    if let (Some(render), Some(fg)) = (scan.display_pci.as_deref().or(scan.asus.as_deref()), scan.asrock.as_deref()) {
        if render != fg && gpu_ready(sysfs, render) && gpu_ready(sysfs, fg) {
            let bw_r = read_pcie_bandwidth_score(sysfs, render);
            let bw_f = read_pcie_bandwidth_score(sysfs, fg);
            match (bw_r, bw_f) {
                (Some(a), Some(b)) if a.min(b) <= 40.0 => {
                    println!(
                        "--role auto の既定解決: single-native (描画={render} / 狭帯域 PCIe 接続のため FG 無効・低遅延起動; {fg} は解放; FG 有効化は --fg)"
                    );
                }
                _ => {
                    println!(
                        "--role auto の既定解決: display-render (描画={render} / 表示接続・PRIME なし, FG={fg} / 広帯域 PCIe)"
                    );
                }
            }
        }
    }

    if scan.asus.is_none() && scan.asrock.is_none() {
        eprintln!("NG: 使用可能な Radeon GPU が見つかりません");
        healthy = false;
    }

    let lease = GpuLease::acquire(Path::new(DEFAULT_GPU_LOCK_PATH));
    println!(
        "VM ロック ({DEFAULT_GPU_LOCK_PATH}): lease={}, vm_switching={}",
        lease.has_lease(),
        lease.vm_switching
    );

    for (label, pci_opt) in [("ASRock", &scan.asrock), ("ASUS", &scan.asus)] {
        if let Some(pci) = pci_opt {
            if gpu_ready(sysfs, pci) {
                match resolve_render_gpu_uuid(pci) {
                    Ok(uuid) => println!("Vulkan UUID ({label} {pci}): {uuid}"),
                    Err(err) => {
                        eprintln!("NG: Vulkan UUID ({label} {pci}) 解決失敗: {err}");
                        healthy = false;
                    }
                }
            }
        }
    }

    match find_dll_from_env() {
        Some(path) => println!("DLL 検出: {}", path.display()),
        None => {
            eprintln!("WARN: Steam ライブラリ内に lsfg-vk.dll / Lossless.dll が見つかりません");
        }
    }

    let layer_manifest = PathBuf::from(layer_dir()).join("VkLayer_LSFGVK_dual_gpu.json");
    if layer_manifest.is_file() {
        println!("Layer manifest: {} (OK)", layer_manifest.display());
        if let Ok(text) = fs::read_to_string(&layer_manifest) {
            if let Some(lib_line) = text.lines().find(|l| l.contains("library_path")) {
                let lib_path = lib_line
                    .split(':')
                    .nth(1)
                    .map(|s| s.trim().trim_matches(|c| c == '"' || c == ','))
                    .unwrap_or("");
                if !lib_path.is_empty() && Path::new(lib_path).is_file() {
                    println!("Layer library: {lib_path} (OK)");
                } else {
                    eprintln!("NG: Layer library が見つかりません: {lib_path}");
                    healthy = false;
                }
            }
        }
    } else {
        eprintln!(
            "NG: Layer manifest が見つかりません: {}",
            layer_manifest.display()
        );
        healthy = false;
    }

    if let Some(cli) = cli_bin() {
        let out = Command::new(cli)
            .arg("healthcheck")
            .env("VK_ADD_IMPLICIT_LAYER_PATH", layer_dir())
            .env("DISABLE_LSFGVK", "1")
            .output();
        match out {
            Ok(res) => {
                let combined = format!(
                    "{}{}",
                    String::from_utf8_lossy(&res.stdout),
                    String::from_utf8_lossy(&res.stderr)
                );
                for line in combined.lines() {
                    if !line.trim().is_empty() {
                        println!("lsfg-vk-cli: {line}");
                    }
                }
                if !res.status.success() {
                    healthy = false;
                }
            }
            Err(err) => {
                eprintln!("NG: lsfg-vk-cli healthcheck 実行失敗 ({cli}): {err}");
                healthy = false;
            }
        }
    }

    if healthy {
        println!("診断結果: OK");
        0
    } else {
        println!("診断結果: 問題あり");
        1
    }
}

fn apply_env_mutations(resolved: &ResolvedLaunch) {
    for var in &resolved.unset_vars {
        std::env::remove_var(var);
    }
    for (var, val) in &resolved.set_vars {
        std::env::set_var(var, val);
    }
}

fn run() -> i32 {
    let args: Vec<OsString> = std::env::args_os().collect();
    let mode = match parse_args(&args) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    let opts = match mode {
        ParsedMode::Help => {
            print_usage();
            return 0;
        }
        ParsedMode::Doctor => return run_doctor(),
        ParsedMode::FindDll => return run_find_dll_cli(),
        ParsedMode::GpuUuid(arg) => return run_gpu_uuid_cli(arg.as_deref()),
        ParsedMode::Run(opts) => opts,
    };

    let mut lease = GpuLease::acquire(Path::new(DEFAULT_GPU_LOCK_PATH));
    let inherited_mesa = std::env::var("MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE").ok();
    let inherited_implicit = std::env::var("VK_ADD_IMPLICIT_LAYER_PATH").ok();

    let print_env = opts.print_env;
    let game_cmd_orig = opts.game_cmd.clone();

    let (resolved, warnings) = match resolve_launch(
        opts,
        Path::new(DEFAULT_SYSFS_ROOT),
        &mut lease,
        inherited_mesa,
        inherited_implicit,
        || find_dll_from_env().map(|p| p.to_string_lossy().into_owned()),
        resolve_render_gpu_uuid,
    ) {
        Ok(res) => res,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    for warn in warnings {
        eprintln!("{warn}");
    }

    if print_env {
        print_env_summary(&resolved.plan, &game_cmd_orig);
        return 0;
    }

    if game_cmd_orig.is_empty() {
        eprintln!("エラー: 起動するコマンドがありません");
        eprintln!("  使い方: steam-dual-gpu -- <コマンド>");
        return 1;
    }

    apply_env_mutations(&resolved);

    let mut final_cmd: Vec<OsString> = Vec::with_capacity(game_cmd_orig.len() + 1);
    if !resolved.plan.no_gamemode {
        final_cmd.push(OsString::from(OsStr::new(gamemoderun_bin())));
    }
    final_cmd.extend(game_cmd_orig);

    if lease.has_lease() {
        // Keep the launcher alive holding the shared flock until the game exits,
        // even if Proton/pressure-vessel closes inherited FDs or Steam sends SIGTERM.
        let mut command = Command::new(&final_cmd[0]);
        command.args(&final_cmd[1..]);
        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(err) => {
                eprintln!(
                    "エラー: コマンドの起動に失敗しました ({}): {err}",
                    final_cmd[0].to_string_lossy()
                );
                return 127;
            }
        };
        CHILD_PID.store(child.id() as i32, Ordering::Release);
        install_child_signal_handlers();
        let exit_code = match child.wait() {
            Ok(status) => status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)),
            Err(err) => {
                eprintln!("エラー: 子プロセスの待機に失敗しました: {err}");
                1
            }
        };
        CHILD_PID.store(0, Ordering::Release);
        exit_code
    } else {
        let err = Command::new(&final_cmd[0]).args(&final_cmd[1..]).exec();
        eprintln!(
            "エラー: コマンドの起動に失敗しました ({}): {err}",
            final_cmd[0].to_string_lossy()
        );
        127
    }
}

fn main() {
    let code = run();
    std::process::exit(code);
}

#[allow(dead_code)]
fn env_map(resolved: &ResolvedLaunch) -> HashMap<&'static str, String> {
    resolved.set_vars.iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpu::{ASROCK_SUBSYSTEM, ASUS_SUBSYSTEM};
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestFixture {
        root: PathBuf,
        sysfs: PathBuf,
        lock: PathBuf,
        dll: PathBuf,
    }

    impl TestFixture {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "steam-dual-gpu-main-{name}-{}-{nanos}",
                std::process::id()
            ));
            let sysfs = root.join("sys");
            let lock = root.join("win11-gpu.lock");
            let dll = root.join("lsfg-vk.dll");
            fs::create_dir_all(&sysfs).unwrap();
            fs::write(&dll, b"MZ-test").unwrap();
            Self {
                root,
                sysfs,
                lock,
                dll,
            }
        }

        fn add_gpu(&self, bdf: &str, sub: (&str, &str), idx: u32, driver: &str) {
            let dev = self.sysfs.join("bus/pci/devices").join(bdf);
            fs::create_dir_all(&dev).unwrap();
            fs::write(dev.join("class"), "0x030000\n").unwrap();
            fs::write(dev.join("subsystem_vendor"), format!("{}\n", sub.0)).unwrap();
            fs::write(dev.join("subsystem_device"), format!("{}\n", sub.1)).unwrap();
            symlink(format!("/sys/drivers/{driver}"), dev.join("driver")).unwrap();
            if driver == "amdgpu" {
                let render = format!("renderD{idx}");
                let node = self.sysfs.join("class/drm").join(&render);
                fs::create_dir_all(&node).unwrap();
                symlink(&dev, node.join("device")).unwrap();
                let drm_dir = dev.join("drm");
                fs::create_dir_all(&drm_dir).unwrap();
                fs::write(drm_dir.join(&render), b"").unwrap();
            }
        }
        fn add_pcie_link(&self, bdf: &str, speed: &str, width: &str) {
            let dev = self.sysfs.join("bus/pci/devices").join(bdf);
            fs::write(dev.join("current_link_speed"), format!("{speed}\n")).unwrap();
            fs::write(dev.join("current_link_width"), format!("{width}\n")).unwrap();
        }
    }

    impl Drop for TestFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn parses_game_command_without_stealing_game_flags() {
        let args: Vec<OsString> = vec![
            "steam-dual-gpu".into(),
            "--no-gamemode".into(),
            "proton".into(),
            "--help".into(),
            "--dll".into(),
            "game.dll".into(),
        ];
        let ParsedMode::Run(opts) = parse_args(&args).unwrap() else {
            panic!("expected Run");
        };
        assert!(opts.no_gamemode);
        assert_eq!(
            opts.game_cmd,
            vec![
                OsString::from("proton"),
                OsString::from("--help"),
                OsString::from("--dll"),
                OsString::from("game.dll")
            ]
        );
    }

    #[test]
    fn auto_role_selects_single_native_on_narrow_pcie_and_respects_fg_flag() {
        let fx = TestFixture::new("auto_narrow");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fx.add_gpu("0000:0b:00.0", ASROCK_SUBSYSTEM, 129, "amdgpu");
        fx.add_pcie_link("0000:06:00.0", "8.0 GT/s PCIe", "4");
        fx.add_pcie_link("0000:0b:00.0", "16.0 GT/s PCIe", "16");
        fs::write(&fx.lock, b"").unwrap();
        let mut lease = GpuLease::acquire(&fx.lock);
        assert!(lease.has_lease());

        // Default --role auto on narrow PCIe must avoid mandatory single-GPU FG and run native.
        let opts = CliOptions {
            multiplier: "2".to_string(),
            dll_path: fx.dll.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let (res, warnings) = resolve_launch(
            opts,
            &fx.sysfs,
            &mut lease,
            None,
            None,
            || panic!("should not search DLL in single-native mode"),
            |_| panic!("should not query UUID when no_dxvk_filter is implied by no_fg"),
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert!(!lease.has_lease());
        assert!(res.plan.no_fg);
        assert_eq!(res.plan.role, "single-native");
        assert_eq!(res.plan.render_pci, "0000:06:00.0");
        assert_eq!(res.plan.fg_pci, None);
        let env = env_map(&res);
        assert_eq!(env["DISABLE_LSFGVK_DUAL_GPU"], "1");
        assert_eq!(env["MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE"], "1");

        // Passing --fg opts back into single-fg on narrow PCIe with optimized 0.75 flow scale.
        fs::write(&fx.lock, b"").unwrap();
        let mut lease_fg = GpuLease::acquire(&fx.lock);
        let opts_fg = CliOptions {
            fg: true,
            dll_path: fx.dll.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let (res_fg, _) = resolve_launch(
            opts_fg,
            &fx.sysfs,
            &mut lease_fg,
            None,
            None,
            || None,
            |pci| Ok(format!("uuid-for-{pci}")),
        )
        .unwrap();
        assert!(!lease_fg.has_lease());
        assert!(!res_fg.plan.no_fg);
        assert_eq!(res_fg.plan.role, "single-fg");
        assert_eq!(res_fg.plan.fg_pci.as_deref(), Some("0000:06:00.0"));
        assert_eq!(res_fg.plan.flow_scale, "0.75");
        assert_eq!(env_map(&res_fg)["LSFGVK_FLOW_SCALE"], "0.75");
        assert_eq!(
            res_fg.plan.dxvk_filter_uuid.as_deref(),
            Some("uuid-for-0000:06:00.0")
        );

        // Explicit --role single-native forces no_fg even when --fg is unrelated.
        let mut lease_sn = GpuLease::acquire(&fx.lock);
        let opts_sn = CliOptions {
            role: "single-native".to_string(),
            ..Default::default()
        };
        let (res_sn, _) = resolve_launch(
            opts_sn,
            &fx.sysfs,
            &mut lease_sn,
            None,
            None,
            || panic!("should not search DLL for explicit single-native"),
            |_| Ok("u".into()),
        )
        .unwrap();
        assert!(res_sn.plan.no_fg);
        assert_eq!(res_sn.plan.role, "single-native");
    }

    #[test]
    fn dual_gpu_host_defaults_to_display_render_when_wide_pcie_and_holds_lease() {
        let fx = TestFixture::new("dual");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fx.add_gpu("0000:0b:00.0", ASROCK_SUBSYSTEM, 129, "amdgpu");
        fx.add_pcie_link("0000:06:00.0", "16.0 GT/s PCIe", "8");
        fx.add_pcie_link("0000:0b:00.0", "16.0 GT/s PCIe", "16");
        fs::write(&fx.lock, b"").unwrap();
        let mut lease = GpuLease::acquire(&fx.lock);
        assert!(lease.has_lease());

        let opts = CliOptions {
            multiplier: "2".to_string(),
            dll_path: fx.dll.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let (res, warnings) = resolve_launch(
            opts,
            &fx.sysfs,
            &mut lease,
            None,
            None,
            || None,
            |pci| Ok(format!("uuid-for-{pci}")),
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert!(lease.has_lease());
        assert_eq!(res.plan.role, "display-render");
        assert_eq!(res.plan.render_pci, "0000:06:00.0");
        assert_eq!(res.plan.fg_pci.as_deref(), Some("0000:0b:00.0"));
        assert_eq!(res.plan.lsfg_gpu.as_deref(), Some("0000:0b:00.0"));
        assert_eq!(
            res.plan.dxvk_filter_uuid.as_deref(),
            Some("uuid-for-0000:06:00.0")
        );
        assert!(res
            .unset_vars
            .contains(&"MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE"));
        assert!(res.unset_vars.contains(&"MESA_VK_DEVICE_SELECT"));
        let env = env_map(&res);
        assert_eq!(env["DISABLE_LSFGVK"], "1");
        assert_eq!(env["LSFGVK_PACING_MODE"], "vsync");
        assert_eq!(env["LSFGVK_OVERRIDE_PRESENT_MODE"], "1");
        assert_eq!(env["LSFGVK_PRESERVE_SWAPCHAIN_IMAGE_COUNT"], "0");
        assert!(env["LSFGVK_EXCLUDE_PROCESSES"].contains("msedgewebview2.exe"));
        assert!(res.unset_vars.contains(&"DISABLE_LSFGVK_DUAL_GPU"));
    }

    #[test]
    fn compute_render_role_selects_asrock_render_and_asus_fg() {
        let fx = TestFixture::new("compute_render");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fx.add_gpu("0000:0b:00.0", ASROCK_SUBSYSTEM, 129, "amdgpu");
        fs::write(&fx.lock, b"").unwrap();
        let mut lease = GpuLease::acquire(&fx.lock);

        let opts = CliOptions {
            role: "compute-render".to_string(),
            dll_path: fx.dll.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let (res, warnings) = resolve_launch(
            opts,
            &fx.sysfs,
            &mut lease,
            None,
            None,
            || None,
            |pci| Ok(format!("uuid-for-{pci}")),
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert!(lease.has_lease());
        assert_eq!(res.plan.role, "compute-render");
        assert_eq!(res.plan.render_pci, "0000:0b:00.0");
        assert_eq!(res.plan.fg_pci.as_deref(), Some("0000:06:00.0"));
        assert_eq!(res.plan.lsfg_gpu.as_deref(), Some("0000:06:00.0"));
        assert_eq!(
            res.plan.dxvk_filter_uuid.as_deref(),
            Some("uuid-for-0000:0b:00.0")
        );
    }

    #[test]
    fn single_fg_role_runs_on_display_gpu_and_releases_asrock_lease() {
        let fx = TestFixture::new("single_fg");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fx.add_gpu("0000:0b:00.0", ASROCK_SUBSYSTEM, 129, "amdgpu");
        fs::write(&fx.lock, b"").unwrap();
        let mut lease = GpuLease::acquire(&fx.lock);

        let opts = CliOptions {
            role: "single-fg".to_string(),
            dll_path: fx.dll.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let (res, warnings) = resolve_launch(
            opts,
            &fx.sysfs,
            &mut lease,
            None,
            None,
            || None,
            |pci| Ok(format!("uuid-for-{pci}")),
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert!(!lease.has_lease());
        assert!(!res.plan.no_fg);
        assert_eq!(res.plan.role, "single-fg");
        assert_eq!(res.plan.render_pci, "0000:06:00.0");
        assert_eq!(res.plan.fg_pci.as_deref(), Some("0000:06:00.0"));
        assert_eq!(res.plan.lsfg_gpu, None);
        assert!(res.unset_vars.contains(&"LSFGVK_GPU"));
    }

    #[test]
    fn asus_only_releases_lease_and_forces_default_vk_device() {
        let fx = TestFixture::new("asus_only");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fs::write(&fx.lock, b"").unwrap();
        let mut lease = GpuLease::acquire(&fx.lock);

        let opts = CliOptions {
            multiplier: "2".to_string(),
            ..Default::default()
        };
        let (res, _) = resolve_launch(
            opts,
            &fx.sysfs,
            &mut lease,
            None,
            None,
            || panic!("should not search DLL when no_fg"),
            |_| panic!("should not query UUID with single render node"),
        )
        .unwrap();
        assert!(!lease.has_lease());
        assert!(res.plan.no_fg);
        assert_eq!(res.plan.render_pci, "0000:06:00.0");
        assert_eq!(res.plan.mesa_force_default.as_deref(), Some("1"));
        assert_eq!(env_map(&res)["DISABLE_LSFGVK"], "1");
        assert_eq!(env_map(&res)["DISABLE_LSFGVK_DUAL_GPU"], "1");
        assert!(res.unset_vars.contains(&"DXVK_FILTER_DEVICE_UUID"));
        assert!(res.unset_vars.contains(&"LSFGVK_EXCLUDE_PROCESSES"));
    }

    #[test]
    fn explicit_asrock_falls_back_to_asus_when_asrock_is_on_vfio() {
        let fx = TestFixture::new("vfio_fallback");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fx.add_gpu("0000:0b:00.0", ASROCK_SUBSYSTEM, 129, "vfio-pci");
        let mut lease = GpuLease::acquire(&fx.lock);

        let opts = CliOptions {
            render_pci: "0000:0B:00.0".to_string(),
            multiplier: "2".to_string(),
            ..Default::default()
        };
        let (res, warnings) = resolve_launch(
            opts,
            &fx.sysfs,
            &mut lease,
            None,
            None,
            || panic!("no dll search in fallback"),
            |_| panic!("no uuid lookup in fallback"),
        )
        .unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Windows VM 用の可能性"));
        assert_eq!(res.plan.render_pci, "0000:06:00.0");
        assert!(res.plan.no_fg);
    }

    #[test]
    fn allows_same_render_and_fg_gpu_when_explicitly_requested() {
        let fx = TestFixture::new("same_gpu");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fx.add_gpu("0000:0b:00.0", ASROCK_SUBSYSTEM, 129, "amdgpu");
        let mut lease = GpuLease::acquire(&fx.lock);

        let opts = CliOptions {
            render_pci: "0000:0b:00.0".to_string(),
            fg_pci: "0000:0b:00.0".to_string(),
            multiplier: "2".to_string(),
            dll_path: fx.dll.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let (res, warnings) = resolve_launch(opts, &fx.sysfs, &mut lease, None, None, || None, |pci| {
            Ok(format!("uuid-for-{pci}"))
        })
        .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(res.plan.render_pci, "0000:0b:00.0");
        assert_eq!(res.plan.fg_pci.as_deref(), Some("0000:0b:00.0"));
        assert_eq!(res.plan.lsfg_gpu, None);
        assert!(res.unset_vars.contains(&"LSFGVK_GPU"));
    }

    #[test]
    fn rejects_invalid_multiplier_and_flow_scale() {
        let fx = TestFixture::new("bad_mult");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fx.add_gpu("0000:0b:00.0", ASROCK_SUBSYSTEM, 129, "amdgpu");
        let mut lease = GpuLease::acquire(&fx.lock);

        let opts = CliOptions {
            multiplier: "9".to_string(),
            dll_path: fx.dll.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let err = resolve_launch(opts, &fx.sysfs, &mut lease, None, None, || None, |_| {
            Ok("u".into())
        })
        .unwrap_err();
        assert!(err.contains("--multiplier は 2〜8"));

        let opts_flow = CliOptions {
            flow_scale: "0.1".to_string(),
            dll_path: fx.dll.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let err_flow =
            resolve_launch(opts_flow, &fx.sysfs, &mut lease, None, None, || None, |_| {
                Ok("u".into())
            })
            .unwrap_err();
        assert!(err_flow.contains("--flow-scale は 0.25〜1.0"));
    }

    #[test]
    fn supports_hdr_multiplier_up_to_8_and_dedups_layer_path() {
        let fx = TestFixture::new("hdr_layer");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fx.add_gpu("0000:0b:00.0", ASROCK_SUBSYSTEM, 129, "amdgpu");
        let mut lease = GpuLease::acquire(&fx.lock);

        let args: Vec<OsString> = vec![
            "steam-dual-gpu".into(),
            "--multiplier".into(),
            "8".into(),
            "--flow-scale".into(),
            "0.75".into(),
            "--quality-mode".into(),
            "--no-fp16".into(),
            "--hdr".into(),
            "--no-override-present-mode".into(),
            "--preserve-swapchain-image-count".into(),
            "--log-level".into(),
            "debug".into(),
            "--dll".into(),
            fx.dll.clone().into_os_string(),
            "--".into(),
            "true".into(),
        ];
        let ParsedMode::Run(opts) = parse_args(&args).unwrap() else {
            panic!("expected Run");
        };
        let existing_layer = format!("/other/layers:{}", layer_dir());
        let (res, _) = resolve_launch(
            opts,
            &fx.sysfs,
            &mut lease,
            None,
            Some(existing_layer.clone()),
            || None,
            |_| Ok("u".into()),
        )
        .unwrap();
        let env = env_map(&res);
        assert_eq!(env["LSFGVK_MULTIPLIER"], "8");
        assert_eq!(env["LSFGVK_FLOW_SCALE"], "0.75");
        assert_eq!(env["LSFGVK_PERFORMANCE_MODE"], "0");
        assert_eq!(env["LSFGVK_NO_FP16"], "1");
        assert_eq!(env["LSFGVK_COLOR_SPACE"], "hdr10");
        assert_eq!(env["LSFGVK_TRANSFER_FUNCTION"], "pq");
        assert_eq!(env["LSFGVK_OVERRIDE_PRESENT_MODE"], "0");
        assert_eq!(env["LSFGVK_PRESERVE_SWAPCHAIN_IMAGE_COUNT"], "1");
        assert_eq!(env["LSFGVK_LOG_LEVEL"], "debug");
        assert_eq!(env["VK_ADD_IMPLICIT_LAYER_PATH"], existing_layer);
    }

    #[test]
    fn use_config_mode_omits_lsfgvk_env_and_keeps_gpu_and_exclude() {
        let fx = TestFixture::new("use_config");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fx.add_gpu("0000:0b:00.0", ASROCK_SUBSYSTEM, 129, "amdgpu");
        let mut lease = GpuLease::acquire(&fx.lock);

        let args: Vec<OsString> = vec![
            "steam-dual-gpu".into(),
            "--use-config".into(),
            "--exclude".into(),
            "custom_helper.exe".into(),
            "--dll".into(),
            fx.dll.clone().into_os_string(),
        ];
        let ParsedMode::Run(opts) = parse_args(&args).unwrap() else {
            panic!("expected Run");
        };
        let (res, _) = resolve_launch(
            opts,
            &fx.sysfs,
            &mut lease,
            None,
            None,
            || None,
            |_| Ok("u".into()),
        )
        .unwrap();
        assert!(res.unset_vars.contains(&"LSFGVK_ENV"));
        assert!(res.unset_vars.contains(&"LSFGVK_MULTIPLIER"));
        let env = env_map(&res);
        assert_eq!(env["LSFGVK_GPU"], "0000:0b:00.0");
        assert!(env["LSFGVK_EXCLUDE_PROCESSES"].contains("msedgewebview2.exe"));
        assert!(env["LSFGVK_EXCLUDE_PROCESSES"].contains("custom_helper.exe"));
    }

    #[test]
    fn no_exclude_clears_exclude_list_unless_explicitly_added() {
        let fx = TestFixture::new("no_exclude");
        fx.add_gpu("0000:06:00.0", ASUS_SUBSYSTEM, 128, "amdgpu");
        fx.add_gpu("0000:0b:00.0", ASROCK_SUBSYSTEM, 129, "amdgpu");
        let mut lease = GpuLease::acquire(&fx.lock);

        let opts = CliOptions {
            no_exclude: true,
            dll_path: fx.dll.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let (res, _) = resolve_launch(
            opts,
            &fx.sysfs,
            &mut lease,
            None,
            None,
            || None,
            |_| Ok("u".into()),
        )
        .unwrap();
        assert!(res.unset_vars.contains(&"LSFGVK_EXCLUDE_PROCESSES"));

        let opts_with_only = CliOptions {
            no_exclude: true,
            exclude: vec!["vkcube".to_string()],
            dll_path: fx.dll.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let (res2, _) = resolve_launch(
            opts_with_only,
            &fx.sysfs,
            &mut lease,
            None,
            None,
            || None,
            |_| Ok("u".into()),
        )
        .unwrap();
        assert_eq!(env_map(&res2)["LSFGVK_EXCLUDE_PROCESSES"], "vkcube");
    }
}
