//! Host unit-test crate for the pure `no_std` Ringo BORE-RS scheduler core.

#![no_std]

include!("core.rs");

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
        assert_eq!(log2p1_u64_u32fp(3, 8), (2 << 8) | 0x80);
        assert_eq!(log2p1_u64_u32fp(4, 8), 3 << 8);
        assert_eq!(log2p1_u64_u32fp(u64::MAX, 8), (64 << 8) | 0xff);

        let mut prev = 0;
        for shift in 0..64u32 {
            let cur = log2p1_u64_u32fp(1u64 << shift, 8);
            assert!(cur >= prev);
            prev = cur;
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
        // Same priority preserves delta within tiny fixed-point rounding
        let same = rescale_slice(delta, 20, 20);
        assert!((delta as i64 - same as i64).abs() <= 1);
        // Lowering penalty (higher numeric prio -> lower numeric prio) shrinks vruntime slice
        let faster = rescale_slice(delta, 30, 20);
        assert!(faster < delta);
        // Raising penalty expands vruntime slice
        let slower = rescale_slice(delta, 20, 30);
        assert!(slower > delta);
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
