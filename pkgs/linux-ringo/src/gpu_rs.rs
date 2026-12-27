// SPDX-License-Identifier: GPL-2.0
//! Ringo GPU-RS — in-kernel Rust GPU generation arbiter, unified backend router,
//! and BORE-GPU burst-aware fair DRM scheduler for Ringo Kernel v2 (`7.4.0-ringo2`).
//!
//! Covers all three target GPU ecosystems:
//! - AMD Radeon RX 7000+ (RDNA3 / GFX11, RDNA3.5 / GFX11.5-11.7, RDNA4 / GFX12+)
//! - NVIDIA GeForce RTX 3000+ (Ampere, Hopper, Ada Lovelace, Blackwell) with
//!   Linux 7.4 Rust `nova-core`/`nova-drm` arbitration
//! - Intel Arc full lineup (Alchemist DG2/ATS-M, Meteor Lake, Arrow Lake, Lunar Lake,
//!   Battlemage, Panther Lake, Wildcat Lake, Nova Lake, Crescent Island) unified on `xe`
//!
//! All classification, routing, and BORE-GPU vruntime scheduling math live in pure
//! `no_std` Rust (`ringo_gpu_core.rs` + `ringo_gpu_rs.rs`). The companion C file
//! `drivers/gpu/ringo_gpu_ffi.c` provides only thin `EXPORT_SYMBOL_GPL` forwarders,
//! spinlock serialization for the cold-path device registry, boot parameters,
//! sysctl registration, and `/proc/ringo_gpu` formatting.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use kernel::bindings;
use kernel::ffi::{c_char, c_int};
use kernel::prelude::*;

include!("ringo_gpu_core.rs");

/// Log prefix used by `kernel::pr_info!` for this built-in Rust crate.
const __LOG_PREFIX: &[u8] = b"ringo_gpu_rs\0";

/// Runtime sysctl: enable BORE-GPU Rust fair vruntime scheduling (`0` = off, `1` = on).
#[no_mangle]
pub static ringo_gpu_sched_enable: AtomicU8 = AtomicU8::new(DEFAULT_GPU_SCHED_ENABLE);

/// Runtime sysctl: couple BORE-RS CPU interactivity score into GPU scheduling (`0` = off, `1` = on).
#[no_mangle]
pub static ringo_gpu_bore_boost: AtomicU8 = AtomicU8::new(DEFAULT_GPU_BORE_BOOST);

/// Runtime sysctl: average GPU job duration (us) threshold for interactive boost.
#[no_mangle]
pub static ringo_gpu_interactive_us: AtomicU32 = AtomicU32::new(DEFAULT_GPU_INTERACTIVE_US);

/// Runtime sysctl: average GPU job duration (us) threshold for heavy compute dampening.
#[no_mangle]
pub static ringo_gpu_heavy_us: AtomicU32 = AtomicU32::new(DEFAULT_GPU_HEAVY_US);

/// Runtime sysctl: maximum CPU BORE score (`0..=39`) treated as interactive.
#[no_mangle]
pub static ringo_gpu_interactive_bore_max: AtomicU8 =
    AtomicU8::new(DEFAULT_GPU_INTERACTIVE_BORE_MAX);

/// Runtime sysctl / boot param: strict Tier-1 GPU generation enforcement (`0` = compat, `1` = strict).
#[no_mangle]
pub static ringo_gpu_strict_gen: AtomicU8 = AtomicU8::new(DEFAULT_GPU_STRICT_GEN);

/// Runtime sysctl / boot param: unify all Intel Arc GPUs on `xe` (`0` = upstream defaults, `1` = unified).
#[no_mangle]
pub static ringo_gpu_intel_arc_xe: AtomicU8 = AtomicU8::new(DEFAULT_GPU_INTEL_ARC_XE);

/// Runtime sysctl / boot param: NVIDIA RTX 3000+ backend policy
/// (`0` = auto/KMS-safe, `1` = nova-rs, `2` = nouveau, `3` = proprietary).
#[no_mangle]
pub static ringo_gpu_nvidia_backend: AtomicU8 = AtomicU8::new(DEFAULT_GPU_NVIDIA_BACKEND);

/// Runtime sysctl: enable BORE-aware TTM VRAM eviction priority (`0` = off, `1` = on).
#[no_mangle]
pub static ringo_gpu_vram_policy: AtomicU8 = AtomicU8::new(DEFAULT_GPU_VRAM_POLICY);

/// Number of cache-line-aligned per-CPU slots (power of two).
const PERCPU_SLOTS: usize = 256;

/// Cache-line-aligned per-CPU hot telemetry bucket eliminating cross-CPU false sharing.
#[repr(align(64))]
struct PerCpuGpuStats {
    jobs: AtomicU64,
    interactive: AtomicU64,
    heavy: AtomicU64,
    vram_boosts: AtomicU64,
    vram_bulk_demotes: AtomicU64,
}

impl PerCpuGpuStats {
    const fn new() -> Self {
        Self {
            jobs: AtomicU64::new(0),
            interactive: AtomicU64::new(0),
            heavy: AtomicU64::new(0),
            vram_boosts: AtomicU64::new(0),
            vram_bulk_demotes: AtomicU64::new(0),
        }
    }
}

static PERCPU_GPU_STATS: [PerCpuGpuStats; PERCPU_SLOTS] =
    [const { PerCpuGpuStats::new() }; PERCPU_SLOTS];

/// Cold-path probe telemetry counters (boot/hotplug only).
static STAT_PROBES_TIER1: AtomicU64 = AtomicU64::new(0);
static STAT_PROBES_COMPAT: AtomicU64 = AtomicU64::new(0);
static STAT_PROBES_YIELDED: AtomicU64 = AtomicU64::new(0);
static STAT_PROBES_REJECTED: AtomicU64 = AtomicU64::new(0);

/// Registry holder synchronized externally by `ringo_gpu_reg_lock` in `ringo_gpu_ffi.c`.
struct SyncRegistry(UnsafeCell<GpuRegistry>);

// SAFETY: All accesses to `RINGO_GPU_REGISTRY` occur exclusively while the caller
// in `drivers/gpu/ringo_gpu_ffi.c` holds `ringo_gpu_reg_lock`.
unsafe impl Sync for SyncRegistry {}

static RINGO_GPU_REGISTRY: SyncRegistry = SyncRegistry(UnsafeCell::new(GpuRegistry::new()));

#[inline]
fn load_sched_config() -> GpuSchedConfig {
    GpuSchedConfig {
        enabled: ringo_gpu_sched_enable.load(Ordering::Relaxed) != 0,
        bore_boost: ringo_gpu_bore_boost.load(Ordering::Relaxed) != 0,
        interactive_us: ringo_gpu_interactive_us.load(Ordering::Relaxed),
        heavy_us: ringo_gpu_heavy_us.load(Ordering::Relaxed),
        interactive_bore_max: ringo_gpu_interactive_bore_max.load(Ordering::Relaxed),
    }
}

#[inline]
fn strict_gen_enabled() -> bool {
    ringo_gpu_strict_gen.load(Ordering::Relaxed) != 0
}

#[inline]
fn intel_arc_xe_enabled() -> bool {
    ringo_gpu_intel_arc_xe.load(Ordering::Relaxed) != 0
}

#[inline]
fn nvidia_backend_mode() -> NvidiaBackendMode {
    NvidiaBackendMode::from_u8(ringo_gpu_nvidia_backend.load(Ordering::Relaxed))
}

#[inline]
fn record_probe_stat(decision: ProbeDecision) {
    match decision {
        ProbeDecision::AcceptTier1 => {
            STAT_PROBES_TIER1.fetch_add(1, Ordering::Relaxed);
        }
        ProbeDecision::AcceptLegacyCompat => {
            STAT_PROBES_COMPAT.fetch_add(1, Ordering::Relaxed);
        }
        ProbeDecision::YieldToPreferred => {
            STAT_PROBES_YIELDED.fetch_add(1, Ordering::Relaxed);
        }
        ProbeDecision::RejectLegacy | ProbeDecision::RejectBlocked => {
            STAT_PROBES_REJECTED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[inline]
fn current_cpu_slot() -> &'static PerCpuGpuStats {
    let idx = (kernel::cpu::CpuId::current().as_u32() as usize) & (PERCPU_SLOTS - 1);
    &PERCPU_GPU_STATS[idx]
}

#[inline]
fn notify_power_gpu_interactive() {
    #[cfg(CONFIG_RINGO_POWER_RS)]
    // SAFETY: Pure lock-free timestamp update.
    unsafe {
        bindings::ringo_power_notify_gpu_interactive_now();
    }
}

/// Called under `stats->lock` (preemption disabled): uses plain relaxed
/// load+add+store on the CPU-private cache line to avoid `lock xadd` and
/// cross-CPU cache-line bouncing.
#[inline]
fn record_sched_class(class: GpuSchedClass) {
    let slot = current_cpu_slot();
    let jobs = slot.jobs.load(Ordering::Relaxed);
    slot.jobs.store(jobs.wrapping_add(1), Ordering::Relaxed);
    match class {
        GpuSchedClass::InteractiveBoost => {
            let v = slot.interactive.load(Ordering::Relaxed);
            slot.interactive.store(v.wrapping_add(1), Ordering::Relaxed);
            notify_power_gpu_interactive();
        }
        GpuSchedClass::HeavyDampened => {
            let v = slot.heavy.load(Ordering::Relaxed);
            slot.heavy.store(v.wrapping_add(1), Ordering::Relaxed);
        }
        GpuSchedClass::Normal => {}
    }
}

#[inline]
fn record_vram_class(class: GpuVramClass) {
    let slot = current_cpu_slot();
    match class {
        GpuVramClass::InteractiveProtected => {
            slot.vram_boosts.fetch_add(1, Ordering::Relaxed);
        }
        GpuVramClass::BulkDemoted => {
            slot.vram_bulk_demotes.fetch_add(1, Ordering::Relaxed);
        }
        GpuVramClass::Normal => {}
    }
}

/// SAFETY: Caller must hold `ringo_gpu_reg_lock`.
#[inline]
unsafe fn registry_upsert_locked(rec: GpuDeviceRecord) {
    // SAFETY: Exclusive access is guaranteed by `ringo_gpu_reg_lock` held by caller.
    unsafe {
        (*RINGO_GPU_REGISTRY.0.get()).upsert(rec);
    }
}

/// Logs the Ringo GPU-RS startup banner during subsys initialization.
///
/// # Safety
///
/// Must be called once during kernel initialization.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_init() {
    let nv_mode = nvidia_backend_mode();
    pr_info!(
        "{} {} (Tier-1: Radeon RX 7000+ RDNA3/4, GeForce RTX 3000+ [backend={}], Intel Arc->xe={}, strict_gen={})\n",
        RINGO_GPU_PROGNAME,
        RINGO_GPU_VERSION,
        nv_mode.as_str(),
        u8::from(intel_arc_xe_enabled()),
        u8::from(strict_gen_enabled()),
    );
}

/// Pre-discovery ASIC gate for `amdgpu_pci_probe()`.
///
/// # Safety
///
/// Caller must hold `ringo_gpu_reg_lock`.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_amd_pre_discovery(
    pci_bdf: u16,
    pci_device: u16,
    asic_type: u32,
) -> u8 {
    let decision = decide_amd_pre_discovery(asic_type, strict_gen_enabled());
    if asic_type < AMD_CHIP_IP_DISCOVERY {
        record_probe_stat(decision);
        let generation = if asic_type >= 26 {
            GpuGen::AmdLegacyRdna12
        } else {
            GpuGen::AmdLegacyGcnVega
        };
        // SAFETY: Caller holds `ringo_gpu_reg_lock`.
        unsafe {
            registry_upsert_locked(GpuDeviceRecord {
                occupied: true,
                pci_bdf,
                pci_vendor: PCI_VENDOR_AMD,
                pci_device,
                vendor: GpuVendor::Amd,
                generation,
                backend: GpuBackend::Amdgpu,
                decision,
                hw_id: asic_type,
            });
        }
        if !decision.allows_probe() {
            pr_info!(
                "AMD PCI {:04x} (asic_type={}) rejected by strict RX 7000+ (RDNA3/4) policy\n",
                pci_device,
                asic_type
            );
        }
    }
    decision as u8
}

/// Post-IP-discovery gate and registration for AMD `amdgpu` (`GC_HWIP`).
///
/// # Safety
///
/// Caller must hold `ringo_gpu_reg_lock`.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_amd_discovery(
    pci_bdf: u16,
    pci_device: u16,
    gc_ip_ver: u32,
    is_apu: bool,
) -> u8 {
    let (generation, decision) = decide_amd_discovery(gc_ip_ver, is_apu, strict_gen_enabled());
    record_probe_stat(decision);

    // SAFETY: Caller holds `ringo_gpu_reg_lock`.
    unsafe {
        registry_upsert_locked(GpuDeviceRecord {
            occupied: true,
            pci_bdf,
            pci_vendor: PCI_VENDOR_AMD,
            pci_device,
            vendor: GpuVendor::Amd,
            generation,
            backend: GpuBackend::Amdgpu,
            decision,
            hw_id: gc_ip_ver,
        });
    }

    pr_info!(
        "AMD PCI {:04x} GC IP {}.{}.{} -> {} [{}]\n",
        pci_device,
        amd_ip_major(gc_ip_ver),
        amd_ip_minor(gc_ip_ver),
        amd_ip_rev(gc_ip_ver),
        generation.as_str(),
        decision.as_str(),
    );

    decision as u8
}

/// Unified Intel Arc -> `xe` probe arbiter (`drivers/gpu/drm/xe/xe_pci.c`).
///
/// # Safety
///
/// Caller must hold `ringo_gpu_reg_lock`.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_intel_xe_probe(
    pci_bdf: u16,
    pci_device: u16,
    require_force_probe: bool,
    id_forced: bool,
    id_blocked: bool,
) -> u8 {
    let (generation, decision) = decide_intel_xe_probe(
        pci_device,
        require_force_probe,
        id_forced,
        id_blocked,
        intel_arc_xe_enabled(),
        strict_gen_enabled(),
    );
    record_probe_stat(decision);

    if decision.allows_probe() || generation.is_tier1_target() {
        // SAFETY: Caller holds `ringo_gpu_reg_lock`.
        unsafe {
            registry_upsert_locked(GpuDeviceRecord {
                occupied: true,
                pci_bdf,
                pci_vendor: PCI_VENDOR_INTEL,
                pci_device,
                vendor: GpuVendor::Intel,
                generation,
                backend: GpuBackend::Xe,
                decision,
                hw_id: u32::from(pci_device),
            });
        }
    }

    if generation.is_tier1_target() {
        pr_info!(
            "Intel PCI {:04x} -> {} via xe [{}]\n",
            pci_device,
            generation.as_str(),
            decision.as_str(),
        );
    }

    decision as u8
}

/// Intel `i915` yield arbiter (`drivers/gpu/drm/i915/i915_pci.c`).
///
/// # Safety
///
/// Caller must hold `ringo_gpu_reg_lock`.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_intel_i915_probe(
    pci_bdf: u16,
    pci_device: u16,
    id_forced: bool,
) -> u8 {
    let (generation, decision) =
        decide_intel_i915_probe(pci_device, id_forced, intel_arc_xe_enabled(), strict_gen_enabled());
    record_probe_stat(decision);

    if decision.allows_probe() {
        // SAFETY: Caller holds `ringo_gpu_reg_lock`.
        unsafe {
            registry_upsert_locked(GpuDeviceRecord {
                occupied: true,
                pci_bdf,
                pci_vendor: PCI_VENDOR_INTEL,
                pci_device,
                vendor: GpuVendor::Intel,
                generation,
                backend: GpuBackend::I915,
                decision,
                hw_id: u32::from(pci_device),
            });
        }
    } else if matches!(decision, ProbeDecision::YieldToPreferred) {
        pr_info!(
            "Intel PCI {:04x} ({}) yielded from i915 to unified xe driver\n",
            pci_device,
            generation.as_str(),
        );
    }

    decision as u8
}

/// Early probe gate for Linux 7.4 Rust `nova-core` (`drivers/gpu/nova-core/driver.rs`).
///
/// # Safety
///
/// Caller must hold `ringo_gpu_reg_lock`.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_nova_early_probe(pci_bdf: u16, pci_device: u16) -> u8 {
    let mode = nvidia_backend_mode();
    let decision = decide_nvidia_nova_early_probe(mode);
    if !decision.allows_probe() {
        record_probe_stat(decision);
        let _ = (pci_bdf, pci_device);
    }
    decision as u8
}

/// Post-`NV_PMC_BOOT_42` chipset gate and registration for `nova-core` (`drivers/gpu/nova-core/gpu.rs`).
///
/// # Safety
///
/// Caller must hold `ringo_gpu_reg_lock`.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_nova_verify_chipset(
    pci_bdf: u16,
    pci_device: u16,
    chipset: u32,
    arch: u32,
) -> u8 {
    let (generation, decision) = decide_nvidia_nova_chipset(chipset, arch, strict_gen_enabled());
    record_probe_stat(decision);

    // SAFETY: Caller holds `ringo_gpu_reg_lock`.
    unsafe {
        registry_upsert_locked(GpuDeviceRecord {
            occupied: true,
            pci_bdf,
            pci_vendor: PCI_VENDOR_NVIDIA,
            pci_device,
            vendor: GpuVendor::Nvidia,
            generation,
            backend: GpuBackend::NovaRs,
            decision,
            hw_id: chipset,
        });
    }

    pr_info!(
        "NVIDIA PCI {:04x} chipset={:#x} arch={:#x} -> {} via nova-rs [{}]\n",
        pci_device,
        chipset,
        arch,
        generation.as_str(),
        decision.as_str(),
    );

    decision as u8
}

/// Probe arbiter for `nouveau` (`drivers/gpu/drm/nouveau/nouveau_drm.c`).
///
/// # Safety
///
/// Caller must hold `ringo_gpu_reg_lock`.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_nouveau_probe(
    pci_bdf: u16,
    pci_device: u16,
    card_type: u32,
    chipset: u32,
) -> u8 {
    let mode = nvidia_backend_mode();
    let (generation, decision) = decide_nvidia_nouveau_probe(card_type, mode, strict_gen_enabled());
    record_probe_stat(decision);

    let backend = match (mode, decision) {
        (NvidiaBackendMode::Proprietary, ProbeDecision::YieldToPreferred) => {
            GpuBackend::NvidiaProprietary
        }
        (NvidiaBackendMode::Nova, ProbeDecision::YieldToPreferred) => GpuBackend::NovaRs,
        _ => GpuBackend::Nouveau,
    };

    // SAFETY: Caller holds `ringo_gpu_reg_lock`.
    unsafe {
        registry_upsert_locked(GpuDeviceRecord {
            occupied: true,
            pci_bdf,
            pci_vendor: PCI_VENDOR_NVIDIA,
            pci_device,
            vendor: GpuVendor::Nvidia,
            generation,
            backend,
            decision,
            hw_id: if chipset != 0 { chipset } else { card_type },
        });
    }

    pr_info!(
        "NVIDIA PCI {:04x} card_type={:#x} -> {} (mode={}) [{}]\n",
        pci_device,
        card_type,
        generation.as_str(),
        mode.as_str(),
        decision.as_str(),
    );

    decision as u8
}

/// Pure Rust BORE-GPU fair scheduler: save relative vruntime on queue drain.
///
/// # Safety
///
/// Always safe to call (pure lock-free arithmetic).
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_sched_save_vruntime(
    vruntime_ns: i64,
    min_vruntime_ns: i64,
) -> i64 {
    gpu_sched_save_vruntime(vruntime_ns, min_vruntime_ns)
}

/// Pure Rust BORE-GPU fair scheduler: restore absolute vruntime on entity wakeup.
///
/// # Safety
///
/// Always safe to call (pure lock-free arithmetic + relaxed atomic counters).
#[export]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn ringo_gpu_rs_sched_restore_vruntime(
    saved_vruntime_ns: i64,
    min_vruntime_ns: i64,
    prio: c_int,
    rq_prio: c_int,
    avg_us: u64,
    sched_avg_us: u64,
    bore_score: u8,
) -> i64 {
    let cfg = load_sched_config();
    let (vruntime, class) = gpu_sched_restore_vruntime(
        saved_vruntime_ns,
        min_vruntime_ns,
        prio,
        rq_prio,
        avg_us,
        sched_avg_us,
        bore_score,
        &cfg,
    );
    record_sched_class(class);
    vruntime
}

/// Pure Rust BORE-GPU fair scheduler: accumulate GPU execution delta into vruntime.
///
/// # Safety
///
/// Always safe to call (pure lock-free arithmetic + relaxed atomic counters).
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_sched_update_vruntime(
    cur_vruntime_ns: i64,
    delta_ns: i64,
    prio: c_int,
    avg_us: u64,
    sched_avg_us: u64,
    bore_score: u8,
) -> i64 {
    let cfg = load_sched_config();
    let (vruntime, class) = gpu_sched_update_vruntime(
        cur_vruntime_ns,
        delta_ns,
        prio,
        avg_us,
        sched_avg_us,
        bore_score,
        &cfg,
    );
    record_sched_class(class);
    vruntime
}

/// Computes BORE-aware TTM VRAM eviction priority for `amdgpu_bo_create()`.
///
/// # Safety
///
/// Always safe to call (pure lock-free arithmetic + relaxed per-CPU counters).
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_vram_priority(
    is_kernel_bo: bool,
    is_discardable: bool,
    is_vram_domain: bool,
    size_bytes: u64,
    bore_score: u8,
) -> u8 {
    let enabled = ringo_gpu_vram_policy.load(Ordering::Relaxed) != 0;
    let inter_max = ringo_gpu_interactive_bore_max.load(Ordering::Relaxed);
    let (prio, class) = calc_vram_bo_priority(
        is_kernel_bo,
        is_discardable,
        is_vram_domain,
        size_bytes,
        bore_score,
        enabled,
        inter_max,
    );
    record_vram_class(class);
    prio
}

/// Returns the number of tracked GPUs in the registry.
///
/// # Safety
///
/// Caller must hold `ringo_gpu_reg_lock`.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_registry_len() -> u32 {
    // SAFETY: Caller holds `ringo_gpu_reg_lock`.
    unsafe { (*RINGO_GPU_REGISTRY.0.get()).len() as u32 }
}

/// Copies a tracked GPU slot record into `out`.
///
/// # Safety
///
/// Caller must hold `ringo_gpu_reg_lock` and pass a valid writable `out` pointer.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_registry_get(
    idx: u32,
    out: *mut bindings::ringo_gpu_slot_info,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: Caller holds `ringo_gpu_reg_lock`.
    let rec = unsafe { (*RINGO_GPU_REGISTRY.0.get()).get(idx as usize).copied() };
    let Some(r) = rec else {
        return false;
    };
    // SAFETY: `out` is non-null and writable per caller contract.
    unsafe {
        (*out).pci_bdf = r.pci_bdf;
        (*out).pci_vendor = r.pci_vendor;
        (*out).pci_device = r.pci_device;
        (*out).vendor = r.vendor as u8;
        (*out).generation = r.generation as u8;
        (*out).backend = r.backend as u8;
        (*out).decision = r.decision as u8;
        (*out)._pad = 0;
        (*out).hw_id = r.hw_id;
    }
    true
}

/// Copies a snapshot of atomic telemetry counters into `out`.
///
/// # Safety
///
/// `out` must be a valid writable pointer to `struct ringo_gpu_stats`.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_get_stats(out: *mut bindings::ringo_gpu_stats) {
    if out.is_null() {
        return;
    }
    let mut jobs = 0u64;
    let mut interactive = 0u64;
    let mut heavy = 0u64;
    let mut vram_boosts = 0u64;
    let mut vram_bulk_demotes = 0u64;
    for slot in &PERCPU_GPU_STATS {
        jobs = jobs.wrapping_add(slot.jobs.load(Ordering::Relaxed));
        interactive = interactive.wrapping_add(slot.interactive.load(Ordering::Relaxed));
        heavy = heavy.wrapping_add(slot.heavy.load(Ordering::Relaxed));
        vram_boosts = vram_boosts.wrapping_add(slot.vram_boosts.load(Ordering::Relaxed));
        vram_bulk_demotes =
            vram_bulk_demotes.wrapping_add(slot.vram_bulk_demotes.load(Ordering::Relaxed));
    }
    // SAFETY: `out` is non-null and writable per caller contract.
    unsafe {
        (*out).jobs_scheduled = jobs;
        (*out).interactive_boosts = interactive;
        (*out).heavy_dampens = heavy;
        (*out).vram_boosts = vram_boosts;
        (*out).vram_bulk_demotes = vram_bulk_demotes;
        (*out).probes_accepted_tier1 = STAT_PROBES_TIER1.load(Ordering::Relaxed);
        (*out).probes_accepted_compat = STAT_PROBES_COMPAT.load(Ordering::Relaxed);
        (*out).probes_yielded = STAT_PROBES_YIELDED.load(Ordering::Relaxed);
        (*out).probes_rejected = STAT_PROBES_REJECTED.load(Ordering::Relaxed);
    }
}

/// Returns a static NUL-terminated vendor name string for `/proc/ringo_gpu`.
///
/// # Safety
///
/// Always safe to call; returned pointer has `'static` lifetime.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_vendor_name(vendor: u8) -> *const c_char {
    match vendor {
        1 => b"amd\0".as_ptr(),
        2 => b"nvidia\0".as_ptr(),
        3 => b"intel\0".as_ptr(),
        _ => b"unknown\0".as_ptr(),
    }
}

/// Returns a static NUL-terminated GPU generation name string for `/proc/ringo_gpu`.
///
/// # Safety
///
/// Always safe to call; returned pointer has `'static` lifetime.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_gen_name(generation: u8) -> *const c_char {
    match generation {
        10 => b"amd-rdna3-navi31(rx7900)\0".as_ptr(),
        11 => b"amd-rdna3-navi32(rx7800/7700)\0".as_ptr(),
        12 => b"amd-rdna3-navi33(rx7600)\0".as_ptr(),
        13 => b"amd-rdna3-apu\0".as_ptr(),
        14 => b"amd-rdna3.5-apu\0".as_ptr(),
        15 => b"amd-rdna3-gfx11\0".as_ptr(),
        16 => b"amd-rdna4-navi44(rx9060)\0".as_ptr(),
        17 => b"amd-rdna4-navi48(rx9070)\0".as_ptr(),
        18 => b"amd-rdna4-gfx12\0".as_ptr(),
        19 => b"amd-rdna-next\0".as_ptr(),
        20 => b"amd-legacy-raphael-igpu\0".as_ptr(),
        21 => b"amd-legacy-rdna1/2\0".as_ptr(),
        22 => b"amd-legacy-gcn/vega\0".as_ptr(),
        30 => b"nvidia-ampere(rtx3000)\0".as_ptr(),
        31 => b"nvidia-hopper\0".as_ptr(),
        32 => b"nvidia-ada(rtx4000)\0".as_ptr(),
        33 => b"nvidia-blackwell-gb10x\0".as_ptr(),
        34 => b"nvidia-blackwell(rtx5000)\0".as_ptr(),
        35 => b"nvidia-gsp-next\0".as_ptr(),
        36 => b"nvidia-legacy-turing(rtx2000)\0".as_ptr(),
        37 => b"nvidia-legacy-pre-turing\0".as_ptr(),
        50 => b"intel-arc-alchemist(dg2)\0".as_ptr(),
        51 => b"intel-arc-alchemist(ats-m)\0".as_ptr(),
        52 => b"intel-arc-meteor-lake\0".as_ptr(),
        53 => b"intel-arc-arrow-lake\0".as_ptr(),
        54 => b"intel-arc-lunar-lake\0".as_ptr(),
        55 => b"intel-arc-battlemage(bmg)\0".as_ptr(),
        56 => b"intel-arc-panther-lake\0".as_ptr(),
        57 => b"intel-arc-nova-lake\0".as_ptr(),
        58 => b"intel-arc-crescent-island\0".as_ptr(),
        59 => b"intel-legacy-pre-arc\0".as_ptr(),
        _ => b"unknown\0".as_ptr(),
    }
}

/// Returns a static NUL-terminated active backend name string for `/proc/ringo_gpu`.
///
/// # Safety
///
/// Always safe to call; returned pointer has `'static` lifetime.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_backend_name(backend: u8) -> *const c_char {
    match backend {
        1 => b"amdgpu+ringo-rs\0".as_ptr(),
        2 => b"xe+ringo-rs\0".as_ptr(),
        3 => b"i915\0".as_ptr(),
        4 => b"nova-rs\0".as_ptr(),
        5 => b"nouveau+ringo-rs\0".as_ptr(),
        6 => b"nvidia-open\0".as_ptr(),
        _ => b"none\0".as_ptr(),
    }
}

/// Returns a static NUL-terminated probe decision name string for `/proc/ringo_gpu`.
///
/// # Safety
///
/// Always safe to call; returned pointer has `'static` lifetime.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_decision_name(decision: u8) -> *const c_char {
    match decision {
        0 => b"tier1-active\0".as_ptr(),
        1 => b"legacy-compat\0".as_ptr(),
        2 => b"yielded\0".as_ptr(),
        3 => b"rejected-legacy\0".as_ptr(),
        4 => b"blocked\0".as_ptr(),
        _ => b"unknown\0".as_ptr(),
    }
}

/// Returns a static NUL-terminated NVIDIA backend mode name string for `/proc/ringo_gpu`.
///
/// # Safety
///
/// Always safe to call; returned pointer has `'static` lifetime.
#[export]
pub unsafe extern "C" fn ringo_gpu_rs_nvidia_mode_name(mode: u8) -> *const c_char {
    match mode {
        1 => b"nova\0".as_ptr(),
        2 => b"nouveau\0".as_ptr(),
        3 => b"proprietary\0".as_ptr(),
        _ => b"auto\0".as_ptr(),
    }
}
