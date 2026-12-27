// SPDX-License-Identifier: GPL-2.0
// Pure `no_std`, allocation-free, panic-free Rust core of the Ringo GPU-RS
// hybrid driver policy, 3-vendor hardware generation arbiter, and BORE-GPU
// burst-aware fair DRM scheduler for Ringo Kernel v2 (`7.4.0-ringo2`).
//
// Supported Tier-1 target GPU ecosystems:
//   - AMD Radeon RX 7000+ (RDNA3 / GFX11, RDNA3.5 / GFX11.5-11.7, RDNA4 / GFX12+)
//   - NVIDIA GeForce RTX 3000+ (Ampere GA10x, Hopper GH100, Ada AD10x, Blackwell GB10x/GB20x+)
//     with Linux 7.4 Rust `nova-core`/`nova-drm` arbitration
//   - Intel Arc full lineup (Alchemist DG2/ATS-M, Meteor Lake, Arrow Lake, Lunar Lake,
//     Battlemage BMG, Panther Lake, Wildcat Lake, Nova Lake, Crescent Island) unified on `xe`
//
// This file is shared verbatim between the Linux 7.4 in-kernel module
// (`drivers/gpu/ringo_gpu_rs.rs`) and the host unit-test crate (`pkgs/linux-ringo`).

/// Version identifier reported in dmesg and `/proc/ringo_gpu`.
pub const RINGO_GPU_VERSION: &str = "2.0.0-ringo2";

/// Program banner reported on boot.
pub const RINGO_GPU_PROGNAME: &str = "Ringo GPU-RS Hybrid Driver & BORE-GPU Scheduler";

/// PCI Vendor ID for AMD (`0x1002`).
pub const PCI_VENDOR_AMD: u16 = 0x1002;
/// PCI Vendor ID for NVIDIA (`0x10de`).
pub const PCI_VENDOR_NVIDIA: u16 = 0x10de;
/// PCI Vendor ID for Intel (`0x8086`).
pub const PCI_VENDOR_INTEL: u16 = 0x8086;

/// `CHIP_IP_DISCOVERY` value in Linux 7.4 `include/drm/amd_asic_type.h`.
pub const AMD_CHIP_IP_DISCOVERY: u32 = 36;

/// Linux 7.4 `DRM_SCHED_PRIORITY_INVALID` (`-1`).
pub const DRM_SCHED_PRIO_INVALID: i32 = -1;
/// Linux 7.4 `DRM_SCHED_PRIORITY_KERNEL` (`0`).
pub const DRM_SCHED_PRIO_KERNEL: i32 = 0;
/// Linux 7.4 `DRM_SCHED_PRIORITY_HIGH` (`1`).
pub const DRM_SCHED_PRIO_HIGH: i32 = 1;
/// Linux 7.4 `DRM_SCHED_PRIORITY_NORMAL` (`2`).
pub const DRM_SCHED_PRIO_NORMAL: i32 = 2;
/// Linux 7.4 `DRM_SCHED_PRIORITY_LOW` (`3`).
pub const DRM_SCHED_PRIO_LOW: i32 = 3;
/// Number of active DRM scheduler priority levels (`DRM_SCHED_PRIORITY_COUNT`).
pub const DRM_SCHED_PRIO_COUNT: usize = 4;

/// Base CFS-like vruntime shifts matching Linux 7.4 `drivers/gpu/drm/scheduler/sched_rq.c`.
///
/// - KERNEL (0): shift 1 (~2x vs HIGH)
/// - HIGH   (1): shift 2 (~4x vs NORMAL)
/// - NORMAL (2): shift 4 (~8x vs LOW)
/// - LOW    (3): shift 7
pub const GPU_VRUNTIME_BASE_SHIFT: [u32; DRM_SCHED_PRIO_COUNT] = [1, 2, 4, 7];

/// Default sysctl: enable Ringo BORE-GPU Rust fair scheduler (`1` = enabled).
pub const DEFAULT_GPU_SCHED_ENABLE: u8 = 1;
/// Default sysctl: couple CPU BORE-RS interactivity score into GPU scheduling (`1` = enabled).
pub const DEFAULT_GPU_BORE_BOOST: u8 = 1;
/// Default sysctl: interactive frame/compositor burst window in microseconds (`4000` us).
pub const DEFAULT_GPU_INTERACTIVE_US: u32 = 4_000;
/// Default sysctl: heavy compute/render dampening threshold in microseconds (`16000` us).
pub const DEFAULT_GPU_HEAVY_US: u32 = 16_000;
/// Default sysctl: maximum CPU BORE score (`0..=39`) considered interactive (`12`).
pub const DEFAULT_GPU_INTERACTIVE_BORE_MAX: u8 = 12;
/// Default sysctl: strict Tier-1 GPU generation enforcement (`0` = safe boot compat, `1` = strict).
pub const DEFAULT_GPU_STRICT_GEN: u8 = 0;
/// Default sysctl: unify all Intel Arc GPUs on the modern `xe` driver (`1` = unified).
pub const DEFAULT_GPU_INTEL_ARC_XE: u8 = 1;
/// Default sysctl: NVIDIA backend arbitration (`0` = auto, `1` = nova, `2` = nouveau, `3` = proprietary).
pub const DEFAULT_GPU_NVIDIA_BACKEND: u8 = 0;
/// Default sysctl: enable BORE-aware TTM VRAM eviction priority (`1` = enabled).
pub const DEFAULT_GPU_VRAM_POLICY: u8 = 1;
/// Size threshold above which heavy compute BOs (e.g. LLM weights) spill first (`64 MiB`).
pub const VRAM_BULK_THRESHOLD_BYTES: u64 = 64 * 1024 * 1024;
/// Upper bound for protected interactive VRAM buffers (`256 MiB`).
pub const VRAM_INTERACTIVE_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// TTM VRAM eviction priority classification for telemetry.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GpuVramClass {
    /// Standard vanilla priority.
    Normal = 0,
    /// Interactive compositor/game texture protected from eviction.
    InteractiveProtected = 1,
    /// Bulk compute / discardable BO demoted to evict first.
    BulkDemoted = 2,
}

/// Computes TTM buffer-object eviction priority (`0..=2`, higher = evicted later).
///
/// Protects `ringo-shell` framebuffers and active game textures while demoting
/// large compute/LLM allocations (`>= 64 MiB` from high-burst threads) so they
/// spill gracefully to GTT under `amdgpu.no_system_mem_limit=1`.
#[inline]
pub const fn calc_vram_bo_priority(
    is_kernel_bo: bool,
    is_discardable: bool,
    is_vram_domain: bool,
    size_bytes: u64,
    bore_score: u8,
    cfg_enabled: bool,
    interactive_bore_max: u8,
) -> (u8, GpuVramClass) {
    if is_kernel_bo {
        return (2, GpuVramClass::Normal);
    }
    if is_discardable {
        return (0, GpuVramClass::BulkDemoted);
    }
    if !cfg_enabled || !is_vram_domain {
        return (1, GpuVramClass::Normal);
    }
    if bore_score <= interactive_bore_max && size_bytes < VRAM_INTERACTIVE_MAX_BYTES {
        return (2, GpuVramClass::InteractiveProtected);
    }
    if size_bytes >= VRAM_BULK_THRESHOLD_BYTES && bore_score >= 20 {
        return (0, GpuVramClass::BulkDemoted);
    }
    (1, GpuVramClass::Normal)
}

/// Maximum number of probed GPU devices tracked in `/proc/ringo_gpu`.
pub const MAX_TRACKED_GPUS: usize = 16;

/// GPU vendor classification.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GpuVendor {
    /// Unrecognized PCI vendor.
    Unknown = 0,
    /// AMD Radeon (`0x1002`).
    Amd = 1,
    /// NVIDIA GeForce / Quadro / RTX (`0x10de`).
    Nvidia = 2,
    /// Intel Arc / Graphics (`0x8086`).
    Intel = 3,
}

impl GpuVendor {
    /// Converts a 16-bit PCI Vendor ID into a [`GpuVendor`].
    #[inline]
    pub const fn from_pci_vendor(vendor: u16) -> Self {
        match vendor {
            PCI_VENDOR_AMD => Self::Amd,
            PCI_VENDOR_NVIDIA => Self::Nvidia,
            PCI_VENDOR_INTEL => Self::Intel,
            _ => Self::Unknown,
        }
    }

    /// Returns a human-readable lowercase vendor name.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Amd => "amd",
            Self::Nvidia => "nvidia",
            Self::Intel => "intel",
        }
    }
}

/// Active kernel driver backend owning or probing a GPU.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GpuBackend {
    /// No driver backend bound.
    None = 0,
    /// AMD `amdgpu` driver augmented by Ringo GPU-RS.
    Amdgpu = 1,
    /// Intel modern `xe` driver augmented by Ringo GPU-RS.
    Xe = 2,
    /// Legacy Intel `i915` driver.
    I915 = 3,
    /// Upstream Linux 7.4 Rust `nova-core` / `nova-drm` driver.
    NovaRs = 4,
    /// Open-source NVIDIA `nouveau` driver augmented by Ringo GPU-RS.
    Nouveau = 5,
    /// Out-of-tree NVIDIA proprietary / `nvidia-open` kernel modules.
    NvidiaProprietary = 6,
}

impl GpuBackend {
    /// Returns a human-readable backend identifier.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Amdgpu => "amdgpu+ringo-rs",
            Self::Xe => "xe+ringo-rs",
            Self::I915 => "i915",
            Self::NovaRs => "nova-rs",
            Self::Nouveau => "nouveau+ringo-rs",
            Self::NvidiaProprietary => "nvidia-open",
        }
    }
}

/// Configured NVIDIA backend arbitration policy (`ringo_gpu.nvidia_backend`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NvidiaBackendMode {
    /// Default KMS-safe mode: allow `nouveau` (or external `nvidia`) to drive display KMS
    /// while keeping `nova-core` parked until explicitly opted in.
    Auto = 0,
    /// Opt-in Linux 7.4 Rust `nova-core` + `nova-drm` for RTX 3000+ (Ampere/Ada/Blackwell);
    /// `nouveau` yields RTX 3000+ GPUs cleanly without PCI probe races.
    Nova = 1,
    /// Force open-source `nouveau` (park `nova-core`).
    Nouveau = 2,
    /// Reserve NVIDIA PCI devices for out-of-tree `nvidia` / `nvidia-open` kernel modules
    /// (park both `nova-core` and `nouveau`).
    Proprietary = 3,
}

impl NvidiaBackendMode {
    /// Decodes a raw sysctl `u8` value into a [`NvidiaBackendMode`].
    #[inline]
    pub const fn from_u8(val: u8) -> Self {
        match val {
            1 => Self::Nova,
            2 => Self::Nouveau,
            3 => Self::Proprietary,
            _ => Self::Auto,
        }
    }

    /// Returns a human-readable policy name.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Nova => "nova",
            Self::Nouveau => "nouveau",
            Self::Proprietary => "proprietary",
        }
    }
}

/// Hardware GPU generation classification across AMD, NVIDIA, and Intel.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GpuGen {
    /// Unclassified or unknown GPU hardware.
    Unknown = 0,

    // ---- AMD Radeon ----
    /// Radeon RX 7900 XTX / XT / GRE (Navi 31, GC IP 11.0.0)
    AmdRdna3Navi31 = 10,
    /// Radeon RX 7800 XT / 7700 XT (Navi 32, GC IP 11.0.3 / gfx1101)
    AmdRdna3Navi32 = 11,
    /// Radeon RX 7600 / XT / 7600M (Navi 33, GC IP 11.0.2 / gfx1102)
    AmdRdna3Navi33 = 12,
    /// Ryzen 7040/8040 Phoenix / Hawk Point RDNA3 APU (GC IP 11.0.1 / 11.0.4)
    AmdRdna3Apu = 13,
    /// Ryzen AI 300/400 Strix Point / Krackan / Strix Halo / Gorgon Halo (GFX 11.5 / 11.7)
    AmdRdna35Apu = 14,
    /// Other GFX11 RDNA3 silicon
    AmdRdna3Other = 15,
    /// Radeon RX 9060 (Navi 44, GFX 12.0.0)
    AmdRdna4Navi44 = 16,
    /// Radeon RX 9070 / XT (Navi 48, GFX 12.0.1)
    AmdRdna4Navi48 = 17,
    /// Other GFX12 RDNA4 silicon
    AmdRdna4Other = 18,
    /// Future AMD RDNA (GFX 13+)
    AmdRdnaFuture = 19,
    /// Ryzen 7000/9000 I/O die Raphael RDNA2 iGPU (GFX 10.3.6)
    AmdLegacyRaphaelIgpu = 20,
    /// Pre-RX 7000 RDNA1 / RDNA2 (RX 5000 / RX 6000 / Rembrandt / Van Gogh)
    AmdLegacyRdna12 = 21,
    /// Legacy GCN / Polaris / Vega (GFX 6..9)
    AmdLegacyGcnVega = 22,

    // ---- NVIDIA GeForce / GSP ----
    /// GeForce RTX 3000 series (Ampere GA10x)
    NvidiaAmpere = 30,
    /// Hopper (GH100)
    NvidiaHopper = 31,
    /// GeForce RTX 4000 series (Ada Lovelace AD10x)
    NvidiaAda = 32,
    /// Blackwell GB10x (Datacenter / GB10)
    NvidiaBlackwellGb10x = 33,
    /// GeForce RTX 5000 series (Blackwell GB20x)
    NvidiaBlackwellGb20x = 34,
    /// Future NVIDIA GSP architecture (Rubin / 0x1c+)
    NvidiaFuture = 35,
    /// Pre-RTX 3000 Turing (RTX 2000 / GTX 1600, 0x16x)
    NvidiaLegacyTuring = 36,
    /// Pre-Turing legacy NVIDIA (Volta / Pascal / Maxwell / Kepler / older)
    NvidiaLegacyPreTuring = 37,

    // ---- Intel Arc ----
    /// Intel Arc A-series Alchemist discrete (DG2-G10 / G11 / G12)
    IntelArcAlchemistDg2 = 50,
    /// Intel Data Center GPU Flex / Arctic Sound-M (Alchemist ATS-M)
    IntelArcAlchemistAtsM = 51,
    /// Core Ultra 100 Meteor Lake integrated Arc (Xe-LPG)
    IntelArcMeteorLake = 52,
    /// Core Ultra 200S/H/U Arrow Lake integrated Arc (Xe-LPG+)
    IntelArcArrowLake = 53,
    /// Core Ultra 200V Lunar Lake integrated Arc 130V/140V (Xe2-LPG)
    IntelArcLunarLake = 54,
    /// Intel Arc B-series Battlemage discrete (BMG-G21+, Xe2-HPG)
    IntelArcBattlemage = 55,
    /// Panther Lake / Wildcat Lake integrated Arc (Xe3)
    IntelArcPantherLake = 56,
    /// Nova Lake-S / Nova Lake-P (Xe3+)
    IntelArcNovaLake = 57,
    /// Intel Crescent Island (GPU D Series)
    IntelArcCrescentIsland = 58,
    /// Pre-Arc Intel UHD / Iris Xe graphics
    IntelLegacyPreArc = 59,
}

impl GpuGen {
    /// Returns `true` if this GPU belongs to the Ringo Kernel v2 Tier-1 Rust target lineup:
    /// Radeon RX 7000+ (RDNA3/4+), GeForce RTX 3000+ (Ampere/Ada/Blackwell+), or Intel Arc.
    #[inline]
    pub const fn is_tier1_target(self) -> bool {
        matches!(
            self,
            Self::AmdRdna3Navi31
                | Self::AmdRdna3Navi32
                | Self::AmdRdna3Navi33
                | Self::AmdRdna3Apu
                | Self::AmdRdna35Apu
                | Self::AmdRdna3Other
                | Self::AmdRdna4Navi44
                | Self::AmdRdna4Navi48
                | Self::AmdRdna4Other
                | Self::AmdRdnaFuture
                | Self::NvidiaAmpere
                | Self::NvidiaHopper
                | Self::NvidiaAda
                | Self::NvidiaBlackwellGb10x
                | Self::NvidiaBlackwellGb20x
                | Self::NvidiaFuture
                | Self::IntelArcAlchemistDg2
                | Self::IntelArcAlchemistAtsM
                | Self::IntelArcMeteorLake
                | Self::IntelArcArrowLake
                | Self::IntelArcLunarLake
                | Self::IntelArcBattlemage
                | Self::IntelArcPantherLake
                | Self::IntelArcNovaLake
                | Self::IntelArcCrescentIsland
        )
    }

    /// Returns a human-readable generation name for dmesg and `/proc/ringo_gpu`.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::AmdRdna3Navi31 => "amd-rdna3-navi31(rx7900)",
            Self::AmdRdna3Navi32 => "amd-rdna3-navi32(rx7800/7700)",
            Self::AmdRdna3Navi33 => "amd-rdna3-navi33(rx7600)",
            Self::AmdRdna3Apu => "amd-rdna3-apu",
            Self::AmdRdna35Apu => "amd-rdna3.5-apu",
            Self::AmdRdna3Other => "amd-rdna3-gfx11",
            Self::AmdRdna4Navi44 => "amd-rdna4-navi44(rx9060)",
            Self::AmdRdna4Navi48 => "amd-rdna4-navi48(rx9070)",
            Self::AmdRdna4Other => "amd-rdna4-gfx12",
            Self::AmdRdnaFuture => "amd-rdna-next",
            Self::AmdLegacyRaphaelIgpu => "amd-legacy-raphael-igpu",
            Self::AmdLegacyRdna12 => "amd-legacy-rdna1/2",
            Self::AmdLegacyGcnVega => "amd-legacy-gcn/vega",
            Self::NvidiaAmpere => "nvidia-ampere(rtx3000)",
            Self::NvidiaHopper => "nvidia-hopper",
            Self::NvidiaAda => "nvidia-ada(rtx4000)",
            Self::NvidiaBlackwellGb10x => "nvidia-blackwell-gb10x",
            Self::NvidiaBlackwellGb20x => "nvidia-blackwell(rtx5000)",
            Self::NvidiaFuture => "nvidia-gsp-next",
            Self::NvidiaLegacyTuring => "nvidia-legacy-turing(rtx2000)",
            Self::NvidiaLegacyPreTuring => "nvidia-legacy-pre-turing",
            Self::IntelArcAlchemistDg2 => "intel-arc-alchemist(dg2)",
            Self::IntelArcAlchemistAtsM => "intel-arc-alchemist(ats-m)",
            Self::IntelArcMeteorLake => "intel-arc-meteor-lake",
            Self::IntelArcArrowLake => "intel-arc-arrow-lake",
            Self::IntelArcLunarLake => "intel-arc-lunar-lake",
            Self::IntelArcBattlemage => "intel-arc-battlemage(bmg)",
            Self::IntelArcPantherLake => "intel-arc-panther-lake",
            Self::IntelArcNovaLake => "intel-arc-nova-lake",
            Self::IntelArcCrescentIsland => "intel-arc-crescent-island",
            Self::IntelLegacyPreArc => "intel-legacy-pre-arc",
        }
    }
}

/// Probe arbitration outcome returned by the Rust GPU policy engine.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ProbeDecision {
    /// Device is a Tier-1 Ringo v2 target GPU; bind with full Rust GPU-RS acceleration.
    AcceptTier1 = 0,
    /// Legacy pre-target GPU allowed in non-strict boot-compatibility mode.
    AcceptLegacyCompat = 1,
    /// Driver cleanly yields the PCI device to another preferred backend (e.g. `i915` -> `xe`,
    /// `nouveau` -> `nova-rs` / `nvidia-open`).
    YieldToPreferred = 2,
    /// Rejected due to `strict_gen=1` policy (pre-RX 7000 / pre-RTX 3000 / pre-Arc).
    RejectLegacy = 3,
    /// Explicitly blocked by module parameter (`force_probe=!id`).
    RejectBlocked = 4,
}

impl ProbeDecision {
    /// Returns `true` if the probing driver is permitted to bind this PCI device.
    #[inline]
    pub const fn allows_probe(self) -> bool {
        matches!(self, Self::AcceptTier1 | Self::AcceptLegacyCompat)
    }

    /// Returns a human-readable probe outcome label.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AcceptTier1 => "tier1-active",
            Self::AcceptLegacyCompat => "legacy-compat",
            Self::YieldToPreferred => "yielded",
            Self::RejectLegacy => "rejected-legacy",
            Self::RejectBlocked => "blocked",
        }
    }
}

// ============================================================================
// 1. AMD Radeon RX 7000+ (RDNA3 / GFX11 & RDNA4 / GFX12+) Classifier
// ============================================================================

/// Extracts the major version from Linux `amdgpu`'s `IP_VERSION(maj, min, rev)`.
#[inline]
pub const fn amd_ip_major(ip_ver: u32) -> u8 {
    ((ip_ver >> 16) & 0xff) as u8
}

/// Extracts the minor version from Linux `amdgpu`'s `IP_VERSION(maj, min, rev)`.
#[inline]
pub const fn amd_ip_minor(ip_ver: u32) -> u8 {
    ((ip_ver >> 8) & 0xff) as u8
}

/// Extracts the revision from Linux `amdgpu`'s `IP_VERSION(maj, min, rev)`.
#[inline]
pub const fn amd_ip_rev(ip_ver: u32) -> u8 {
    (ip_ver & 0xff) as u8
}

/// Builds a Linux `amdgpu` `IP_VERSION(major, minor, rev)` packed `u32`.
#[inline]
pub const fn amd_ip_version(major: u8, minor: u8, rev: u8) -> u32 {
    ((major as u32) << 16) | ((minor as u32) << 8) | (rev as u32)
}

/// Pre-discovery ASIC check in `amdgpu_pci_probe()`.
///
/// All Radeon RX 7000+ (RDNA3 / GFX11) and RX 9000+ (RDNA4 / GFX12) parts use
/// `CHIP_IP_DISCOVERY` (36). Any earlier static `enum amd_asic_type` value
/// (`CHIP_TAHITI..=CHIP_YELLOW_CARP`) is strictly pre-RX 7000 (GCN/Vega/RDNA1/RDNA2).
#[inline]
pub const fn decide_amd_pre_discovery(asic_type: u32, strict_gen: bool) -> ProbeDecision {
    if asic_type >= AMD_CHIP_IP_DISCOVERY {
        ProbeDecision::AcceptTier1
    } else if strict_gen {
        ProbeDecision::RejectLegacy
    } else {
        ProbeDecision::AcceptLegacyCompat
    }
}

/// Classifies an AMD GPU from its discovered `GC_HWIP` IP version.
#[inline]
pub const fn classify_amd_gc_ip(gc_ip_ver: u32, is_apu: bool) -> GpuGen {
    let major = amd_ip_major(gc_ip_ver);
    let minor = amd_ip_minor(gc_ip_ver);
    let rev = amd_ip_rev(gc_ip_ver);

    match major {
        11 => match (minor, rev) {
            (0, 0) => GpuGen::AmdRdna3Navi31,
            (0, 2) => GpuGen::AmdRdna3Navi33,
            (0, 3) => GpuGen::AmdRdna3Navi32,
            (0, 1) | (0, 4) => GpuGen::AmdRdna3Apu,
            (5, _) | (7, _) => GpuGen::AmdRdna35Apu,
            _ => GpuGen::AmdRdna3Other,
        },
        12 => match (minor, rev) {
            (0, 0) => GpuGen::AmdRdna4Navi44,
            (0, 1) => GpuGen::AmdRdna4Navi48,
            _ => GpuGen::AmdRdna4Other,
        },
        13..=u8::MAX => GpuGen::AmdRdnaFuture,
        10 => {
            if minor == 3 && rev == 6 && is_apu {
                GpuGen::AmdLegacyRaphaelIgpu
            } else {
                GpuGen::AmdLegacyRdna12
            }
        }
        1..=9 => GpuGen::AmdLegacyGcnVega,
        0 => GpuGen::Unknown,
    }
}

/// Decides whether `amdgpu` should bind after IP discovery determines `GC_HWIP`.
#[inline]
pub const fn decide_amd_discovery(gc_ip_ver: u32, is_apu: bool, strict_gen: bool) -> (GpuGen, ProbeDecision) {
    let generation = classify_amd_gc_ip(gc_ip_ver, is_apu);
    let decision = if generation.is_tier1_target() {
        ProbeDecision::AcceptTier1
    } else if strict_gen {
        ProbeDecision::RejectLegacy
    } else {
        ProbeDecision::AcceptLegacyCompat
    };
    (generation, decision)
}

// ============================================================================
// 2. NVIDIA GeForce RTX 3000+ (Ampere / Ada / Blackwell) Classifier & Arbiter
// ============================================================================

/// Normalizes either a `nova-core` `drm_nova_architecture` (`0x16..=0x1b`) or a
/// `nouveau` `nvkm_device.card_type` / `chipset` (`0x160..=0x1bf`) into the
/// unified NVIDIA architecture nibble (`0x16` = Turing, `0x17` = Ampere, ...).
#[inline]
pub const fn normalize_nvidia_arch(arch_or_chip: u32) -> u32 {
    if arch_or_chip >= 0x100 {
        arch_or_chip >> 4
    } else {
        arch_or_chip
    }
}

/// Classifies an NVIDIA GPU generation from its architecture ID or `nvkm` card_type/chipset.
#[inline]
pub const fn classify_nvidia_arch(arch_or_chip: u32) -> GpuGen {
    if arch_or_chip == 0 {
        return GpuGen::Unknown;
    }
    let arch = normalize_nvidia_arch(arch_or_chip);
    match arch {
        0x17 => GpuGen::NvidiaAmpere,
        0x18 => GpuGen::NvidiaHopper,
        0x19 => GpuGen::NvidiaAda,
        0x1a => GpuGen::NvidiaBlackwellGb10x,
        0x1b => GpuGen::NvidiaBlackwellGb20x,
        0x1c..=0xff => GpuGen::NvidiaFuture,
        0x16 => GpuGen::NvidiaLegacyTuring,
        _ => GpuGen::NvidiaLegacyPreTuring,
    }
}

/// Returns `true` if the NVIDIA architecture is GeForce RTX 3000+ (Ampere 0x17 or newer).
#[inline]
pub const fn is_nvidia_rtx3000_plus(arch_or_chip: u32) -> bool {
    classify_nvidia_arch(arch_or_chip).is_tier1_target()
}

/// Early PCI probe gate for Linux 7.4 Rust `nova-core` BEFORE enabling BARs / GSP.
///
/// Prevents PCI bind races against `nouveau` and `nvidia-open` unless `nova` is
/// explicitly selected (`ringo_gpu.nvidia_backend=1`).
#[inline]
pub const fn decide_nvidia_nova_early_probe(backend: NvidiaBackendMode) -> ProbeDecision {
    match backend {
        NvidiaBackendMode::Nova => ProbeDecision::AcceptTier1,
        NvidiaBackendMode::Auto
        | NvidiaBackendMode::Nouveau
        | NvidiaBackendMode::Proprietary => ProbeDecision::YieldToPreferred,
    }
}

/// Post-`NV_PMC_BOOT_42` chipset verification inside `nova-core` (`Gpu::new`).
///
/// Enforces the Ringo v2 RTX 3000+ (Ampere/Hopper/Ada/Blackwell+) generation floor.
#[inline]
pub const fn decide_nvidia_nova_chipset(
    chipset: u32,
    arch: u32,
    strict_gen: bool,
) -> (GpuGen, ProbeDecision) {
    let key = if arch != 0 { arch } else { chipset };
    let generation = classify_nvidia_arch(key);
    let decision = if generation.is_tier1_target() {
        ProbeDecision::AcceptTier1
    } else if matches!(generation, GpuGen::NvidiaLegacyTuring) && !strict_gen {
        ProbeDecision::AcceptLegacyCompat
    } else {
        ProbeDecision::RejectLegacy
    };
    (generation, decision)
}

/// Probe arbitration for `nouveau` after `nvkm_device_pci_new` reads `card_type`.
#[inline]
pub const fn decide_nvidia_nouveau_probe(
    card_type: u32,
    backend: NvidiaBackendMode,
    strict_gen: bool,
) -> (GpuGen, ProbeDecision) {
    let generation = classify_nvidia_arch(card_type);
    let decision = match backend {
        NvidiaBackendMode::Proprietary => ProbeDecision::YieldToPreferred,
        NvidiaBackendMode::Nova if generation.is_tier1_target() => ProbeDecision::YieldToPreferred,
        _ => {
            if generation.is_tier1_target() {
                ProbeDecision::AcceptTier1
            } else if strict_gen {
                ProbeDecision::RejectLegacy
            } else {
                ProbeDecision::AcceptLegacyCompat
            }
        }
    };
    (generation, decision)
}

// ============================================================================
// 3. Intel Arc Full-Lineup Classifier & Unified `xe` Arbiter
// ============================================================================

/// Classifies an Intel GPU PCI Device ID against the exact Linux 7.4
/// `include/drm/intel/pciids.h` Arc / Xe-HPG / Xe-LPG / Xe2 / Xe3 tables.
#[inline]
pub const fn classify_intel_pci_id(device_id: u16) -> GpuGen {
    match device_id {
        // Intel Arc Alchemist discrete (DG2-G10 / DG2-G11 / DG2-G12)
        0x5690..=0x5697
        | 0x56a0..=0x56a6
        | 0x56b0..=0x56b3
        | 0x56ba..=0x56bf => GpuGen::IntelArcAlchemistDg2,

        // Intel Data Center GPU Flex / Arctic Sound-M (Alchemist ATS-M)
        0x56c0..=0x56c2 => GpuGen::IntelArcAlchemistAtsM,

        // Core Ultra 100 Meteor Lake integrated Arc (Xe-LPG)
        0x7d40 | 0x7d45 | 0x7d55 | 0x7d60 | 0x7dd5 => GpuGen::IntelArcMeteorLake,

        // Core Ultra 200S/H/U Arrow Lake integrated Arc (Xe-LPG+)
        0x7d41 | 0x7d51 | 0x7d67 | 0x7dd1 | 0xb640 => GpuGen::IntelArcArrowLake,

        // Core Ultra 200V Lunar Lake integrated Arc 130V/140V (Xe2-LPG)
        0x6420 | 0x64a0 | 0x64b0 => GpuGen::IntelArcLunarLake,

        // Intel Arc B-series Battlemage discrete (BMG-G21+, Xe2-HPG)
        0xe202
        | 0xe209
        | 0xe20b..=0xe20d
        | 0xe210..=0xe212
        | 0xe216
        | 0xe220..=0xe223 => GpuGen::IntelArcBattlemage,

        // Panther Lake / Wildcat Lake integrated Arc (Xe3)
        0xb080..=0xb087
        | 0xb08f
        | 0xb090
        | 0xb0a0..=0xb0a1
        | 0xb0b0
        | 0xfd80..=0xfd81 => GpuGen::IntelArcPantherLake,

        // Nova Lake-S / Nova Lake-P (Xe3+)
        0xd740..=0xd743
        | 0xd745
        | 0xd74a..=0xd74b
        | 0xd750..=0xd754 => GpuGen::IntelArcNovaLake,

        // Crescent Island (Intel GPU D Series)
        0x674c..=0x6750 => GpuGen::IntelArcCrescentIsland,

        _ => GpuGen::IntelLegacyPreArc,
    }
}

/// Returns `true` if `device_id` is any Intel Arc / Xe-HPG / Xe2 / Xe3 GPU.
#[inline]
pub const fn is_intel_arc_pci_id(device_id: u16) -> bool {
    classify_intel_pci_id(device_id).is_tier1_target()
}

/// Probe arbitration for Intel `xe` (`drivers/gpu/drm/xe/xe_pci.c`).
///
/// When `intel_arc_xe_unified` is enabled (Ringo v2 default), ALL Intel Arc GPUs
/// — including Alchemist DG2, ATS-M, Meteor Lake, and Arrow Lake which still set
/// `require_force_probe = true` in mainline Linux 7.4 — bind cleanly to `xe`
/// without manual kernel cmdline overrides.
#[inline]
pub const fn decide_intel_xe_probe(
    device_id: u16,
    require_force_probe: bool,
    id_forced: bool,
    id_blocked: bool,
    intel_arc_xe_unified: bool,
    strict_gen: bool,
) -> (GpuGen, ProbeDecision) {
    let generation = classify_intel_pci_id(device_id);
    if id_blocked {
        return (generation, ProbeDecision::RejectBlocked);
    }
    if generation.is_tier1_target() {
        if intel_arc_xe_unified || !require_force_probe || id_forced {
            (generation, ProbeDecision::AcceptTier1)
        } else {
            (generation, ProbeDecision::YieldToPreferred)
        }
    } else if strict_gen && !id_forced {
        (generation, ProbeDecision::RejectLegacy)
    } else if require_force_probe && !id_forced {
        (generation, ProbeDecision::YieldToPreferred)
    } else {
        (generation, ProbeDecision::AcceptLegacyCompat)
    }
}

/// Probe arbitration for legacy Intel `i915` (`drivers/gpu/drm/i915/i915_pci.c`).
///
/// Yields all Intel Arc GPUs cleanly to `xe` when `intel_arc_xe_unified` is enabled
/// (unless explicitly overridden by `i915.force_probe=<id>`).
#[inline]
pub const fn decide_intel_i915_probe(
    device_id: u16,
    id_forced: bool,
    intel_arc_xe_unified: bool,
    strict_gen: bool,
) -> (GpuGen, ProbeDecision) {
    let generation = classify_intel_pci_id(device_id);
    if generation.is_tier1_target() {
        if intel_arc_xe_unified && !id_forced {
            (generation, ProbeDecision::YieldToPreferred)
        } else {
            (generation, ProbeDecision::AcceptTier1)
        }
    } else if strict_gen && !id_forced {
        (generation, ProbeDecision::RejectLegacy)
    } else {
        (generation, ProbeDecision::AcceptLegacyCompat)
    }
}

// ============================================================================
// 4. BORE-GPU Burst-Aware Fair DRM Scheduler Math (`gpu-sched` hot path)
// ============================================================================

/// Runtime parameters governing the pure Rust BORE-GPU fair scheduler.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GpuSchedConfig {
    /// Master enable for Ringo Rust GPU vruntime scheduling (fallback = vanilla CFS math).
    pub enabled: bool,
    /// Couple submitting thread's BORE-RS CPU burst score into GPU burst classification.
    pub bore_boost: bool,
    /// Average GPU job duration <= `interactive_us` qualifies for interactive low-latency boost.
    pub interactive_us: u32,
    /// Average GPU job duration >= `heavy_us` qualifies for compute burst dampening.
    pub heavy_us: u32,
    /// Maximum CPU BORE score (`0..=39`) considered interactive (Wayland compositor / game frame).
    pub interactive_bore_max: u8,
}

impl GpuSchedConfig {
    /// Returns the default BORE-GPU scheduling configuration matching boot-time sysctl defaults.
    pub const fn default_config() -> Self {
        Self {
            enabled: DEFAULT_GPU_SCHED_ENABLE != 0,
            bore_boost: DEFAULT_GPU_BORE_BOOST != 0,
            interactive_us: DEFAULT_GPU_INTERACTIVE_US,
            heavy_us: DEFAULT_GPU_HEAVY_US,
            interactive_bore_max: DEFAULT_GPU_INTERACTIVE_BORE_MAX,
        }
    }
}

/// Classification of a GPU scheduling entity on a given scheduling event.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GpuSchedClass {
    /// Standard fair scheduling without interactive boost or heavy compute dampening.
    Normal = 0,
    /// Interactive low-latency entity (Wayland compositor / game frame) boosted by 1 shift level.
    InteractiveBoost = 1,
    /// Sustained heavy compute/render entity dampened by 1 shift level.
    HeavyDampened = 2,
}

/// Clamps a raw `enum drm_sched_priority` (`i32`) into `0..DRM_SCHED_PRIO_COUNT`.
#[inline]
pub const fn clamp_drm_prio(prio: i32) -> usize {
    if prio <= DRM_SCHED_PRIO_KERNEL {
        0
    } else if prio >= DRM_SCHED_PRIO_LOW {
        DRM_SCHED_PRIO_COUNT - 1
    } else {
        prio as usize
    }
}

/// Returns the vanilla Linux 7.4 vruntime shift for `prio`.
#[inline]
pub const fn base_vruntime_shift(prio: i32) -> u32 {
    GPU_VRUNTIME_BASE_SHIFT[clamp_drm_prio(prio)]
}

/// Classifies an entity and computes its effective BORE-GPU vruntime shift.
///
/// - Interactive Wayland compositor / low-latency game frame entities (short GPU jobs +
///   low CPU BORE burst penalty) receive a 1-tier shift reduction (minimum shift 1),
///   halving their virtual-time penalty rate under GPU contention.
/// - Heavy background compute entities (long GPU jobs >= `heavy_us` at NORMAL/LOW priority,
///   such as local LLM inference or video transcode) receive a 1-tier burst dampening
///   (capped at shift 8) so interactive frames stay smooth without starving compute.
#[inline]
pub const fn calc_gpu_effective_shift(
    prio: i32,
    avg_us: u64,
    sched_avg_us: u64,
    bore_score: u8,
    cfg: &GpuSchedConfig,
) -> (u32, GpuSchedClass) {
    let base = base_vruntime_shift(prio);
    if !cfg.enabled || prio <= DRM_SCHED_PRIO_KERNEL {
        return (base, GpuSchedClass::Normal);
    }

    let interactive_cap = cfg.interactive_us as u64;
    let heavy_floor = cfg.heavy_us as u64;
    let cpu_interactive = !cfg.bore_boost || bore_score <= cfg.interactive_bore_max;
    let cpu_heavy_burst = cfg.bore_boost && bore_score >= 20;

    // Interactive burst boost: short average GPU jobs (or faster than scheduler average
    // within the interactive budget) from an interactive CPU thread.
    if interactive_cap > 0
        && cpu_interactive
        && (avg_us <= interactive_cap || (sched_avg_us > 0 && avg_us <= (sched_avg_us >> 1)))
    {
        let boosted = if base > 1 { base - 1 } else { 1 };
        return (boosted, GpuSchedClass::InteractiveBoost);
    }

    // Heavy compute dampening: long GPU jobs on NORMAL/LOW priority queues.
    if prio >= DRM_SCHED_PRIO_NORMAL
        && heavy_floor > 0
        && (avg_us >= heavy_floor || (cpu_heavy_burst && avg_us >= (heavy_floor >> 1)))
    {
        let dampened = if base < 8 { base + 1 } else { 8 };
        return (dampened, GpuSchedClass::HeavyDampened);
    }

    (base, GpuSchedClass::Normal)
}

/// Computes the relative vruntime saved when an entity drains its job queue.
///
/// Mirrors Linux 7.4 `drm_sched_entity_save_vruntime()`.
#[inline]
pub const fn gpu_sched_save_vruntime(vruntime_ns: i64, min_vruntime_ns: i64) -> i64 {
    if min_vruntime_ns != 0 && vruntime_ns > min_vruntime_ns {
        vruntime_ns.saturating_sub(min_vruntime_ns)
    } else {
        0
    }
}

/// Restores an entity's absolute vruntime when re-joining a runqueue.
///
/// Mirrors Linux 7.4 `drm_sched_entity_restore_vruntime()` while incorporating
/// BORE-GPU interactive tie-breaking and bounded wakeup credit.
#[inline]
#[allow(clippy::too_many_arguments)]
pub const fn gpu_sched_restore_vruntime(
    saved_vruntime_ns: i64,
    min_vruntime_ns: i64,
    prio: i32,
    rq_prio: i32,
    avg_us: u64,
    sched_avg_us: u64,
    bore_score: u8,
    cfg: &GpuSchedConfig,
) -> (i64, GpuSchedClass) {
    let (shift, class) = calc_gpu_effective_shift(prio, avg_us, sched_avg_us, bore_score, cfg);
    let mut rel = saved_vruntime_ns;

    if rel == 0 && rq_prio != DRM_SCHED_PRIO_INVALID {
        if prio > rq_prio {
            // Lower priority must not overtake higher priority already at head of queue.
            let sum_us = 1u64.saturating_add(avg_us).saturating_add(sched_avg_us);
            let clamped_shift = if shift > 12 { 12 } else { shift };
            let shifted_us = (sum_us as u128) << clamped_shift;
            let ns_u128 = shifted_us.saturating_mul(1_000);
            rel = if ns_u128 > i64::MAX as u128 {
                i64::MAX
            } else {
                ns_u128 as i64
            };
        } else if prio < rq_prio {
            // Higher priority enters cleanly ahead of lower-priority head.
            let diff = (rq_prio as i64).saturating_sub(prio as i64);
            rel = diff.saturating_neg();
        } else {
            // Equal priority: favor interactive BORE-GPU entities first, then shorter avg_us.
            rel = match class {
                GpuSchedClass::InteractiveBoost => -2,
                GpuSchedClass::HeavyDampened => 2,
                GpuSchedClass::Normal => {
                    if avg_us <= sched_avg_us {
                        -1
                    } else {
                        1
                    }
                }
            };
        }
    } else if rel > 0 && matches!(class, GpuSchedClass::InteractiveBoost) {
        // Halve residual relative lag for waking interactive compositor/game entities.
        rel >>= 1;
    }

    (min_vruntime_ns.saturating_add(rel), class)
}

/// Advances an entity's vruntime by its latest real GPU execution delta (`delta_ns`).
///
/// Mirrors Linux 7.4 `drm_sched_entity_update_vruntime()` with overflow-safe
/// `i128` arithmetic and BORE-GPU burst scaling.
#[inline]
pub const fn gpu_sched_update_vruntime(
    cur_vruntime_ns: i64,
    delta_ns: i64,
    prio: i32,
    avg_us: u64,
    sched_avg_us: u64,
    bore_score: u8,
    cfg: &GpuSchedConfig,
) -> (i64, GpuSchedClass) {
    let (shift, class) = calc_gpu_effective_shift(prio, avg_us, sched_avg_us, bore_score, cfg);
    if delta_ns <= 0 {
        return (cur_vruntime_ns, class);
    }

    let clamped_shift = if shift > 12 { 12 } else { shift };
    let scaled = (delta_ns as i128) << clamped_shift;
    let sum = (cur_vruntime_ns as i128).saturating_add(scaled);
    let clamped = if sum > i64::MAX as i128 {
        i64::MAX
    } else if sum < i64::MIN as i128 {
        i64::MIN
    } else {
        sum as i64
    };
    (clamped, class)
}

// ============================================================================
// 5. Fixed-Size Probed GPU Registry (Zero-Allocation Telemetry Table)
// ============================================================================

/// Snapshot record of a GPU device evaluated by Ringo GPU-RS.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GpuDeviceRecord {
    /// Whether this registry slot holds a populated GPU record.
    pub occupied: bool,
    /// Packed PCI Bus/Device/Function identifier (`(bus << 8) | devfn`).
    pub pci_bdf: u16,
    /// 16-bit PCI Vendor ID.
    pub pci_vendor: u16,
    /// 16-bit PCI Device ID.
    pub pci_device: u16,
    /// Classified GPU vendor.
    pub vendor: GpuVendor,
    /// Classified GPU hardware generation.
    pub generation: GpuGen,
    /// Kernel driver backend owning or arbitrating this device.
    pub backend: GpuBackend,
    /// Arbitration decision returned by Ringo GPU-RS.
    pub decision: ProbeDecision,
    /// Vendor-specific architecture token (AMD GC IP_VERSION / NVIDIA arch/chip / Intel PCI ID).
    pub hw_id: u32,
}

impl GpuDeviceRecord {
    /// Returns an empty unoccupied GPU slot record.
    pub const fn empty() -> Self {
        Self {
            occupied: false,
            pci_bdf: 0,
            pci_vendor: 0,
            pci_device: 0,
            vendor: GpuVendor::Unknown,
            generation: GpuGen::Unknown,
            backend: GpuBackend::None,
            decision: ProbeDecision::RejectLegacy,
            hw_id: 0,
        }
    }
}

/// Fixed-capacity registry for up to [`MAX_TRACKED_GPUS`] GPUs, usable without heap allocation.
#[derive(Copy, Clone, Debug)]
pub struct GpuRegistry {
    slots: [GpuDeviceRecord; MAX_TRACKED_GPUS],
    count: usize,
}

impl GpuRegistry {
    /// Creates an empty fixed-capacity GPU registry.
    pub const fn new() -> Self {
        Self {
            slots: [GpuDeviceRecord::empty(); MAX_TRACKED_GPUS],
            count: 0,
        }
    }

    /// Inserts or updates a GPU record keyed by `(pci_bdf, pci_vendor, pci_device)`.
    ///
    /// Returns the slot index on success, or `None` if all [`MAX_TRACKED_GPUS`] slots are full.
    pub fn upsert(&mut self, mut rec: GpuDeviceRecord) -> Option<usize> {
        rec.occupied = true;
        let mut i = 0;
        while i < self.count {
            let cur = &self.slots[i];
            if cur.occupied
                && cur.pci_bdf == rec.pci_bdf
                && cur.pci_vendor == rec.pci_vendor
                && cur.pci_device == rec.pci_device
            {
                self.slots[i] = rec;
                return Some(i);
            }
            i += 1;
        }
        if self.count >= MAX_TRACKED_GPUS {
            return None;
        }
        let idx = self.count;
        self.slots[idx] = rec;
        self.count += 1;
        Some(idx)
    }

    /// Returns the number of tracked GPUs in the registry.
    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` if no GPU devices have been recorded yet.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Returns a reference to the tracked GPU record at `idx`, if occupied.
    #[inline]
    pub fn get(&self, idx: usize) -> Option<&GpuDeviceRecord> {
        if idx < self.count && self.slots[idx].occupied {
            Some(&self.slots[idx])
        } else {
            None
        }
    }
}

impl Default for GpuRegistry {
    fn default() -> Self {
        Self::new()
    }
}
