//! Host unit-test crate for the pure `no_std` Ringo Kernel v4 Rust cores
//! (non-x86/legacy pruned, MAD Kalman BORE-RS, IP_VERSION-fixed GPU-RS, EDP tickless POWER-RS, Ski-Rental NTSYNC-RS, flow-EWMA NET-RS).

#![no_std]

include!("core.rs");

/// Pure `no_std` Ringo GPU-RS core (shared verbatim with `drivers/gpu/ringo_gpu_core.rs`).
pub mod gpu {
    include!("gpu_core.rs");
}

/// Pure `no_std` Ringo NTSYNC-RS core (`drivers/misc/ntsync_core.rs`).
pub mod ntsync {
    include!("ntsync_core.rs");
}

/// Pure `no_std` Ringo ZRAM-RS core (`drivers/block/zram_core.rs`).
pub mod zram {
    include!("zram_core.rs");
}

/// Pure `no_std` Ringo POWER-RS core (`drivers/cpuidle/governors/power_core.rs`).
pub mod power {
    include!("power_core.rs");
}

/// Pure `no_std` Ringo BORE-IO core (`block/io_core.rs`).
pub mod io {
    include!("io_core.rs");
}

/// Pure `no_std` Ringo NET-RS BORE-FQ core (`net/sched/net_core.rs`).
pub mod net {
    include!("net_core.rs");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reciprocal_lut_matches_exact_division() {
        assert_eq!(BORE_RECIPROCAL_LUT[0], 0);
        for count in 1..=BURST_CACHE_SAMPLE_LIMIT {
            for sample in [0u32, 1, 255, 1024, MAX_BURST_PENALTY] {
                let total = sample * count;
                assert_eq!(
                    BoreBc::average(count, total),
                    sample,
                    "count={count}, sample={sample}"
                );
            }
            let total = MAX_BURST_PENALTY * count + count.saturating_sub(1);
            assert_eq!(BoreBc::average(count, total), total / count);
        }
    }

    #[test]
    fn log2p1_edge_cases_and_monotonicity() {
        assert_eq!(log2p1_u64_u32fp(0, 8), 0);
        assert_eq!(log2p1_u64_u32fp(1, 8), 1 << 8);
        assert_eq!(log2p1_u64_u32fp(2, 8), 2 << 8);
        // Minimax cubic-factored Q8.8: 256 * log2(1.5) = 149.75 -> 150 (exact within 0.25 LSB)
        assert_eq!(log2p1_u64_u32fp(3, 8), (2 << 8) | 150);
        assert_eq!(log2p1_u64_u32fp(4, 8), 3 << 8);
        assert_eq!(log2p1_u64_u32fp(u64::MAX, 8), (64 << 8) | 0xff);

        let mut prev = 0;
        for shift in 0..64u32 {
            let cur = log2p1_u64_u32fp(1u64 << shift, 8);
            assert!(cur >= prev);
            prev = cur;
        }

        // Strict monotonicity across all 256 mantissa steps at fixed exponent 2^32
        let mut prev_m = 0;
        for m in 0..256u64 {
            let v = (1u64 << 32) | (m << 24);
            let cur = log2p1_u64_u32fp(v, 8);
            assert!(cur >= prev_m, "non-monotonic at m={m}: {cur} < {prev_m}");
            prev_m = cur;
        }
    }

    #[test]
    fn calc_burst_penalty_matches_bore_7_1_golden_values() {
        // Below tolerance (2^23 ns ~= 8.39 ms) -> zero penalty
        assert_eq!(calc_burst_penalty(0, 24, 1536), 0);
        assert_eq!(calc_burst_penalty(1 << 22, 24, 1536), 0);
        assert_eq!(calc_burst_penalty((1 << 23) - 1, 24, 1536), 0);

        // At 2^23 ns: greed = 24 << 8 = tolerance -> 0
        assert_eq!(calc_burst_penalty(1 << 23, 24, 1536), 0);

        // At 2^24 ns: greed = 25 << 8 -> diff = 256 -> (256 * 1536) >> 10 = 384
        assert_eq!(calc_burst_penalty(1 << 24, 24, 1536), 384);

        // At 2^25 ns: greed = 26 << 8 -> diff = 512 -> (512 * 1536) >> 10 = 768
        assert_eq!(calc_burst_penalty(1 << 25, 24, 1536), 768);

        // Clamped at MAX_BURST_PENALTY for extreme burst times
        assert_eq!(calc_burst_penalty(u64::MAX, 24, 1536), MAX_BURST_PENALTY);
        assert_eq!(calc_burst_penalty(1 << 60, 24, 4095), MAX_BURST_PENALTY);
    }

    #[test]
    fn weights_and_extended_priorities_match_linux_64bit() {
        // Nice 0 (prio index 20) -> 1024 << 10 = 1_048_576, wmult = 4_194_304
        assert_eq!(calc_load_weight(20), (1_048_576, 4_194_304));
        // Nice -20 (prio index 0) -> 88_761 << 10
        assert_eq!(calc_load_weight(0), (88_761 << 10, 48_388));
        // Nice +19 (prio index 39) -> 15 << 10 = 15_360
        assert_eq!(calc_load_weight(39), (15_360, 286_331_153));
        // Extended priority 40 and 46 (clamped above 46)
        assert_eq!(calc_load_weight(40), (12_288, 357_913_941));
        assert_eq!(calc_load_weight(46), (3_221, 1_365_428_908));
        assert_eq!(calc_load_weight(99), (3_221, 1_365_428_908));
        assert_eq!(calc_load_weight(-5), calc_load_weight(0));

        // Verify strict weight monotonicity across all 47 levels
        let mut prev_w = u64::MAX;
        for prio in 0..=(BORE_MAX_PRIO as i32) {
            let (w, inv) = calc_load_weight(prio);
            assert!(w < prev_w, "prio={prio} weight not strictly decreasing");
            assert!(inv > 0);
            prev_w = w;
        }
    }

    #[test]
    fn binary_smooth_asymmetric_behavior() {
        // Rising penalty is smoothed (shift=1 -> ceil(diff/2))
        assert_eq!(binary_smooth(100, 0, 1), 50);
        assert_eq!(binary_smooth(101, 0, 1), 51);
        assert_eq!(binary_smooth(10, 10, 1), 10);
        // Falling penalty drops immediately
        assert_eq!(binary_smooth(20, 100, 1), 20);
        assert_eq!(binary_smooth(0, 100, 3), 0);
        // Smoothness 0 -> instant rise
        assert_eq!(binary_smooth(100, 0, 0), 100);
        // Smoothness 3 -> ceil(diff/8)
        assert_eq!(binary_smooth(9, 0, 3), 2);
    }

    #[test]
    fn rescale_slice_round_trip_is_accurate() {
        let delta = 2_000_000u64;
        // Same priority preserves delta exactly (fast path)
        assert_eq!(rescale_slice(delta, 20, 20), delta);
        // Lowering penalty (higher numeric prio -> lower numeric prio) shrinks vruntime slice
        let faster = rescale_slice(delta, 30, 20);
        assert!(faster < delta);
        // Raising penalty expands vruntime slice
        let slower = rescale_slice(delta, 20, 30);
        assert!(slower > delta);
        // Round-trip error across all priority pairs stays tiny
        for old_p in [0u8, 10, 20, 30, 39, 46] {
            for new_p in [0u8, 10, 20, 30, 39, 46] {
                let fwd = rescale_slice(delta, old_p, new_p);
                let back = rescale_slice(fwd, new_p, old_p);
                assert!((back as i64 - delta as i64).abs() <= 16_000, "old={old_p} new={new_p} back={back}");
            }
        }
    }

    #[test]
    fn v3_bore_math_eoq_renewal_concave_credit_and_bc() {
        // EOQ square-root table bounds & monotonicity
        assert_eq!(BORE_VSLICE_SCALE_Q8[0], 96);
        assert_eq!(BORE_VSLICE_SCALE_Q8[NICE_WIDTH - 1], 384);
        for i in 1..NICE_WIDTH {
            assert!(BORE_VSLICE_SCALE_Q8[i] >= BORE_VSLICE_SCALE_Q8[i - 1]);
        }
        assert_eq!(calc_place_vslice_v3(10_000, true, true, false, true, 0), 0);
        let vs_inter = calc_place_vslice_v3(10_000, true, true, false, false, 0);
        let vs_heavy = calc_place_vslice_v3(10_000, true, true, false, false, 39);
        assert_eq!(vs_inter, 3_750);
        assert_eq!(vs_heavy, 15_000);
        assert!(calc_place_vslice_v3(10_000, true, true, true, false, 0) < vs_inter);

        // Renewal duty cycle & hysteresis smoothing
        assert_eq!(calc_duty_cycle_q8(0, 0), 0);
        assert_eq!(calc_duty_cycle_q8(100, 100), 128);
        assert_eq!(calc_duty_cycle_q8(900, 100), 230);
        // High-duty CPU hog decays slowly instead of dropping straight to 0
        assert_eq!(smooth_penalty_v3(0, 1000, 1, 220, 0, true), 500);
        // Normal duty drops immediately
        assert_eq!(smooth_penalty_v3(0, 1000, 1, 100, 0, true), 0);
        // Low-duty interactive task strengthens upward smoothing (shift 1 -> 2)
        assert_eq!(smooth_penalty_v3(100, 0, 1, 20, 0, true), 25);

        // Michaelis-Menten concave sleep credit: strictly increasing & diminishing returns
        let c1 = calc_sleep_credit_concave_ns(2_000_000, 16_000, 0, true);
        let c2 = calc_sleep_credit_concave_ns(4_000_000, 16_000, 0, true);
        let c3 = calc_sleep_credit_concave_ns(6_000_000, 16_000, 0, true);
        assert!(c1 < c2 && c2 < c3);
        assert!(c2 - c1 > c3 - c2, "credit must be strictly concave");
        // High-duty hog receives strictly less credit than low-duty interactive task
        let c_hog = calc_sleep_credit_concave_ns(4_000_000, 16_000, 200, true);
        assert!(c_hog < c2);
        // Disabled falls back to linear cap
        assert_eq!(calc_sleep_credit_concave_ns(4_000_000, 16_000, 200, false), 4_000_000);

        // Active-weighted convex burst cache
        let bc_raw = BoreBc::updated_value_v3(0, 4, 1600, 2, 1600, 100_000_000);
        // avg_all = 400, avg_active = 800, blend = (1200 + 800)/4 = 500
        assert_eq!(BoreBc::penalty(bc_raw), 500);

        // v4 EWMD/MAD Kalman-inspired adaptive hysteresis
        // High jitter (mad >= 256) strengthens rising smoothing (shift 1 -> 2)
        assert_eq!(smooth_penalty_v3(100, 0, 1, 128, 300, true), 25);
        // Stable task (mad < 64) with large jump (>= 512) at sustained duty (>= 128) reacts faster (shift 1 -> 0)
        assert_eq!(smooth_penalty_v3(600, 0, 1, 150, 32, true), 600);
        // Mid-high duty (> 128) + high jitter (mad >= 384) damps falling drops by 3/4
        assert_eq!(smooth_penalty_v3(0, 1000, 1, 150, 400, true), 250);
    }

    #[test]
    fn effective_prio_and_kthread_exemption() {
        assert_eq!(calc_updated_penalty(500, 300, false), 500);
        assert_eq!(calc_updated_penalty(200, 300, false), 300);
        assert_eq!(calc_updated_penalty(500, 300, true), 0);

        // static_prio 120 (nice 0), MAX_RT_PRIO 100, score 5 -> prio 25
        assert_eq!(calc_effective_prio(120, 100, 5 << 8, true), 25);
        // When disabled, burst score is ignored
        assert_eq!(calc_effective_prio(120, 100, 5 << 8, false), 20);
        // Clamping at bounds
        assert_eq!(calc_effective_prio(139, 100, 39 << 8, true), BORE_MAX_PRIO as u8);
        assert_eq!(calc_effective_prio(90, 100, 0, true), 0);
    }

    #[test]
    fn base_slice_and_sleep_credit() {
        assert_eq!(calc_base_slice_ns(2_000_000, 1_000), 2_000_000);
        assert_eq!(calc_base_slice_ns(1_500_000, 1_000), 2_000_000);
        assert_eq!(calc_base_slice_ns(2_000_000, 250), 4_000_000);
        assert_eq!(calc_base_slice_ns(0, 1_000), 1_000_000);

        assert_eq!(calc_sleep_credit_ns(-10, 16_000), 0);
        assert_eq!(calc_sleep_credit_ns(0, 16_000), 0);
        assert_eq!(calc_sleep_credit_ns(5_000_000, 0), 0);
        assert_eq!(calc_sleep_credit_ns(5_000_000, 16_000), 5_000_000);
        assert_eq!(calc_sleep_credit_ns(50_000_000, 16_000), 16_000_000);
    }

    #[test]
    fn protect_slice_preempt_and_vslice_truth_tables() {
        // BORE off -> always allow protect slice, never preempt by weight, untouched vslice
        assert!(should_allow_protect_slice(false, false, false, true, true));
        assert!(!should_preempt_weight(false, true, true, 999, 1, true, true, false));
        assert_eq!(calc_place_vslice(1000, false, true, true), 1000);

        // Futex waiter never keeps slice protection and gets 0 vslice
        assert!(!should_allow_protect_slice(true, true, true, true, true));
        assert_eq!(calc_place_vslice(1000, true, false, true), 0);
        // Non-task entity keeps slice protection even if flag passed
        assert!(should_allow_protect_slice(true, true, false, false, true));
        // Level 0 (both cond & prefer false) disables slice protection under BORE
        assert!(!should_allow_protect_slice(true, false, false, true, false));
        // Level 3 (prefer false, cond false) disables slice protection under BORE
        assert!(!should_allow_protect_slice(true, false, false, true, false));
        // Level 2 (cond true, prefer true) allows equal-weight preemption to fall through cleanly
        assert!(!should_preempt_weight(true, true, true, 100, 100, true, true, true));
        assert!(should_preempt_weight(true, true, false, 100, 100, true, true, false));
        assert!(!should_preempt_weight(true, true, true, 100, 100, true, true, false));
        assert!(should_preempt_weight(true, true, false, 200, 100, true, true, true));
        assert!(should_preempt_weight(true, true, false, 200, 100, true, false, false));
        assert!(!should_preempt_weight(true, true, false, 200, 100, true, false, true));
        assert!(!should_preempt_weight(true, true, false, 200, 100, false, true, false));

        // Wakeup / initial placement halves vslice under BORE
        assert_eq!(calc_place_vslice(1000, true, true, false), 500);
        assert_eq!(calc_place_vslice(1000, true, false, false), 1000);
    }

    #[test]
    fn bore_bc_packing_and_expiry() {
        let now = 100_000_000u64;
        let raw = BoreBc::updated_value(500, 2, 1600, now);
        assert_eq!(BoreBc::penalty(raw), 800);
        assert_eq!(BoreBc::timestamp(raw), now & !((1u64 << BORE_BC_TIMESTAMP_SHIFT) - 1));
        assert!(!BoreBc::is_expired(raw, now + 50_000_000, 75_000_000));
        assert!(BoreBc::is_expired(raw, now + 76_000_000, 75_000_000));

        // Current task penalty dominates smaller sibling average
        let raw2 = BoreBc::updated_value(2000, 2, 1600, now);
        assert_eq!(BoreBc::penalty(raw2), 2000);

        // Static key transitions
        assert_eq!(compute_inherit_key_states(0), (false, false));
        assert_eq!(compute_inherit_key_states(1), (true, false));
        assert_eq!(compute_inherit_key_states(2), (true, true));
        assert_eq!(compute_protect_slice_key_states(0), (false, false));
        assert_eq!(compute_protect_slice_key_states(1), (true, false));
        assert_eq!(compute_protect_slice_key_states(2), (true, true));
        assert_eq!(compute_protect_slice_key_states(3), (false, true));
    }
}

#[cfg(test)]
mod gpu_tests {
    use super::gpu::*;

    #[test]
    fn amd_rx7000_and_rdna4_classification_and_gating() {
        // Pre-discovery: CHIP_SIENNA_CICHLID (30, RX 6800/6900 RDNA2) is pre-RX 7000
        assert_eq!(decide_amd_pre_discovery(30, false), ProbeDecision::AcceptLegacyCompat);
        assert_eq!(decide_amd_pre_discovery(30, true), ProbeDecision::RejectLegacy);
        // CHIP_IP_DISCOVERY (36) proceeds to IP discovery
        assert_eq!(decide_amd_pre_discovery(AMD_CHIP_IP_DISCOVERY, true), ProbeDecision::AcceptTier1);

        // RDNA3 (RX 7000 series): Navi 31, Navi 32 (including real HW 0x0b000300), Navi 33, Phoenix, Strix Point, Gorgon Halo
        assert_eq!(amd_ip_version(11, 0, 3), 0x0b00_0300);
        assert_eq!(amd_ip_major(0x0b00_0300), 11);
        assert_eq!(amd_ip_minor(0x0b00_0300), 0);
        assert_eq!(amd_ip_rev(0x0b00_0300), 3);
        assert_eq!(
            decide_amd_discovery(0x0b00_0300, false, true),
            (GpuGen::AmdRdna3Navi32, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(11, 0, 0), false, true),
            (GpuGen::AmdRdna3Navi31, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(11, 0, 3), false, true),
            (GpuGen::AmdRdna3Navi32, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(11, 0, 2), false, true),
            (GpuGen::AmdRdna3Navi33, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(11, 0, 1), true, true),
            (GpuGen::AmdRdna3Apu, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(11, 5, 0), true, true),
            (GpuGen::AmdRdna35Apu, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(11, 7, 0), true, true),
            (GpuGen::AmdRdna35Apu, ProbeDecision::AcceptTier1)
        );

        // RDNA4 (RX 9000 series) & future RDNA
        assert_eq!(
            decide_amd_discovery(amd_ip_version(12, 0, 0), false, true),
            (GpuGen::AmdRdna4Navi44, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(12, 0, 1), false, true),
            (GpuGen::AmdRdna4Navi48, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(13, 0, 0), false, true),
            (GpuGen::AmdRdnaFuture, ProbeDecision::AcceptTier1)
        );

        // Pre-RX 7000: RX 6000 RDNA2 (10.3.0), Raphael iGPU (10.3.6), Vega (9.0.1)
        assert_eq!(
            decide_amd_discovery(amd_ip_version(10, 3, 0), false, false),
            (GpuGen::AmdLegacyRdna12, ProbeDecision::AcceptLegacyCompat)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(10, 3, 0), false, true),
            (GpuGen::AmdLegacyRdna12, ProbeDecision::RejectLegacy)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(10, 3, 6), true, false),
            (GpuGen::AmdLegacyRaphaelIgpu, ProbeDecision::AcceptLegacyCompat)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(10, 3, 6), true, true),
            (GpuGen::AmdLegacyRaphaelIgpu, ProbeDecision::RejectLegacy)
        );
        assert_eq!(
            decide_amd_discovery(amd_ip_version(9, 0, 1), false, true),
            (GpuGen::AmdLegacyGcnVega, ProbeDecision::RejectLegacy)
        );
    }

    #[test]
    fn nvidia_rtx3000_plus_classification_and_nova_arbiter() {
        // Unified arch normalization works for both nova-core (0x16..0x1b) and nouveau (0x160..0x1b0)
        assert_eq!(classify_nvidia_arch(0x16), GpuGen::NvidiaLegacyTuring);
        assert_eq!(classify_nvidia_arch(0x160), GpuGen::NvidiaLegacyTuring);
        assert_eq!(classify_nvidia_arch(0x162), GpuGen::NvidiaLegacyTuring);
        assert!(!is_nvidia_rtx3000_plus(0x16));

        assert_eq!(classify_nvidia_arch(0x17), GpuGen::NvidiaAmpere);
        assert_eq!(classify_nvidia_arch(0x172), GpuGen::NvidiaAmpere);
        assert_eq!(classify_nvidia_arch(0x18), GpuGen::NvidiaHopper);
        assert_eq!(classify_nvidia_arch(0x19), GpuGen::NvidiaAda);
        assert_eq!(classify_nvidia_arch(0x192), GpuGen::NvidiaAda);
        assert_eq!(classify_nvidia_arch(0x1a), GpuGen::NvidiaBlackwellGb10x);
        assert_eq!(classify_nvidia_arch(0x1b), GpuGen::NvidiaBlackwellGb20x);
        assert_eq!(classify_nvidia_arch(0x1b2), GpuGen::NvidiaBlackwellGb20x);
        assert_eq!(classify_nvidia_arch(0x1c), GpuGen::NvidiaFuture);
        assert!(is_nvidia_rtx3000_plus(0x170));
        assert!(is_nvidia_rtx3000_plus(0x190));
        assert!(is_nvidia_rtx3000_plus(0x1b0));

        // Early nova-core probe guard avoids races unless Nova backend is selected
        assert_eq!(decide_nvidia_nova_early_probe(NvidiaBackendMode::Auto), ProbeDecision::YieldToPreferred);
        assert_eq!(decide_nvidia_nova_early_probe(NvidiaBackendMode::Nouveau), ProbeDecision::YieldToPreferred);
        assert_eq!(decide_nvidia_nova_early_probe(NvidiaBackendMode::Proprietary), ProbeDecision::YieldToPreferred);
        assert_eq!(decide_nvidia_nova_early_probe(NvidiaBackendMode::Nova), ProbeDecision::AcceptTier1);

        // Post-BOOT42 nova-core chipset check enforces RTX 3000+ floor
        assert_eq!(
            decide_nvidia_nova_chipset(0x172, 0x17, true),
            (GpuGen::NvidiaAmpere, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_nvidia_nova_chipset(0x1b2, 0x1b, true),
            (GpuGen::NvidiaBlackwellGb20x, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_nvidia_nova_chipset(0x162, 0x16, true),
            (GpuGen::NvidiaLegacyTuring, ProbeDecision::RejectLegacy)
        );
        assert_eq!(
            decide_nvidia_nova_chipset(0x162, 0x16, false),
            (GpuGen::NvidiaLegacyTuring, ProbeDecision::AcceptLegacyCompat)
        );

        // Nouveau yields RTX 3000+ to Nova when Nova mode is selected, or all GPUs in Proprietary mode
        assert_eq!(
            decide_nvidia_nouveau_probe(0x170, NvidiaBackendMode::Auto, false),
            (GpuGen::NvidiaAmpere, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_nvidia_nouveau_probe(0x190, NvidiaBackendMode::Nova, false),
            (GpuGen::NvidiaAda, ProbeDecision::YieldToPreferred)
        );
        assert_eq!(
            decide_nvidia_nouveau_probe(0x1b0, NvidiaBackendMode::Proprietary, false),
            (GpuGen::NvidiaBlackwellGb20x, ProbeDecision::YieldToPreferred)
        );
        // Turing RTX 2000 rejected under strict_gen=true
        assert_eq!(
            decide_nvidia_nouveau_probe(0x160, NvidiaBackendMode::Auto, true),
            (GpuGen::NvidiaLegacyTuring, ProbeDecision::RejectLegacy)
        );
    }

    #[test]
    fn intel_arc_full_lineup_unified_xe_routing() {
        let arc_samples = [
            (0x56a0u16, GpuGen::IntelArcAlchemistDg2), // Arc A770
            (0x56a5u16, GpuGen::IntelArcAlchemistDg2), // Arc A380
            (0x5690u16, GpuGen::IntelArcAlchemistDg2), // Arc A770M
            (0x56c0u16, GpuGen::IntelArcAlchemistAtsM), // Flex 170
            (0x7d55u16, GpuGen::IntelArcMeteorLake),   // Meteor Lake Arc
            (0x7d51u16, GpuGen::IntelArcArrowLake),    // Arrow Lake Arc
            (0x64a0u16, GpuGen::IntelArcLunarLake),    // Lunar Lake Arc 140V
            (0xe20bu16, GpuGen::IntelArcBattlemage),   // Arc B580
            (0xe220u16, GpuGen::IntelArcBattlemage),   // BMG Pro
            (0xb080u16, GpuGen::IntelArcPantherLake),  // Panther Lake Xe3
            (0xfd80u16, GpuGen::IntelArcPantherLake),  // Wildcat Lake Xe3
            (0xd740u16, GpuGen::IntelArcNovaLake),     // Nova Lake-S
            (0xd750u16, GpuGen::IntelArcNovaLake),     // Nova Lake-P
            (0x674cu16, GpuGen::IntelArcCrescentIsland), // Crescent Island
        ];

        for (pci_id, expected_gen) in arc_samples {
            assert_eq!(classify_intel_pci_id(pci_id), expected_gen, "pci_id={pci_id:#x}");
            assert!(is_intel_arc_pci_id(pci_id));

            // With unified Arc->xe enabled, xe accepts even if require_force_probe=true (e.g. DG2/MTL)
            assert_eq!(
                decide_intel_xe_probe(pci_id, true, false, false, true, true),
                (expected_gen, ProbeDecision::AcceptTier1)
            );
            // And i915 cleanly yields every Arc GPU to xe unless forced
            assert_eq!(
                decide_intel_i915_probe(pci_id, false, true, true),
                (expected_gen, ProbeDecision::YieldToPreferred)
            );
            // Explicit i915.force_probe overrides yield
            assert_eq!(
                decide_intel_i915_probe(pci_id, true, true, true),
                (expected_gen, ProbeDecision::AcceptTier1)
            );
            // Explicit xe block overrides unified routing
            assert_eq!(
                decide_intel_xe_probe(pci_id, false, false, true, true, false),
                (expected_gen, ProbeDecision::RejectBlocked)
            );
        }

        // Win11-era Intel UHD/Iris iGPUs (Gen9.5/11/12, e.g. Alder Lake 0x4680) are Tier-1 on i915
        // and yield on xe when not forced.
        assert!(!is_intel_arc_pci_id(0x4680));
        assert!(is_intel_igpu_pci_id(0x4680));
        assert_eq!(
            decide_intel_i915_probe(0x4680, false, true, false),
            (GpuGen::IntelIgpuGen12AdlRpl, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_intel_i915_probe(0x4680, false, true, true),
            (GpuGen::IntelIgpuGen12AdlRpl, ProbeDecision::AcceptTier1)
        );
        assert_eq!(
            decide_intel_xe_probe(0x4680, true, false, false, true, true),
            (GpuGen::IntelIgpuGen12AdlRpl, ProbeDecision::YieldToPreferred)
        );
        for (pci_id, expected) in [
            (0x5916u16, GpuGen::IntelIgpuGen95Cfl),  // KBL-R UHD 620
            (0x3e92u16, GpuGen::IntelIgpuGen95Cfl),  // CFL UHD 630
            (0x9bc8u16, GpuGen::IntelIgpuGen95Cfl),  // CML UHD 630
            (0x8a52u16, GpuGen::IntelIgpuGen11Icl),  // ICL Iris Plus
            (0x9a49u16, GpuGen::IntelIgpuGen12Tgl),  // TGL Iris Xe
            (0xa780u16, GpuGen::IntelIgpuGen12AdlRpl), // RPL-S UHD 770
        ] {
            assert_eq!(classify_intel_pci_id(pci_id), expected);
            assert!(expected.is_intel_igpu());
            assert!(!expected.is_intel_arc());
            assert!(expected.is_tier1_target());
        }
        // True pre-Win11 legacy Intel iGPU (e.g. Skylake 0x1912) stays compat-only
        assert!(!is_intel_igpu_pci_id(0x1912));
        assert_eq!(
            decide_intel_i915_probe(0x1912, false, true, true),
            (GpuGen::IntelLegacyPreArc, ProbeDecision::RejectLegacy)
        );
    }

    #[test]
    fn intel_igpu_i915_xe_policies_and_uma_vram() {
        // i915 request priority boost respects user/display ceilings
        let (p_inter, boosted) = calc_intel_i915_priority(0, 0, 12, true);
        assert!(boosted && p_inter == 256);
        let (p_heavy, h_boost) = calc_intel_i915_priority(0, 39, 12, true);
        assert!(!h_boost && p_heavy == -256);
        // Non-normal explicit priority is never modified
        assert_eq!(calc_intel_i915_priority(500, 0, 12, true), (500, false));
        assert_eq!(calc_intel_i915_priority(0, 4, 12, false), (0, false));

        // Adaptive busywait
        assert_eq!(calc_intel_i915_busywait_ns(12_000, 4, 12, true), 24_000);
        assert_eq!(calc_intel_i915_busywait_ns(20_000, 4, 12, true), 24_000); // capped
        assert_eq!(calc_intel_i915_busywait_ns(12_000, 30, 12, true), 6_000);

        // Proactive waitboost for interactive threads even after batch started
        assert!(should_intel_i915_waitboost(4, 12, true, true));
        assert!(!should_intel_i915_waitboost(25, 12, true, true));
        assert!(should_intel_i915_waitboost(25, 12, false, true));

        // RPS thresholds & evaluation intervals
        assert_eq!(calc_intel_rps_thresholds(true, true), (75, 55));
        assert_eq!(calc_intel_rps_thresholds(false, true), (95, 85));
        assert_eq!(calc_intel_rps_ei_us(true, 0, true), (10_000, 32_000));
        assert_eq!(calc_intel_rps_ei_us(true, 1, true), (7_500, 32_000));
        assert_eq!(calc_intel_rps_ei_us(true, 2, true), (5_000, 32_000));

        // Shared-LLC ring frequency floor
        assert_eq!(calc_intel_llc_ring_freq(16, 12, 24, 3000, true), 18);
        assert_eq!(calc_intel_llc_ring_freq(24, 12, 24, 3000, true), 27); // capped at max_ia/50 = 60
        assert_eq!(calc_intel_llc_ring_freq(24, 12, 24, 1200, true), 24);

        // Xe integrated Arc queue policy & low-latency auto-hint
        assert!(should_intel_xe_low_latency(6, 12, true, true, true));
        assert!(!should_intel_xe_low_latency(20, 12, true, true, true));
        assert!(!should_intel_xe_low_latency(6, 12, true, false, true));
        assert_eq!(
            calc_intel_xe_queue_policy(true, false, true, 5_000, 640_000, true),
            (1_000, 50_000)
        );
        assert_eq!(
            calc_intel_xe_queue_policy(true, true, false, 5_000, 640_000, true),
            (5_000, 250_000)
        );

        // UMA iGPU BO eviction thresholds (32 MiB bulk / 128 MiB interactive max)
        assert_eq!(
            calc_vram_bo_priority_ex(false, false, true, 40 * 1024 * 1024, 25, true, 12, true),
            (0, GpuVramClass::BulkDemoted)
        );
        assert_eq!(
            calc_vram_bo_priority_ex(false, false, true, 40 * 1024 * 1024, 25, true, 12, false),
            (1, GpuVramClass::Normal)
        );
        assert_eq!(
            calc_vram_bo_priority_ex(false, false, true, 160 * 1024 * 1024, 4, true, 12, true),
            (1, GpuVramClass::Normal)
        );
    }

    #[test]
    fn bore_gpu_fair_scheduler_boost_and_dampening() {
        let cfg = GpuSchedConfig::default_config();

        // Continuous Lipschitz Q8 scaling for interactive vs heavy clients
        let (shift_i, scale_i, class_i) =
            calc_gpu_vruntime_scale_q8(DRM_SCHED_PRIO_NORMAL, 1_500, 8_000, 2, &cfg);
        assert_eq!(shift_i, 4);
        assert_eq!(class_i, GpuSchedClass::InteractiveBoost);
        assert!(scale_i < 160);

        let (shift_h, scale_h, class_h) =
            calc_gpu_vruntime_scale_q8(DRM_SCHED_PRIO_NORMAL, 25_000, 8_000, 24, &cfg);
        assert_eq!(shift_h, 4);
        assert_eq!(class_h, GpuSchedClass::HeavyDampened);
        assert!(scale_h > 400);

        // Monotonicity & Lipschitz continuity across duration sweep (no cliff jumps)
        let mut prev_s = 0u32;
        for avg in (0u64..=20_000).step_by(500) {
            let (_, s, _) = calc_gpu_vruntime_scale_q8(DRM_SCHED_PRIO_NORMAL, avg, 0, 12, &cfg);
            assert!(s >= prev_s, "non-monotonic at avg={avg}: {s} < {prev_s}");
            if prev_s != 0 {
                assert!(s - prev_s <= 20, "cliff jump at avg={avg}: {prev_s} -> {s}");
            }
            prev_s = s;
        }

        // KERNEL priority always uses base shift 1 and neutral 1.0x (256) multiplier
        assert_eq!(
            calc_gpu_vruntime_scale_q8(DRM_SCHED_PRIO_KERNEL, 50_000, 1_000, 39, &cfg),
            (1, 256, GpuSchedClass::Normal)
        );

        // When disabled, returns exact Linux 7.4 vanilla shifts & 1.0x multiplier
        let disabled = GpuSchedConfig { enabled: false, ..cfg };
        assert_eq!(
            calc_gpu_vruntime_scale_q8(DRM_SCHED_PRIO_NORMAL, 1_000, 8_000, 0, &disabled),
            (4, 256, GpuSchedClass::Normal)
        );

        // Save vruntime matches Linux 7.4 relative subtraction
        assert_eq!(gpu_sched_save_vruntime(10_000, 4_000), 6_000);
        assert_eq!(gpu_sched_save_vruntime(3_000, 4_000), 0);
        assert_eq!(gpu_sched_save_vruntime(10_000, 0), 0);

        // Restore vruntime: equal-priority interactive client beats heavy client at min_vruntime
        let (v_inter, _) = gpu_sched_restore_vruntime(
            0, 1_000_000, DRM_SCHED_PRIO_NORMAL, DRM_SCHED_PRIO_NORMAL, 1_500, 8_000, 2, &cfg,
        );
        let (v_heavy, _) = gpu_sched_restore_vruntime(
            0, 1_000_000, DRM_SCHED_PRIO_NORMAL, DRM_SCHED_PRIO_NORMAL, 25_000, 8_000, 24, &cfg,
        );
        assert!(v_inter < 1_000_000);
        assert!(v_heavy > 1_000_000);

        // Priority inversion protection: LOW joining queue with HIGH at head goes behind
        let (v_low, _) = gpu_sched_restore_vruntime(
            0, 1_000_000, DRM_SCHED_PRIO_LOW, DRM_SCHED_PRIO_HIGH, 2_000, 2_000, 0, &cfg,
        );
        assert!(v_low > 1_000_000);

        // Higher priority (HIGH) joining queue with NORMAL at head preempts ahead
        let (v_high, _) = gpu_sched_restore_vruntime(
            0, 1_000_000, DRM_SCHED_PRIO_HIGH, DRM_SCHED_PRIO_NORMAL, 2_000, 2_000, 0, &cfg,
        );
        assert!(v_high < 1_000_000);

        // Update vruntime: interactive task accrues strictly less vruntime than heavy task
        let (u_inter, _) = gpu_sched_update_vruntime(
            1_000_000, 500_000, DRM_SCHED_PRIO_NORMAL, 1_500, 8_000, 2, &cfg,
        );
        let (u_heavy, _) = gpu_sched_update_vruntime(
            1_000_000, 500_000, DRM_SCHED_PRIO_NORMAL, 25_000, 8_000, 24, &cfg,
        );
        assert_eq!(
            u_inter,
            1_000_000 + (((500_000i64 * scale_i as i64) << 4) >> 8)
        );
        assert_eq!(
            u_heavy,
            1_000_000 + (((500_000i64 * scale_h as i64) << 4) >> 8)
        );
        assert!(u_inter < u_heavy);

        // Non-positive delta & extreme overflow do not panic
        assert_eq!(
            gpu_sched_update_vruntime(500, -100, DRM_SCHED_PRIO_NORMAL, 1_000, 1_000, 0, &cfg).0,
            500
        );
        assert_eq!(
            gpu_sched_update_vruntime(i64::MAX - 10, i64::MAX, DRM_SCHED_PRIO_LOW, 50_000, 1_000, 30, &cfg).0,
            i64::MAX
        );
    }

    #[test]
    fn gpu_registry_upsert_dedup_and_bounds() {
        let mut reg = GpuRegistry::new();
        assert!(reg.is_empty());

        let rec_amd = GpuDeviceRecord {
            occupied: true,
            pci_bdf: 0x0300,
            pci_vendor: PCI_VENDOR_AMD,
            pci_device: 0x744c,
            vendor: GpuVendor::Amd,
            generation: GpuGen::AmdRdna3Navi31,
            backend: GpuBackend::Amdgpu,
            decision: ProbeDecision::AcceptTier1,
            hw_id: amd_ip_version(11, 0, 0),
        };
        assert_eq!(reg.upsert(rec_amd), Some(0));
        assert_eq!(reg.len(), 1);

        // Re-probing same PCI BDF updates in-place instead of duplicating
        let mut updated = rec_amd;
        updated.generation = GpuGen::AmdRdna3Navi32;
        assert_eq!(reg.upsert(updated), Some(0));
        assert_eq!(reg.len(), 1);
        assert_eq!(reg.get(0).unwrap().generation, GpuGen::AmdRdna3Navi32);

        // Fill remaining slots cleanly up to MAX_TRACKED_GPUS
        for i in 1..MAX_TRACKED_GPUS {
            let r = GpuDeviceRecord {
                pci_bdf: (i as u16) << 8,
                pci_vendor: PCI_VENDOR_INTEL,
                pci_device: 0xe20b,
                vendor: GpuVendor::Intel,
                generation: GpuGen::IntelArcBattlemage,
                backend: GpuBackend::Xe,
                decision: ProbeDecision::AcceptTier1,
                hw_id: 0xe20b,
                ..GpuDeviceRecord::empty()
            };
            assert_eq!(reg.upsert(r), Some(i));
        }
        assert_eq!(reg.len(), MAX_TRACKED_GPUS);
        // Slot 17 safely returns None instead of panicking
        let overflow = GpuDeviceRecord {
            pci_bdf: 0xffff,
            pci_vendor: PCI_VENDOR_NVIDIA,
            pci_device: 0x2684,
            ..GpuDeviceRecord::empty()
        };
        assert_eq!(reg.upsert(overflow), None);
    }

    #[test]
    fn vram_eviction_priority_policy() {
        // Kernel BO always stays protected at 2
        assert_eq!(
            calc_vram_bo_priority(true, false, true, 512 * 1024 * 1024, 39, true, 12),
            (2, GpuVramClass::Normal)
        );
        // Discardable BO always demoted to 0
        assert_eq!(
            calc_vram_bo_priority(false, true, true, 4096, 0, true, 12),
            (0, GpuVramClass::BulkDemoted)
        );
        // Interactive compositor/game texture gets boosted to 2
        assert_eq!(
            calc_vram_bo_priority(false, false, true, 16 * 1024 * 1024, 4, true, 12),
            (2, GpuVramClass::InteractiveProtected)
        );
        // Heavy bulk LLM allocation (>= 64 MiB, high BORE score) spills first (0)
        assert_eq!(
            calc_vram_bo_priority(false, false, true, 128 * 1024 * 1024, 25, true, 12),
            (0, GpuVramClass::BulkDemoted)
        );
        // Mid-burst or disabled falls back to vanilla 1
        assert_eq!(
            calc_vram_bo_priority(false, false, true, 16 * 1024 * 1024, 15, true, 12),
            (1, GpuVramClass::Normal)
        );
        assert_eq!(
            calc_vram_bo_priority(false, false, true, 16 * 1024 * 1024, 0, false, 12),
            (1, GpuVramClass::Normal)
        );
    }
}

#[cfg(test)]
mod suite_tests {
    use super::*;

    #[test]
    fn bore_cache_locality_bias() {
        assert!(should_prefer_prev_llc(0, false, true, 12));
        assert!(should_prefer_prev_llc(12, false, true, 12));
        assert!(!should_prefer_prev_llc(13, false, true, 12));
        assert!(should_prefer_prev_llc(30, true, true, 12));
        assert!(!should_prefer_prev_llc(0, true, false, 12));
    }

    #[test]
    fn ntsync_state_machine_and_lock_ordering() {
        use ntsync::*;

        let mut sem = NtsyncObjState::Semaphore { count: 1, max: 2 };
        assert!(sem.is_signaled(1));
        assert_eq!(sem.try_acquire(1), Some(false));
        assert!(!sem.is_signaled(1));
        assert_eq!(sem.try_acquire(1), None);
        assert_eq!(sem.sem_release(2), Ok(0));
        assert_eq!(sem.sem_release(1), Err(NTSYNC_EOVERFLOW));
        assert_eq!(sem.sem_release(u32::MAX), Err(NTSYNC_EOVERFLOW));

        let mut mtx = NtsyncObjState::Mutex {
            count: 0,
            owner: 0,
            ownerdead: false,
        };
        assert_eq!(mtx.try_acquire(10), Some(false));
        assert_eq!(mtx.try_acquire(10), Some(false)); // recursive
        assert!(!mtx.is_signaled(20));
        assert_eq!(mtx.mutex_unlock(20), Err(NTSYNC_EPERM));
        assert_eq!(mtx.mutex_kill(10), Ok(()));
        assert_eq!(mtx.try_acquire(20), Some(true)); // reports ownerdead once
        assert_eq!(mtx.try_acquire(20), Some(false));
        assert_eq!(mtx.mutex_unlock(20), Ok(2));
        assert_eq!(mtx.mutex_unlock(20), Ok(1));

        let mut ev = NtsyncObjState::Event {
            manual: false,
            signaled: false,
        };
        assert_eq!(ev.event_set(false), 0);
        assert_eq!(ev.try_acquire(1), Some(false));
        assert!(!ev.is_signaled(1));
        assert_eq!(ev.event_set(true), 0);
        assert!(!ev.is_signaled(1)); // pulse clears immediately

        let mut addrs = [40usize, 10, 30, 20];
        assert!(sort_unique_addrs(&mut addrs));
        assert_eq!(addrs, [10, 20, 30, 40]);

        let mut dup = [30usize, 10, 30];
        assert!(!sort_unique_addrs(&mut dup));
        let mut adj_dup = [10usize, 20, 20];
        assert!(!sort_unique_addrs(&mut adj_dup));

        // v4 Ski-Rental 2-competitive adaptive spin budget
        assert_eq!(calc_adaptive_spin_ns(0, 4, 12, true), 4_000);
        assert_eq!(calc_adaptive_spin_ns(3_000, 4, 12, true), 4_000);
        assert_eq!(calc_adaptive_spin_ns(8_000, 4, 12, true), 8_000);
        assert_eq!(calc_adaptive_spin_ns(12_000, 4, 12, true), 2_000);
        assert_eq!(calc_adaptive_spin_ns(20_000, 4, 12, true), 0);
        assert_eq!(calc_adaptive_spin_ns(0, 4, 12, false), 0);
        assert_eq!(calc_adaptive_spin_ns(0, 25, 12, true), 0);
        assert_eq!(update_wait_ewma_ns(0, 4_000), 4_000);
        assert_eq!(update_wait_ewma_ns(4_000, 8_000), 5_000);
        assert_eq!(update_wait_ewma_ns(0, 99_000_000), NTSYNC_WAIT_EWMA_CLAMP_NS);
    }

    #[test]
    fn zram_same_page_entropy_and_tier_selection() {
        use zram::*;

        let zeros = [0u64; PAGE_U64_WORDS];
        assert_eq!(page_same_filled_u64(&zeros), Some(0));

        let pattern = [0xdead_beef_cafe_babeu64; PAGE_U64_WORDS];
        assert_eq!(page_same_filled_u64(&pattern), Some(0xdead_beef_cafe_babeu64));

        let mut head_diff = zeros;
        head_diff[3] = 1;
        assert_eq!(page_same_filled_u64(&head_diff), None);

        let mut tail_diff = zeros;
        tail_diff[511] = 1;
        assert_eq!(page_same_filled_u64(&tail_diff), None);

        let compressible = [b'A'; PAGE_BYTES];
        assert!(!probe_incompressible(&compressible));

        // Structured linear ramps have high raw byte diversity but constant 1st-order delta -> NOT bypassed!
        let mut ramp = [0u8; PAGE_BYTES];
        for (i, b) in ramp.iter_mut().enumerate() {
            *b = i as u8;
        }
        assert!(!probe_incompressible(&ramp));

        let mut ramp7 = [0u8; PAGE_BYTES];
        for (i, b) in ramp7.iter_mut().enumerate() {
            *b = i.wrapping_mul(7) as u8;
        }
        assert!(!probe_incompressible(&ramp7));

        // 64-bit pointer array (structured high-order bytes) -> NOT bypassed!
        let mut ptrs = [0u8; PAGE_BYTES];
        for w in 0..PAGE_U64_WORDS {
            let p = (0x0000_7f8a_1200_0000u64 + (w as u64) * 64).to_le_bytes();
            ptrs[w * 8..w * 8 + 8].copy_from_slice(&p);
        }
        assert!(!probe_incompressible(&ptrs));

        // 32-byte random struct repeated 128 times -> NOT bypassed!
        let mut seed32 = 0xfeed_face_cafe_babeu64;
        let mut pat32 = [0u8; 32];
        for b in &mut pat32 {
            seed32 ^= seed32 << 13;
            seed32 ^= seed32 >> 7;
            seed32 ^= seed32 << 17;
            *b = seed32 as u8;
        }
        let mut rep32 = [0u8; PAGE_BYTES];
        for chunk in rep32.chunks_exact_mut(32) {
            chunk.copy_from_slice(&pat32);
        }
        assert!(!probe_incompressible(&rep32));

        // 256-byte random block repeated 16 times -> NOT bypassed!
        let mut seed256 = 0x9e37_79b9_7f4a_7c15u64;
        let mut pat256 = [0u8; 256];
        for b in &mut pat256 {
            seed256 ^= seed256 << 13;
            seed256 ^= seed256 >> 7;
            seed256 ^= seed256 << 17;
            *b = seed256 as u8;
        }
        let mut rep256 = [0u8; PAGE_BYTES];
        for chunk in rep256.chunks_exact_mut(256) {
            chunk.copy_from_slice(&pat256);
        }
        assert!(!probe_incompressible(&rep256));

        // Deterministic xorshift64 high-entropy pages across 4 distinct seeds -> bypassed!
        let seeds = [
            0x1234_5678_9abc_def0u64,
            0x0f1e_2d3c_4b5a_6978u64,
            0xdead_beef_0123_4567u64,
            0xcafe_babe_89ab_cdefu64,
        ];
        for &init_seed in &seeds {
            let mut prng = [0u8; PAGE_BYTES];
            let mut x = init_seed;
            for b in &mut prng {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x as u8;
            }
            assert!(probe_incompressible(&prng), "missed high-entropy seed {init_seed:#x}");
        }

        // Ascending tier selection (#0 = fast LZ4, #1 = dense ZSTD)
        assert_eq!(
            select_zram_tier(true, true, 12, true, 0, 1, 0, false),
            ZramTierDecision::BypassIncompressible
        );
        assert_eq!(
            select_zram_tier(true, true, 12, false, 0, 1, 5, false),
            ZramTierDecision::Fast(0)
        );
        assert_eq!(
            select_zram_tier(true, true, 12, false, 0, 1, 25, false),
            ZramTierDecision::Dense(1)
        );
        assert_eq!(
            select_zram_tier(true, true, 12, false, 0, 1, 0, true),
            ZramTierDecision::Dense(1)
        );
    }

    #[test]
    fn power_idle_clamp_and_pstate_floor() {
        use power::*;

        assert!(is_interactive_window_active(5_000_000, 2_000_000, 0, 4_000, 8_000));
        assert!(is_interactive_window_active(10_000_000, 0, 4_000_000, 4_000, 8_000));
        assert!(!is_interactive_window_active(20_000_000, 1_000_000, 2_000_000, 4_000, 8_000));

        assert_eq!(calc_effective_cstate_latency_ns(200_000, true, true, 20), (20_000, true));
        assert_eq!(calc_effective_cstate_latency_ns(10_000, true, true, 20), (10_000, false));
        assert_eq!(calc_effective_cstate_latency_ns(200_000, false, true, 20), (200_000, false));

        assert_eq!(
            calc_pstate_interactive_perf(10, 20, 200, 10, 160, true, true, 25),
            (40, 40, true)
        );
        assert_eq!(
            calc_pstate_interactive_perf(50, 80, 200, 10, 160, true, true, 25),
            (50, 80, false)
        );
        assert_eq!(
            calc_pstate_interactive_perf(10, 20, 30, 10, 160, true, true, 25),
            (30, 30, true)
        );

        // Multi-stage exponential EDP decay tiers
        assert_eq!(calc_interactive_decay_tier(3_000_000, 1_000_000, 0, 4_000, 8_000), 3);
        assert_eq!(calc_interactive_decay_tier(7_000_000, 1_000_000, 0, 4_000, 8_000), 2);
        assert_eq!(calc_interactive_decay_tier(15_000_000, 1_000_000, 0, 4_000, 8_000), 1);
        assert_eq!(calc_interactive_decay_tier(30_000_000, 1_000_000, 0, 4_000, 8_000), 0);

        assert_eq!(calc_effective_cstate_latency_tiered_ns(200_000, true, 3, 20), (20_000, true));
        assert_eq!(calc_effective_cstate_latency_tiered_ns(200_000, true, 2, 20), (40_000, true));
        assert_eq!(calc_effective_cstate_latency_tiered_ns(200_000, true, 1, 20), (80_000, true));
        assert_eq!(calc_effective_cstate_latency_tiered_ns(200_000, true, 0, 20), (200_000, false));

        // Intel HWP Pareto TDP balancing when iGPU is active
        assert_eq!(
            calc_intel_pstate_perf(10, 15, 60, 8, 40, 60, true, 3, 0, true, 50),
            (30, 30, false)
        );
        assert_eq!(
            calc_intel_pstate_perf(10, 15, 60, 8, 40, 60, true, 3, 3, true, 50),
            (15, 15, true)
        );
        // Capped by guaranteed_pstate when iGPU active
        assert_eq!(
            calc_intel_pstate_perf(10, 15, 60, 8, 20, 60, true, 3, 3, true, 100),
            (20, 20, true)
        );
        assert!(should_intel_hwp_dynamic_boost(true, 3, 0, true));
        assert!(!should_intel_hwp_dynamic_boost(true, 3, 2, true));
        assert!(should_intel_hwp_dynamic_boost(true, 3, 2, false));

        // v4 probabilistic break-even C-state selection + tickless NO_HZ_IDLE fix
        // Model actual Ryzen desktop states: POLL(0,0), C1(1us,2us), C2(18us,36us)
        let ryzen_states = [
            CStateDesc { exit_latency_ns: 0, target_residency_ns: 0, flags: CSTATE_FLAG_POLLING },
            CStateDesc { exit_latency_ns: 1_000, target_residency_ns: 2_000, flags: 0 },
            CStateDesc { exit_latency_ns: 18_000, target_residency_ns: 36_000, flags: 0 },
        ];
        // Long idle sleep (5 ms, tier 0) MUST select C2 and stop the periodic tick!
        assert_eq!(
            select_cstate_edp(&ryzen_states, 200_000, true, 0, 20, 5_000_000, 500_000, 1_000_000, false, 4_000_000, 10),
            (2, true, false)
        );
        // Short sleep (10 us) picks C1 (below C2's 36 us break-even) and keeps tick
        assert_eq!(
            select_cstate_edp(&ryzen_states, 200_000, true, 0, 20, 10_000, 10_000, 1_000_000, false, 10_000, 200),
            (1, false, false)
        );
        // Hottest interactive window (tier 3) keeps tick while clamping exit latency to 20 us
        assert_eq!(
            select_cstate_edp(&ryzen_states, 200_000, true, 3, 20, 5_000_000, 500_000, 1_000_000, false, 0, 0),
            (2, false, true)
        );
        // Cooling tier 2 with long sleep & low short-interrupt ratio stops tick
        assert_eq!(
            select_cstate_edp(&ryzen_states, 200_000, true, 2, 20, 5_000_000, 500_000, 1_000_000, false, 4_000_000, 20),
            (2, true, true)
        );
        // Sub-tick delta fallback prevents entering C2 when tick is kept and delta_tick < 36 us
        assert_eq!(
            select_cstate_edp(&ryzen_states, 200_000, true, 3, 20, 2_000_000, 20_000, 1_000_000, false, 0, 0),
            (1, false, true)
        );

        // Idle EWMA reflection
        let (e1, s1) = update_idle_ewma(0, 2_000_000, 0, false);
        assert_eq!((e1, s1), (2_000_000, 0));
        let (e2, s2) = update_idle_ewma(e1, 200_000, s1, true);
        assert_eq!(e2, 1_550_000);
        assert!(s2 > 50);

        // v4 convex-power tiered amd-pstate boost decay
        assert_eq!(calc_pstate_interactive_perf_tiered(10, 20, 200, 10, 160, true, 3, 25), (40, 40, true));
        assert_eq!(calc_pstate_interactive_perf_tiered(10, 20, 200, 10, 160, true, 2, 25), (24, 24, true));
        assert_eq!(calc_pstate_interactive_perf_tiered(10, 20, 200, 10, 160, true, 1, 25), (10, 20, false));
        assert_eq!(calc_pstate_interactive_perf_tiered(10, 20, 200, 10, 160, true, 0, 25), (10, 20, false));
    }

    #[test]
    fn bore_io_domains_lzcnt_and_dispatch() {
        use io::*;

        assert_eq!(classify_io_domain(IO_OP_READ, true, 4, 12), DOMAIN_INTERACTIVE_READ);
        assert_eq!(classify_io_domain(IO_OP_READ, true, 20, 12), DOMAIN_NORMAL_READ);
        assert_eq!(classify_io_domain(IO_OP_READ, false, 0, 12), DOMAIN_NORMAL_READ);
        assert_eq!(classify_io_domain(IO_OP_WRITE, true, 0, 12), DOMAIN_SYNC_WRITE);
        assert_eq!(classify_io_domain(IO_OP_WRITE, false, 0, 12), DOMAIN_ASYNC_WRITE);
        assert_eq!(classify_io_domain(IO_OP_DISCARD_OR_OTHER, false, 0, 12), DOMAIN_DISCARD_OTHER);

        assert_eq!(latency_bucket_lzcnt(100_000, 1_000_000), 0);
        assert_eq!(latency_bucket_lzcnt(400_000, 1_000_000), 1);
        assert_eq!(latency_bucket_lzcnt(700_000, 1_000_000), 2);
        assert_eq!(latency_bucket_lzcnt(1_000_000, 1_000_000), 3);
        assert_eq!(latency_bucket_lzcnt(1_500_000, 1_000_000), 4);
        assert_eq!(latency_bucket_lzcnt(3_000_000, 1_000_000), 5);
        assert_eq!(latency_bucket_lzcnt(6_000_000, 1_000_000), 6);
        assert_eq!(latency_bucket_lzcnt(10_000_000, 1_000_000), 7);
        assert_eq!(latency_bucket_lzcnt(u64::MAX, 1_000_000), 7);

        let mut hist = [0u32; BORE_IO_LATENCY_BUCKETS];
        hist[1] = 98;
        hist[5] = 2;
        assert_eq!(calc_p99_bucket(&hist), Some(5));

        assert_eq!(calc_adjusted_depth(DOMAIN_ASYNC_WRITE, 64, 2, true), 32);
        assert_eq!(calc_adjusted_depth(DOMAIN_NORMAL_READ, 4, 2, true), 3);
        assert_eq!(calc_adjusted_depth(DOMAIN_NORMAL_READ, 1, 2, true), 2); // floor
        // Derivative damping: rising into bucket 3 holds depth flat
        assert_eq!(calc_adjusted_depth_pd(DOMAIN_ASYNC_WRITE, 32, 3, 2, false), 32);
        // Proportional overshoot backoff: bucket 4 -> -1/8, bucket 5 -> -1/4, bucket 6 -> -1/2
        assert_eq!(calc_adjusted_depth_pd(DOMAIN_ASYNC_WRITE, 32, 4, 3, false), 28);
        assert_eq!(calc_adjusted_depth_pd(DOMAIN_ASYNC_WRITE, 32, 5, 4, false), 24);
        assert_eq!(calc_adjusted_depth_pd(DOMAIN_ASYNC_WRITE, 32, 6, 5, false), 16);

        // InteractiveRead preempts after NormalRead finishes batch
        assert_eq!(
            pick_dispatch_domain(DOMAIN_NORMAL_READ, 8, (1 << 0) | (1 << 1)),
            Some((DOMAIN_INTERACTIVE_READ, true))
        );
        // After InteractiveRead finishes batch, another pending domain runs (no starvation)
        assert_eq!(
            pick_dispatch_domain(DOMAIN_INTERACTIVE_READ, 16, (1 << 0) | (1 << 3)),
            Some((DOMAIN_ASYNC_WRITE, true))
        );
        assert_eq!(pick_dispatch_domain(0, 0, 0), None);
    }

    #[test]
    fn net_bore_fq_packet_classification() {
        use net::*;
        let cfg = NetClassifierConfig::default_config();

        // DSCP EF / CS6 -> band 0; CS1 / LE -> band 2
        assert_eq!(classify_fq_band(1, 1400, false, true, 46, 30, true, &cfg), 0);
        assert_eq!(classify_fq_band(1, 200, true, false, 8, 0, true, &cfg), 2);
        // Respect non-default SO_PRIORITY
        assert_eq!(classify_fq_band(0, 1400, false, true, 0, 30, true, &cfg), 0);
        assert_eq!(classify_fq_band(2, 100, true, false, 0, 0, true, &cfg), 2);
        // Pure TCP ACK -> band 0 even in softirq
        assert_eq!(classify_fq_band(1, 66, false, true, 0, 30, false, &cfg), 0);
        // Interactive game UDP packet -> band 0
        assert_eq!(classify_fq_band(1, 1100, true, false, 0, 4, true, &cfg), 0);
        // Heavy-burst large MTU segment -> band 2
        assert_eq!(classify_fq_band(1, 1460, false, true, 0, 28, true, &cfg), 2);
        // Disabled returns base band
        let off = NetClassifierConfig { enabled: false, ..cfg };
        assert_eq!(classify_fq_band(1, 66, false, true, 46, 0, true, &off), 1);

        // v4 flow-EWMA: bulk flow prevents small non-ACK tail packet from stealing band 0
        assert_eq!(classify_fq_band_flow(1, 300, 1400, false, true, 0, 4, true, &cfg), 1);
        // Pure TCP ACK stays in band 0 even inside a bulk flow
        assert_eq!(classify_fq_band_flow(1, 66, 1400, false, true, 0, 28, true, &cfg), 0);
        // Interactive small-average flow still promotes to band 0
        assert_eq!(classify_fq_band_flow(1, 300, 280, true, false, 0, 4, true, &cfg), 0);
        // Heavy large segment in bulk flow demotes to band 2
        assert_eq!(classify_fq_band_flow(1, 1460, 1400, false, true, 0, 28, true, &cfg), 2);
    }
}
