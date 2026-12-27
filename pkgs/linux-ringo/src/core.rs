// SPDX-License-Identifier: GPL-2.0
// Pure `no_std`, allocation-free, panic-free Rust core of the Ringo BORE-RS
// (Burst-Oriented Response Enhancer) CPU scheduler.
//
// This file is shared verbatim between the Linux 7.4 in-kernel scheduler
// (`kernel/sched/bore_rs.rs`) and the host unit-test crate (`ringo-bore-core`).

/// Version identifier reported in dmesg and `/proc/bore`.
pub const BORE_VERSION: &str = "7.1.0-ringo";

/// Author credit for the upstream BORE algorithm.
pub const BORE_AUTHOR: &str = "Masahito Suzuki";

/// Program banner reported on boot.
pub const BORE_PROGNAME: &str = "Ringo BORE-RS CPU Scheduler";

/// Maximum fixed-point burst penalty (40 nice levels * 256 - 1).
pub const MAX_BURST_PENALTY: u32 = (40 << 8) - 1;

/// Maximum number of child/sibling samples averaged into a burst cache entry.
pub const BURST_CACHE_SAMPLE_LIMIT: u32 = 63;

/// Maximum number of child/sibling tasks scanned per burst cache refresh.
pub const BURST_CACHE_SCAN_LIMIT: u32 = BURST_CACHE_SAMPLE_LIMIT * 2;

/// Maximum number of threads scanned in a thread group when inspecting children.
pub const BURST_CACHE_THREAD_LIMIT: u32 = 126;

/// Right-shift applied to nanosecond timestamps stored in packed 64-bit [`BoreBc`].
pub const BORE_BC_TIMESTAMP_SHIFT: u32 = 16;

/// Number of extra low-priority decay tiers appended below nice +19 on 64-bit CPUs.
pub const BORE_PRIO_EXT: usize = 7;

/// Standard Linux CFS/EEVDF nice level width (nice -20..=+19).
pub const NICE_WIDTH: usize = 40;

/// Maximum BORE effective priority index (inclusive).
pub const BORE_MAX_PRIO: usize = NICE_WIDTH - 1 + BORE_PRIO_EXT;

/// `NICE_0_LOAD_SHIFT` on 64-bit Linux (`SCHED_FIXEDPOINT_SHIFT * 2 = 20`).
pub const NICE_0_LOAD_SHIFT: u32 = 20;

/// Nanoseconds per microsecond.
pub const NSEC_PER_USEC: u64 = 1_000;

/// Default `sched_bore` enable flag (1 = enabled).
pub const DEFAULT_SCHED_BORE: u8 = 1;

/// Default `sched_burst_inherit_type` (2 = ancestor hub inheritance).
pub const DEFAULT_BURST_INHERIT_TYPE: u8 = 2;

/// Default `sched_burst_protect_slice_lv` (1 = conditional weight bypass).
pub const DEFAULT_BURST_PROTECT_SLICE_LV: u8 = 1;

/// Default `sched_burst_smoothness` (binary smoothing shift).
pub const DEFAULT_BURST_SMOOTHNESS: u8 = 1;

/// Default `sched_burst_penalty_offset` (burst tolerance exponent).
pub const DEFAULT_BURST_PENALTY_OFFSET: u8 = 24;

/// Default `sched_burst_penalty_scale` (fixed-point penalty slope / 1024).
pub const DEFAULT_BURST_PENALTY_SCALE: u32 = 1_536;

/// Default `sched_burst_cache_lifetime` in nanoseconds (75 ms).
pub const DEFAULT_BURST_CACHE_LIFETIME_NS: u32 = 75_000_000;

/// Default `sched_credit_cap_us` in microseconds (16 ms).
pub const DEFAULT_CREDIT_CAP_US: u32 = 16_000;

/// Default `sched_bore_cache_bias` (1 = keep interactive tasks on previous idle LLC CPU).
pub const DEFAULT_BORE_CACHE_BIAS: u8 = 1;

/// Default maximum BORE integer score considered interactive for cache/power hints.
pub const DEFAULT_BORE_INTERACTIVE_SCORE_MAX: u8 = 12;

/// Returns `true` when `select_idle_sibling()` should prefer the task's previous
/// idle CPU within the same LLC/3D V-Cache domain to preserve hot cache lines.
#[inline]
pub const fn should_prefer_prev_llc(
    bore_score: u8,
    futex_waiting: bool,
    bias_enabled: bool,
    interactive_max: u8,
) -> bool {
    if !bias_enabled {
        return false;
    }
    futex_waiting || bore_score <= interactive_max
}

/// Linux 7.4 `sched_prio_to_weight[40]` table (`kernel/sched/core.c`).
pub const SCHED_PRIO_TO_WEIGHT: [u32; NICE_WIDTH] = [
    /* -20 */ 88_761, 71_755, 56_483, 46_273, 36_291,
    /* -15 */ 29_154, 23_254, 18_705, 14_949, 11_916,
    /* -10 */ 9_548, 7_620, 6_100, 4_904, 3_906,
    /*  -5 */ 3_121, 2_501, 1_991, 1_586, 1_277,
    /*   0 */ 1_024, 820, 655, 526, 423,
    /*   5 */ 335, 272, 215, 172, 137,
    /*  10 */ 110, 87, 70, 56, 45,
    /*  15 */ 36, 29, 23, 18, 15,
];

/// Linux 7.4 `sched_prio_to_wmult[40]` table (`kernel/sched/core.c`).
pub const SCHED_PRIO_TO_WMULT: [u32; NICE_WIDTH] = [
    /* -20 */ 48_388, 59_856, 76_040, 92_818, 118_348,
    /* -15 */ 147_320, 184_698, 229_616, 287_308, 360_437,
    /* -10 */ 449_829, 563_644, 704_093, 875_809, 1_099_582,
    /*  -5 */ 1_376_151, 1_717_300, 2_157_191, 2_708_050, 3_363_326,
    /*   0 */ 4_194_304, 5_237_765, 6_557_202, 8_165_337, 10_153_587,
    /*   5 */ 12_820_798, 15_790_321, 19_976_592, 24_970_740, 31_350_126,
    /*  10 */ 39_045_157, 49_367_440, 61_356_676, 76_695_844, 95_443_717,
    /*  15 */ 119_304_647, 148_102_320, 186_737_708, 238_609_294, 286_331_153,
];

/// Extended BORE 7.1.0 fixed-point weights for priorities 40..=46 on 64-bit CPUs.
pub const BORE_EXT_WEIGHT_FP: [u32; BORE_PRIO_EXT] =
    [12_288, 9_830, 7_864, 6_291, 5_033, 4_027, 3_221];

/// Extended BORE 7.1.0 inverse weights (`2^32 / weight`) for priorities 40..=46.
pub const BORE_EXT_WMULT: [u32; BORE_PRIO_EXT] = [
    357_913_941,
    447_410_632,
    559_263_290,
    699_101_337,
    873_841_945,
    1_092_139_685,
    1_365_428_908,
];

/// Compile-time builder for the fixed-point reciprocal lookup table used by
/// burst-cache averaging (`ceil(2^32 / i)` for `i in 1..=63`).
pub const fn build_reciprocal_lut() -> [u32; (BURST_CACHE_SAMPLE_LIMIT + 1) as usize] {
    let mut lut = [0u32; (BURST_CACHE_SAMPLE_LIMIT + 1) as usize];
    let mut i: u64 = 1;
    while i <= BURST_CACHE_SAMPLE_LIMIT as u64 {
        lut[i as usize] = ((0xffff_ffff_u64 + i) / i) as u32;
        i += 1;
    }
    lut
}

/// Precomputed reciprocal lookup table (`lut[0] = 0`).
pub const BORE_RECIPROCAL_LUT: [u32; (BURST_CACHE_SAMPLE_LIMIT + 1) as usize] =
    build_reciprocal_lut();

/// Returns the clamped effective priority index in `0..=BORE_MAX_PRIO`.
#[inline]
pub const fn clamp_prio(prio: usize) -> usize {
    if prio > BORE_MAX_PRIO {
        BORE_MAX_PRIO
    } else {
        prio
    }
}

/// Returns the 20-bit fixed-point weight for `prio` (matching `prio_weight_fp()`).
#[inline]
pub fn prio_weight_fp(prio: usize) -> u32 {
    let p = clamp_prio(prio);
    if p < NICE_WIDTH {
        SCHED_PRIO_TO_WEIGHT[p] << 10
    } else {
        BORE_EXT_WEIGHT_FP[p - NICE_WIDTH]
    }
}

/// Returns the inverse weight multiplier for `prio` (matching `prio_wmult()`).
#[inline]
pub fn prio_wmult(prio: usize) -> u32 {
    let p = clamp_prio(prio);
    if p < NICE_WIDTH {
        SCHED_PRIO_TO_WMULT[p]
    } else {
        BORE_EXT_WMULT[p - NICE_WIDTH]
    }
}

/// Computes `(weight, inv_weight)` for a 64-bit Linux `struct load_weight`.
#[inline]
pub fn calc_load_weight(prio: i32) -> (u64, u32) {
    let idx = if prio < 0 { 0 } else { prio as usize };
    let clamped = clamp_prio(idx);
    let weight = u64::from(prio_weight_fp(clamped) >> (20 - NICE_0_LOAD_SHIFT));
    let inv_weight = prio_wmult(clamped);
    (weight, inv_weight)
}

/// Fast integer `floor(log2(v) + 1)` with `fp` fractional bits.
///
/// On x86-64-v3 (`-Ctarget-cpu=x86-64-v3`), `leading_zeros()` lowers directly
/// to the hardware `lzcnt` instruction.
#[inline]
pub fn log2p1_u64_u32fp(v: u64, fp: u8) -> u32 {
    if v == 0 {
        return 0;
    }
    let clz = v.leading_zeros();
    let exponent = 64 - clz;
    let frac_bits = u32::from(fp);
    let mantissa = if frac_bits == 0 || frac_bits >= 64 {
        0
    } else {
        (((v << clz) << 1) >> (64 - frac_bits)) as u32
    };
    (exponent << frac_bits) | mantissa
}

/// Computes the BORE burst penalty in `0..=MAX_BURST_PENALTY`.
#[inline]
pub fn calc_burst_penalty(burst_time: u64, offset: u8, scale: u32) -> u32 {
    let greed = log2p1_u64_u32fp(burst_time, 8);
    let tolerance = u32::from(offset) << 8;
    let diff = greed.wrapping_sub(tolerance) as i32;
    let penalty = (diff & !(diff >> 31)) as u32;
    let scaled_penalty = ((u64::from(penalty) * u64::from(scale)) >> 10) as u32;
    let overflow = scaled_penalty.wrapping_sub(MAX_BURST_PENALTY) as i32;
    scaled_penalty.wrapping_sub((overflow & !(overflow >> 31)) as u32)
}

/// Rescales a virtual time delta when a task's BORE effective priority changes.
#[inline]
pub fn rescale_slice(delta: u64, old_prio: u8, new_prio: u8) -> u64 {
    let unscaled = ((u128::from(delta) * u128::from(prio_weight_fp(usize::from(old_prio)))) >> 20)
        as u64;
    ((u128::from(unscaled) * u128::from(prio_wmult(usize::from(new_prio)))) >> 22) as u64
}

/// Binary asymmetric smoothing used when restarting a task's burst window.
#[inline]
pub fn binary_smooth(new_val: u32, old_val: u32, smoothness: u8) -> u32 {
    if new_val > old_val {
        let shift = u32::from(smoothness.min(3));
        let increment = new_val - old_val;
        let round = (1u32 << shift) - 1;
        old_val + ((increment.saturating_add(round)) >> shift)
    } else {
        new_val
    }
}

/// Extracts the integer burst score (`0..=39`) from a fixed-point `penalty`.
#[inline]
pub const fn bore_score_from_penalty(penalty: u16) -> u8 {
    (penalty >> 8) as u8
}

/// Computes the BORE effective priority index (`0..=BORE_MAX_PRIO`).
#[inline]
pub fn calc_effective_prio(
    static_prio: i32,
    max_rt_prio: i32,
    penalty: u16,
    bore_enabled: bool,
) -> u8 {
    let mut prio = static_prio - max_rt_prio;
    if bore_enabled {
        prio += i32::from(bore_score_from_penalty(penalty));
    }
    if prio < 0 {
        0
    } else if prio > BORE_MAX_PRIO as i32 {
        BORE_MAX_PRIO as u8
    } else {
        prio as u8
    }
}

/// Computes the combined penalty from current and previous burst penalties.
/// Kernel threads (`PF_KTHREAD`) are never penalized.
#[inline]
pub const fn calc_updated_penalty(curr_penalty: u16, prev_penalty: u16, is_kthread: bool) -> u16 {
    if is_kthread {
        0
    } else if curr_penalty >= prev_penalty {
        curr_penalty
    } else {
        prev_penalty
    }
}

/// Computes the wakeup deadline credit in nanoseconds, capped by `credit_cap_us`.
#[inline]
pub fn calc_sleep_credit_ns(slept_ns: i64, credit_cap_us: u32) -> u64 {
    if slept_ns <= 0 || credit_cap_us == 0 {
        return 0;
    }
    let cap = u64::from(credit_cap_us).saturating_mul(NSEC_PER_USEC);
    (slept_ns as u64).min(cap)
}

/// Computes the BORE base time slice as the smallest multiple of one timer tick
/// that is at least `min_base_slice_ns`.
#[inline]
pub fn calc_base_slice_ns(min_base_slice_ns: u32, hz: u32) -> u32 {
    let tick = 1_000_000_000u32 / hz.max(1);
    let mult = min_base_slice_ns.div_ceil(tick).max(1);
    tick.saturating_mul(mult)
}

/// Decides whether EEVDF slice protection remains active for the running entity.
#[inline]
pub const fn should_allow_protect_slice(
    bore_enabled: bool,
    cond_enabled: bool,
    prefer_enabled: bool,
    is_task: bool,
    futex_waiting: bool,
) -> bool {
    if !bore_enabled {
        return true;
    }
    (cond_enabled || prefer_enabled) && (!is_task || !futex_waiting)
}

/// Decides whether a heavier (more interactive under BORE) waking task should
/// cancel the current task's slice protection and preempt it immediately.
#[inline]
pub const fn should_preempt_weight(
    bore_enabled: bool,
    cond_enabled: bool,
    prefer_enabled: bool,
    pse_weight: u64,
    se_weight: u64,
    pse_eligible: bool,
    pse_before_se: bool,
    se_eligible: bool,
) -> bool {
    if !bore_enabled || !cond_enabled {
        return false;
    }
    let not_heavier = if prefer_enabled {
        pse_weight <= se_weight
    } else {
        pse_weight < se_weight
    };
    if not_heavier || !pse_eligible {
        return false;
    }
    pse_before_se || !se_eligible
}

/// Computes the virtual slice offset used in `place_entity()`.
#[inline]
pub const fn calc_place_vslice(
    vslice: u64,
    bore_enabled: bool,
    is_initial_or_wakeup: bool,
    futex_waiting: bool,
) -> u64 {
    if bore_enabled && futex_waiting {
        return 0;
    }
    if bore_enabled && is_initial_or_wakeup {
        return vslice >> 1;
    }
    vslice
}

/// Returns `(inherit_enabled, ancestor_enabled)` static-key states for
/// `sched_burst_inherit_type`.
#[inline]
pub const fn compute_inherit_key_states(inherit_type: u8) -> (bool, bool) {
    match inherit_type {
        1 => (true, false),
        2 => (true, true),
        _ => (false, false),
    }
}

/// Returns `(cond_enabled, prefer_enabled)` static-key states for
/// `sched_burst_protect_slice_lv`.
#[inline]
pub const fn compute_protect_slice_key_states(lv: u8) -> (bool, bool) {
    let cond = lv == 1 || lv == 2;
    let prefer = lv >= 2;
    (cond, prefer)
}

/// Helpers for the packed 64-bit burst-cache entry (`struct bore_bc`).
///
/// Layout: low 48 bits = `timestamp >> BORE_BC_TIMESTAMP_SHIFT`,
/// high 16 bits = `penalty`.
pub struct BoreBc;

impl BoreBc {
    const TIMESTAMP_MASK: u64 = (1u64 << 48) - 1;

    /// Packs a shifted 48-bit timestamp and 16-bit penalty into a single `u64`.
    #[inline]
    pub fn pack(shifted_timestamp: u64, penalty: u16) -> u64 {
        (shifted_timestamp & Self::TIMESTAMP_MASK) | (u64::from(penalty) << 48)
    }

    /// Extracts the unshifted nanosecond timestamp from a raw packed entry.
    #[inline]
    pub const fn timestamp(raw: u64) -> u64 {
        (raw & Self::TIMESTAMP_MASK) << BORE_BC_TIMESTAMP_SHIFT
    }

    /// Extracts the cached 16-bit penalty from a raw packed entry.
    #[inline]
    pub const fn penalty(raw: u64) -> u16 {
        (raw >> 48) as u16
    }

    /// Returns `true` if the cached entry is older than `lifetime_ns`.
    #[inline]
    pub const fn is_expired(raw: u64, now: u64, lifetime_ns: u32) -> bool {
        now.wrapping_sub(Self::timestamp(raw)) > lifetime_ns as u64
    }

    /// Computes `floor(total / count)` using the precomputed reciprocal LUT.
    #[inline]
    pub fn average(count: u32, total: u32) -> u32 {
        if count == 0 {
            0
        } else if count == 1 {
            total
        } else {
            let idx = (count.min(BURST_CACHE_SAMPLE_LIMIT)) as usize;
            ((u64::from(total) * u64::from(BORE_RECIPROCAL_LUT[idx])) >> 32) as u32
        }
    }

    /// Builds the updated packed 64-bit cache entry.
    #[inline]
    pub fn updated_value(current_task_penalty: u16, count: u32, total: u32, now: u64) -> u64 {
        let avg = Self::average(count, total);
        let penalty = avg.max(u32::from(current_task_penalty)) as u16;
        Self::pack(now >> BORE_BC_TIMESTAMP_SHIFT, penalty)
    }
}
