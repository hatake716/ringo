// SPDX-License-Identifier: GPL-2.0
/*
 * Host unit-test suite for all 7 pure C Ringo Kernel v4 cores
 * (BORE, Ringo GPU, NTSYNC, ZRAM, POWER, BORE-IO, NET).
 * Compiled & verified under both GCC and `gpucc`.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "../c/bore_core.h"
#include "../c/ringo_gpu_core.h"
#include "../c/ringo_ntsync_core.h"
#include "../c/ringo_zram_core.h"
#include "../c/ringo_power_core.h"
#include "../c/ringo_io_core.h"
#include "../c/ringo_net_core.h"

static int g_tests_run = 0;
static int g_tests_failed = 0;

#define ASSERT_TRUE(cond) do {                                                 \
	if (!(cond)) {                                                         \
		fprintf(stderr, "FAIL %s:%d: %s\n", __func__, __LINE__, #cond); \
		g_tests_failed++;                                              \
		return;                                                        \
	}                                                                      \
} while (0)

#define ASSERT_EQ_U64(a, b) do {                                               \
	u64 _va = (u64)(a);                                                    \
	u64 _vb = (u64)(b);                                                    \
	if (_va != _vb) {                                                      \
		fprintf(stderr, "FAIL %s:%d: %s (%llu) != %s (%llu)\n",         \
			__func__, __LINE__, #a, (unsigned long long)_va,       \
			#b, (unsigned long long)_vb);                          \
		g_tests_failed++;                                              \
		return;                                                        \
	}                                                                      \
} while (0)

#define ASSERT_EQ_S64(a, b) do {                                               \
	s64 _va = (s64)(a);                                                    \
	s64 _vb = (s64)(b);                                                    \
	if (_va != _vb) {                                                      \
		fprintf(stderr, "FAIL %s:%d: %s (%lld) != %s (%lld)\n",         \
			__func__, __LINE__, #a, (long long)_va,                \
			#b, (long long)_vb);                                   \
		g_tests_failed++;                                              \
		return;                                                        \
	}                                                                      \
} while (0)

#define RUN_TEST(fn) do {                                                      \
	int _before = g_tests_failed;                                          \
	g_tests_run++;                                                         \
	fn();                                                                  \
	if (g_tests_failed == _before)                                         \
		printf("  PASS %s\n", #fn);                                    \
} while (0)

/* ---- BORE tests (10) --------------------------------------------------- */

static void test_reciprocal_lut_matches_exact_division(void)
{
	u32 count;
	static const u32 samples[5] = { 0U, 1U, 255U, 1024U, MAX_BURST_PENALTY };

	ASSERT_EQ_U64(BORE_RECIPROCAL_LUT[0], 0U);
	for (count = 1U; count <= BURST_CACHE_SAMPLE_LIMIT; count++) {
		u32 s_idx;
		u32 total_rem;

		/* Verify LUT matches Rust formula `((0xffff_ffff_u64 + i) / i) as u32`. */
		ASSERT_EQ_U64(BORE_RECIPROCAL_LUT[count],
			      (u32)((0xffffffffULL + (u64)count) / (u64)count));

		for (s_idx = 0U; s_idx < 5U; s_idx++) {
			u32 sample = samples[s_idx];
			u32 total = sample * count;

			ASSERT_EQ_U64(bore_bc_average(count, total), sample);
		}
		total_rem = MAX_BURST_PENALTY * count + (count - 1U);
		ASSERT_EQ_U64(bore_bc_average(count, total_rem), total_rem / count);
	}
}

static void test_log2p1_edge_cases_and_monotonicity(void)
{
	u32 prev = 0U, prev_m = 0U;
	u32 shift, m;

	ASSERT_EQ_U64(bore_log2p1_u64_u32fp(0ULL, 8U), 0U);
	ASSERT_EQ_U64(bore_log2p1_u64_u32fp(1ULL, 8U), 1U << 8);
	ASSERT_EQ_U64(bore_log2p1_u64_u32fp(2ULL, 8U), 2U << 8);
	ASSERT_EQ_U64(bore_log2p1_u64_u32fp(3ULL, 8U), (2U << 8) | 150U);
	ASSERT_EQ_U64(bore_log2p1_u64_u32fp(4ULL, 8U), 3U << 8);
	ASSERT_EQ_U64(bore_log2p1_u64_u32fp(RINGO_U64_MAX, 8U), (64U << 8) | 0xffU);

	for (shift = 0U; shift < 64U; shift++) {
		u32 cur = bore_log2p1_u64_u32fp(1ULL << shift, 8U);

		ASSERT_TRUE(cur >= prev);
		prev = cur;
	}
	for (m = 0U; m < 256U; m++) {
		u64 v = (1ULL << 32) | (((u64)m) << 24);
		u32 cur = bore_log2p1_u64_u32fp(v, 8U);

		ASSERT_TRUE(cur >= prev_m);
		prev_m = cur;
	}
}

static void test_calc_burst_penalty_matches_golden_values(void)
{
	ASSERT_EQ_U64(bore_calc_burst_penalty(0ULL, 24U, 1536U), 0U);
	ASSERT_EQ_U64(bore_calc_burst_penalty(1ULL << 22, 24U, 1536U), 0U);
	ASSERT_EQ_U64(bore_calc_burst_penalty((1ULL << 23) - 1ULL, 24U, 1536U), 0U);
	ASSERT_EQ_U64(bore_calc_burst_penalty(1ULL << 23, 24U, 1536U), 0U);
	ASSERT_EQ_U64(bore_calc_burst_penalty(1ULL << 24, 24U, 1536U), 384U);
	ASSERT_EQ_U64(bore_calc_burst_penalty(1ULL << 25, 24U, 1536U), 768U);
	ASSERT_EQ_U64(bore_calc_burst_penalty(RINGO_U64_MAX, 24U, 1536U), MAX_BURST_PENALTY);
	ASSERT_EQ_U64(bore_calc_burst_penalty(1ULL << 60, 24U, 4095U), MAX_BURST_PENALTY);
}

static void test_weights_and_extended_priorities_match_linux_64bit(void)
{
	u64 w = 0ULL;
	u32 inv = 0U;
	u64 prev_w = RINGO_U64_MAX;
	s32 prio;

	bore_calc_load_weight(20, &w, &inv);
	ASSERT_EQ_U64(w, 1048576ULL);
	ASSERT_EQ_U64(inv, 4194304U);

	bore_calc_load_weight(0, &w, &inv);
	ASSERT_EQ_U64(w, 88761ULL << 10);
	ASSERT_EQ_U64(inv, 48388U);

	bore_calc_load_weight(39, &w, &inv);
	ASSERT_EQ_U64(w, 15360ULL);
	ASSERT_EQ_U64(inv, 286331153U);

	bore_calc_load_weight(40, &w, &inv);
	ASSERT_EQ_U64(w, 12288ULL);
	ASSERT_EQ_U64(inv, 357913941U);

	bore_calc_load_weight(46, &w, &inv);
	ASSERT_EQ_U64(w, 3221ULL);
	ASSERT_EQ_U64(inv, 1365428908U);

	bore_calc_load_weight(99, &w, &inv);
	ASSERT_EQ_U64(w, 3221ULL);
	ASSERT_EQ_U64(inv, 1365428908U);

	{
		u64 w0 = 0ULL;
		u32 inv0 = 0U;

		bore_calc_load_weight(-5, &w, &inv);
		bore_calc_load_weight(0, &w0, &inv0);
		ASSERT_EQ_U64(w, w0);
		ASSERT_EQ_U64(inv, inv0);
	}

	for (prio = 0; prio <= (s32)BORE_MAX_PRIO; prio++) {
		bore_calc_load_weight(prio, &w, &inv);
		ASSERT_TRUE(w < prev_w);
		ASSERT_TRUE(inv > 0U);
		prev_w = w;
	}
}

static void test_binary_smooth_asymmetric_behavior(void)
{
	ASSERT_EQ_U64(bore_binary_smooth(100U, 0U, 1U), 50U);
	ASSERT_EQ_U64(bore_binary_smooth(101U, 0U, 1U), 51U);
	ASSERT_EQ_U64(bore_binary_smooth(10U, 10U, 1U), 10U);
	ASSERT_EQ_U64(bore_binary_smooth(20U, 100U, 1U), 20U);
	ASSERT_EQ_U64(bore_binary_smooth(0U, 100U, 3U), 0U);
	ASSERT_EQ_U64(bore_binary_smooth(100U, 0U, 0U), 100U);
	ASSERT_EQ_U64(bore_binary_smooth(9U, 0U, 3U), 2U);
}

static void test_rescale_slice_round_trip_is_accurate(void)
{
	static const u8 prios[6] = { 0U, 10U, 20U, 30U, 39U, 46U };
	u64 delta = 2000000ULL;
	u64 faster, slower;
	u32 i, j;

	ASSERT_EQ_U64(bore_rescale_slice(delta, 20U, 20U), delta);
	faster = bore_rescale_slice(delta, 30U, 20U);
	ASSERT_TRUE(faster < delta);
	slower = bore_rescale_slice(delta, 20U, 30U);
	ASSERT_TRUE(slower > delta);

	for (i = 0U; i < 6U; i++) {
		for (j = 0U; j < 6U; j++) {
			u64 fwd = bore_rescale_slice(delta, prios[i], prios[j]);
			u64 back = bore_rescale_slice(fwd, prios[j], prios[i]);
			s64 diff = (s64)back - (s64)delta;

			if (diff < 0)
				diff = -diff;
			ASSERT_TRUE(diff <= 16000);
		}
	}
}

static void test_v3_bore_math_eoq_renewal_concave_credit_and_bc(void)
{
	u32 i;
	u64 min_sq = 96ULL * 96ULL;
	u64 max_sq = 384ULL * 384ULL;
	u64 span = max_sq - min_sq;
	u64 vs_inter, vs_heavy, c1, c2, c3, c_hog, bc_raw;

	ASSERT_EQ_U64(BORE_VSLICE_SCALE_Q8[0], 96U);
	ASSERT_EQ_U64(BORE_VSLICE_SCALE_Q8[BORE_NICE_WIDTH - 1U], 384U);
	for (i = 0U; i < BORE_NICE_WIDTH; i++) {
		u64 expected = bore_const_isqrt(min_sq + ((u64)i * span) / (BORE_NICE_WIDTH - 1U));

		ASSERT_EQ_U64(BORE_VSLICE_SCALE_Q8[i], expected);
		if (i > 0U)
			ASSERT_TRUE(BORE_VSLICE_SCALE_Q8[i] >= BORE_VSLICE_SCALE_Q8[i - 1U]);
	}

	ASSERT_EQ_U64(bore_calc_place_vslice_v3(10000ULL, true, true, false, true, 0U), 0ULL);
	vs_inter = bore_calc_place_vslice_v3(10000ULL, true, true, false, false, 0U);
	vs_heavy = bore_calc_place_vslice_v3(10000ULL, true, true, false, false, 39U);
	ASSERT_EQ_U64(vs_inter, 3750ULL);
	ASSERT_EQ_U64(vs_heavy, 15000ULL);
	ASSERT_TRUE(bore_calc_place_vslice_v3(10000ULL, true, true, true, false, 0U) < vs_inter);

	ASSERT_EQ_U64(bore_calc_duty_cycle_q8(0U, 0U), 0U);
	ASSERT_EQ_U64(bore_calc_duty_cycle_q8(100U, 100U), 128U);
	ASSERT_EQ_U64(bore_calc_duty_cycle_q8(900U, 100U), 230U);
	ASSERT_EQ_U64(bore_smooth_penalty_v3(0U, 1000U, 1U, 220U, 0U, true), 500U);
	ASSERT_EQ_U64(bore_smooth_penalty_v3(0U, 1000U, 1U, 100U, 0U, true), 0U);
	ASSERT_EQ_U64(bore_smooth_penalty_v3(100U, 0U, 1U, 20U, 0U, true), 25U);

	c1 = bore_calc_sleep_credit_concave_ns(2000000, 16000U, 0U, true);
	c2 = bore_calc_sleep_credit_concave_ns(4000000, 16000U, 0U, true);
	c3 = bore_calc_sleep_credit_concave_ns(6000000, 16000U, 0U, true);
	ASSERT_TRUE(c1 < c2 && c2 < c3);
	ASSERT_TRUE((c2 - c1) > (c3 - c2));
	c_hog = bore_calc_sleep_credit_concave_ns(4000000, 16000U, 200U, true);
	ASSERT_TRUE(c_hog < c2);
	ASSERT_EQ_U64(bore_calc_sleep_credit_concave_ns(4000000, 16000U, 200U, false), 4000000ULL);

	bc_raw = bore_bc_updated_value_v3(0U, 4U, 1600U, 2U, 1600U, 100000000ULL);
	ASSERT_EQ_U64(bore_bc_penalty(bc_raw), 500U);

	ASSERT_EQ_U64(bore_smooth_penalty_v3(100U, 0U, 1U, 128U, 300U, true), 25U);
	ASSERT_EQ_U64(bore_smooth_penalty_v3(600U, 0U, 1U, 150U, 32U, true), 600U);
	ASSERT_EQ_U64(bore_smooth_penalty_v3(0U, 1000U, 1U, 150U, 400U, true), 250U);
}

static void test_effective_prio_and_kthread_exemption(void)
{
	ASSERT_EQ_U64(bore_calc_updated_penalty(500U, 300U, false), 500U);
	ASSERT_EQ_U64(bore_calc_updated_penalty(200U, 300U, false), 300U);
	ASSERT_EQ_U64(bore_calc_updated_penalty(500U, 300U, true), 0U);

	ASSERT_EQ_U64(bore_calc_effective_prio(120, 100, (u16)(5U << 8), true), 25U);
	ASSERT_EQ_U64(bore_calc_effective_prio(120, 100, (u16)(5U << 8), false), 20U);
	ASSERT_EQ_U64(bore_calc_effective_prio(139, 100, (u16)(39U << 8), true), BORE_MAX_PRIO);
	ASSERT_EQ_U64(bore_calc_effective_prio(90, 100, 0U, true), 0U);
}

static void test_base_slice_and_sleep_credit(void)
{
	ASSERT_EQ_U64(bore_calc_base_slice_ns(2000000U, 1000U), 2000000U);
	ASSERT_EQ_U64(bore_calc_base_slice_ns(1500000U, 1000U), 2000000U);
	ASSERT_EQ_U64(bore_calc_base_slice_ns(2000000U, 250U), 4000000U);
	ASSERT_EQ_U64(bore_calc_base_slice_ns(0U, 1000U), 1000000U);

	ASSERT_EQ_U64(bore_calc_sleep_credit_ns(-10, 16000U), 0ULL);
	ASSERT_EQ_U64(bore_calc_sleep_credit_ns(0, 16000U), 0ULL);
	ASSERT_EQ_U64(bore_calc_sleep_credit_ns(5000000, 0U), 0ULL);
	ASSERT_EQ_U64(bore_calc_sleep_credit_ns(5000000, 16000U), 5000000ULL);
	ASSERT_EQ_U64(bore_calc_sleep_credit_ns(50000000, 16000U), 16000000ULL);
}

static void test_protect_slice_preempt_and_vslice_truth_tables(void)
{
	ASSERT_TRUE(bore_should_allow_protect_slice(false, false, false, true, true));
	ASSERT_TRUE(!bore_should_preempt_weight(false, true, true, 999ULL, 1ULL, true, true, false));
	ASSERT_EQ_U64(bore_calc_place_vslice(1000ULL, false, true, true), 1000ULL);

	ASSERT_TRUE(!bore_should_allow_protect_slice(true, true, true, true, true));
	ASSERT_EQ_U64(bore_calc_place_vslice(1000ULL, true, false, true), 0ULL);
	ASSERT_TRUE(bore_should_allow_protect_slice(true, true, false, false, true));
	ASSERT_TRUE(!bore_should_allow_protect_slice(true, false, false, true, false));

	ASSERT_TRUE(!bore_should_preempt_weight(true, true, true, 100ULL, 100ULL, true, true, true));
	ASSERT_TRUE(bore_should_preempt_weight(true, true, false, 100ULL, 100ULL, true, true, false));
	ASSERT_TRUE(!bore_should_preempt_weight(true, true, true, 100ULL, 100ULL, true, true, false));
	ASSERT_TRUE(bore_should_preempt_weight(true, true, false, 200ULL, 100ULL, true, true, true));
	ASSERT_TRUE(bore_should_preempt_weight(true, true, false, 200ULL, 100ULL, true, false, false));
	ASSERT_TRUE(!bore_should_preempt_weight(true, true, false, 200ULL, 100ULL, true, false, true));
	ASSERT_TRUE(!bore_should_preempt_weight(true, true, false, 200ULL, 100ULL, false, true, false));

	ASSERT_EQ_U64(bore_calc_place_vslice(1000ULL, true, true, false), 500ULL);
	ASSERT_EQ_U64(bore_calc_place_vslice(1000ULL, true, false, false), 1000ULL);
}

static void test_bore_bc_packing_and_expiry(void)
{
	u64 now = 100000000ULL;
	u64 raw = bore_bc_updated_value(500U, 2U, 1600U, now);
	u64 raw2 = bore_bc_updated_value(2000U, 2U, 1600U, now);
	bool inh = false, anc = false, cond = false, pref = false;

	ASSERT_EQ_U64(bore_bc_penalty(raw), 800U);
	ASSERT_EQ_U64(bore_bc_timestamp(raw), now & ~((1ULL << BORE_BC_TIMESTAMP_SHIFT) - 1ULL));
	ASSERT_TRUE(!bore_bc_is_expired(raw, now + 50000000ULL, 75000000U));
	ASSERT_TRUE(bore_bc_is_expired(raw, now + 76000000ULL, 75000000U));
	ASSERT_EQ_U64(bore_bc_penalty(raw2), 2000U);

	bore_compute_inherit_key_states(0U, &inh, &anc);
	ASSERT_TRUE(!inh && !anc);
	bore_compute_inherit_key_states(1U, &inh, &anc);
	ASSERT_TRUE(inh && !anc);
	bore_compute_inherit_key_states(2U, &inh, &anc);
	ASSERT_TRUE(inh && anc);

	bore_compute_protect_slice_key_states(0U, &cond, &pref);
	ASSERT_TRUE(!cond && !pref);
	bore_compute_protect_slice_key_states(1U, &cond, &pref);
	ASSERT_TRUE(cond && !pref);
	bore_compute_protect_slice_key_states(2U, &cond, &pref);
	ASSERT_TRUE(cond && pref);
	bore_compute_protect_slice_key_states(3U, &cond, &pref);
	ASSERT_TRUE(!cond && pref);
}

/* ---- GPU tests (8) ----------------------------------------------------- */

static void test_amd_rx7000_and_rdna4_classification_and_gating(void)
{
	u8 gen = 0U, dec = 0U;

	ASSERT_EQ_U64(decide_amd_pre_discovery(30U, false), PROBE_DECISION_ACCEPT_LEGACY_COMPAT);
	ASSERT_EQ_U64(decide_amd_pre_discovery(30U, true), PROBE_DECISION_REJECT_LEGACY);
	ASSERT_EQ_U64(decide_amd_pre_discovery(AMD_CHIP_IP_DISCOVERY, true), PROBE_DECISION_ACCEPT_TIER1);

	ASSERT_EQ_U64(gpu_amd_ip_version(11U, 0U, 3U), 0x0b000300U);
	ASSERT_EQ_U64(gpu_amd_ip_major(0x0b000300U), 11U);
	ASSERT_EQ_U64(gpu_amd_ip_minor(0x0b000300U), 0U);
	ASSERT_EQ_U64(gpu_amd_ip_rev(0x0b000300U), 3U);

	decide_amd_discovery(0x0b000300U, false, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_RDNA3_NAVI32 && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_amd_discovery(gpu_amd_ip_version(11U, 0U, 0U), false, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_RDNA3_NAVI31 && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_amd_discovery(gpu_amd_ip_version(11U, 0U, 2U), false, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_RDNA3_NAVI33 && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_amd_discovery(gpu_amd_ip_version(11U, 0U, 1U), true, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_RDNA3_APU && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_amd_discovery(gpu_amd_ip_version(11U, 5U, 0U), true, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_RDNA35_APU && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_amd_discovery(gpu_amd_ip_version(11U, 7U, 0U), true, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_RDNA35_APU && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_amd_discovery(gpu_amd_ip_version(12U, 0U, 0U), false, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_RDNA4_NAVI44 && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_amd_discovery(gpu_amd_ip_version(12U, 0U, 1U), false, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_RDNA4_NAVI48 && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_amd_discovery(gpu_amd_ip_version(13U, 0U, 0U), false, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_RDNA_FUTURE && dec == PROBE_DECISION_ACCEPT_TIER1);

	decide_amd_discovery(gpu_amd_ip_version(10U, 3U, 0U), false, false, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_LEGACY_RDNA12 && dec == PROBE_DECISION_ACCEPT_LEGACY_COMPAT);
	decide_amd_discovery(gpu_amd_ip_version(10U, 3U, 0U), false, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_LEGACY_RDNA12 && dec == PROBE_DECISION_REJECT_LEGACY);
	decide_amd_discovery(gpu_amd_ip_version(10U, 3U, 6U), true, false, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_LEGACY_RAPHAEL_IGPU && dec == PROBE_DECISION_ACCEPT_LEGACY_COMPAT);
	decide_amd_discovery(gpu_amd_ip_version(10U, 3U, 6U), true, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_LEGACY_RAPHAEL_IGPU && dec == PROBE_DECISION_REJECT_LEGACY);
	decide_amd_discovery(gpu_amd_ip_version(9U, 0U, 1U), false, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_AMD_LEGACY_GCN_VEGA && dec == PROBE_DECISION_REJECT_LEGACY);
}

static void test_nvidia_rtx3000_plus_classification_and_nova_arbiter(void)
{
	u8 gen = 0U, dec = 0U;

	ASSERT_EQ_U64(classify_nvidia_arch(0x16U), GPU_GEN_NVIDIA_LEGACY_TURING);
	ASSERT_EQ_U64(classify_nvidia_arch(0x160U), GPU_GEN_NVIDIA_LEGACY_TURING);
	ASSERT_EQ_U64(classify_nvidia_arch(0x162U), GPU_GEN_NVIDIA_LEGACY_TURING);
	ASSERT_TRUE(!is_nvidia_rtx3000_plus(0x16U));

	ASSERT_EQ_U64(classify_nvidia_arch(0x17U), GPU_GEN_NVIDIA_AMPERE);
	ASSERT_EQ_U64(classify_nvidia_arch(0x172U), GPU_GEN_NVIDIA_AMPERE);
	ASSERT_EQ_U64(classify_nvidia_arch(0x18U), GPU_GEN_NVIDIA_HOPPER);
	ASSERT_EQ_U64(classify_nvidia_arch(0x19U), GPU_GEN_NVIDIA_ADA);
	ASSERT_EQ_U64(classify_nvidia_arch(0x192U), GPU_GEN_NVIDIA_ADA);
	ASSERT_EQ_U64(classify_nvidia_arch(0x1aU), GPU_GEN_NVIDIA_BLACKWELL_GB10X);
	ASSERT_EQ_U64(classify_nvidia_arch(0x1bU), GPU_GEN_NVIDIA_BLACKWELL_GB20X);
	ASSERT_EQ_U64(classify_nvidia_arch(0x1b2U), GPU_GEN_NVIDIA_BLACKWELL_GB20X);
	ASSERT_EQ_U64(classify_nvidia_arch(0x1cU), GPU_GEN_NVIDIA_FUTURE);
	ASSERT_TRUE(is_nvidia_rtx3000_plus(0x170U));
	ASSERT_TRUE(is_nvidia_rtx3000_plus(0x190U));
	ASSERT_TRUE(is_nvidia_rtx3000_plus(0x1b0U));

	ASSERT_EQ_U64(decide_nvidia_nova_early_probe(NVIDIA_MODE_AUTO), PROBE_DECISION_YIELD_TO_PREFERRED);
	ASSERT_EQ_U64(decide_nvidia_nova_early_probe(NVIDIA_MODE_NOUVEAU), PROBE_DECISION_YIELD_TO_PREFERRED);
	ASSERT_EQ_U64(decide_nvidia_nova_early_probe(NVIDIA_MODE_PROPRIETARY), PROBE_DECISION_YIELD_TO_PREFERRED);
	ASSERT_EQ_U64(decide_nvidia_nova_early_probe(NVIDIA_MODE_NOVA), PROBE_DECISION_ACCEPT_TIER1);

	decide_nvidia_nova_chipset(0x172U, 0x17U, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_NVIDIA_AMPERE && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_nvidia_nova_chipset(0x1b2U, 0x1bU, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_NVIDIA_BLACKWELL_GB20X && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_nvidia_nova_chipset(0x162U, 0x16U, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_NVIDIA_LEGACY_TURING && dec == PROBE_DECISION_REJECT_LEGACY);
	decide_nvidia_nova_chipset(0x162U, 0x16U, false, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_NVIDIA_LEGACY_TURING && dec == PROBE_DECISION_ACCEPT_LEGACY_COMPAT);

	decide_nvidia_nouveau_probe(0x170U, NVIDIA_MODE_AUTO, false, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_NVIDIA_AMPERE && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_nvidia_nouveau_probe(0x190U, NVIDIA_MODE_NOVA, false, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_NVIDIA_ADA && dec == PROBE_DECISION_YIELD_TO_PREFERRED);
	decide_nvidia_nouveau_probe(0x1b0U, NVIDIA_MODE_PROPRIETARY, false, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_NVIDIA_BLACKWELL_GB20X && dec == PROBE_DECISION_YIELD_TO_PREFERRED);
	decide_nvidia_nouveau_probe(0x160U, NVIDIA_MODE_AUTO, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_NVIDIA_LEGACY_TURING && dec == PROBE_DECISION_REJECT_LEGACY);
}

static void test_intel_arc_full_lineup_unified_xe_routing(void)
{
	static const u16 arc_ids[14] = {
		0x56a0U, 0x56a5U, 0x5690U, 0x56c0U, 0x7d55U, 0x7d51U, 0x64a0U,
		0xe20bU, 0xe220U, 0xb080U, 0xfd80U, 0xd740U, 0xd750U, 0x674cU,
	};
	static const u8 arc_gens[14] = {
		GPU_GEN_INTEL_ARC_ALCHEMIST_DG2,
		GPU_GEN_INTEL_ARC_ALCHEMIST_DG2,
		GPU_GEN_INTEL_ARC_ALCHEMIST_DG2,
		GPU_GEN_INTEL_ARC_ALCHEMIST_ATSM,
		GPU_GEN_INTEL_ARC_METEOR_LAKE,
		GPU_GEN_INTEL_ARC_ARROW_LAKE,
		GPU_GEN_INTEL_ARC_LUNAR_LAKE,
		GPU_GEN_INTEL_ARC_BATTLEMAGE,
		GPU_GEN_INTEL_ARC_BATTLEMAGE,
		GPU_GEN_INTEL_ARC_PANTHER_LAKE,
		GPU_GEN_INTEL_ARC_PANTHER_LAKE,
		GPU_GEN_INTEL_ARC_NOVA_LAKE,
		GPU_GEN_INTEL_ARC_NOVA_LAKE,
		GPU_GEN_INTEL_ARC_CRESCENT_ISLAND,
	};
	static const u16 igpu_ids[6] = { 0x5916U, 0x3e92U, 0x9bc8U, 0x8a52U, 0x9a49U, 0xa780U };
	static const u8 igpu_gens[6] = {
		GPU_GEN_INTEL_IGPU_GEN95_CFL,
		GPU_GEN_INTEL_IGPU_GEN95_CFL,
		GPU_GEN_INTEL_IGPU_GEN95_CFL,
		GPU_GEN_INTEL_IGPU_GEN11_ICL,
		GPU_GEN_INTEL_IGPU_GEN12_TGL,
		GPU_GEN_INTEL_IGPU_GEN12_ADLRPL,
	};
	u32 i;
	u8 gen = 0U, dec = 0U;

	for (i = 0U; i < 14U; i++) {
		u16 pid = arc_ids[i];
		u8 exp_g = arc_gens[i];

		ASSERT_EQ_U64(classify_intel_pci_id(pid), exp_g);
		ASSERT_TRUE(is_intel_arc_pci_id(pid));

		decide_intel_xe_probe(pid, true, false, false, true, true, &gen, &dec);
		ASSERT_TRUE(gen == exp_g && dec == PROBE_DECISION_ACCEPT_TIER1);

		decide_intel_i915_probe(pid, false, true, true, &gen, &dec);
		ASSERT_TRUE(gen == exp_g && dec == PROBE_DECISION_YIELD_TO_PREFERRED);

		decide_intel_i915_probe(pid, true, true, true, &gen, &dec);
		ASSERT_TRUE(gen == exp_g && dec == PROBE_DECISION_ACCEPT_TIER1);

		decide_intel_xe_probe(pid, false, false, true, true, false, &gen, &dec);
		ASSERT_TRUE(gen == exp_g && dec == PROBE_DECISION_REJECT_BLOCKED);
	}

	ASSERT_TRUE(!is_intel_arc_pci_id(0x4680U));
	ASSERT_TRUE(is_intel_igpu_pci_id(0x4680U));
	decide_intel_i915_probe(0x4680U, false, true, false, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_INTEL_IGPU_GEN12_ADLRPL && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_intel_i915_probe(0x4680U, false, true, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_INTEL_IGPU_GEN12_ADLRPL && dec == PROBE_DECISION_ACCEPT_TIER1);
	decide_intel_xe_probe(0x4680U, true, false, false, true, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_INTEL_IGPU_GEN12_ADLRPL && dec == PROBE_DECISION_YIELD_TO_PREFERRED);

	for (i = 0U; i < 6U; i++) {
		u8 g = classify_intel_pci_id(igpu_ids[i]);

		ASSERT_EQ_U64(g, igpu_gens[i]);
		ASSERT_TRUE(gpu_gen_is_intel_igpu(g));
		ASSERT_TRUE(!gpu_gen_is_intel_arc(g));
		ASSERT_TRUE(gpu_gen_is_tier1_target(g));
	}

	ASSERT_TRUE(!is_intel_igpu_pci_id(0x1912U));
	decide_intel_i915_probe(0x1912U, false, true, true, &gen, &dec);
	ASSERT_TRUE(gen == GPU_GEN_INTEL_LEGACY_PRE_ARC && dec == PROBE_DECISION_REJECT_LEGACY);
}

static void test_intel_igpu_i915_xe_policies_and_uma_vram(void)
{
	bool boosted = false;
	s32 p;
	u8 up = 0U, down = 0U, cls = 0U;
	u32 ei_u = 0U, ei_d = 0U, ts = 0U, pt = 0U;

	p = calc_intel_i915_priority(0, 0U, 12U, true, &boosted);
	ASSERT_TRUE(boosted && p == 256);
	p = calc_intel_i915_priority(0, 39U, 12U, true, &boosted);
	ASSERT_TRUE(!boosted && p == -256);
	p = calc_intel_i915_priority(500, 0U, 12U, true, &boosted);
	ASSERT_TRUE(p == 500 && !boosted);
	p = calc_intel_i915_priority(0, 4U, 12U, false, &boosted);
	ASSERT_TRUE(p == 0 && !boosted);

	ASSERT_EQ_U64(calc_intel_i915_busywait_ns(12000ULL, 4U, 12U, true), 24000ULL);
	ASSERT_EQ_U64(calc_intel_i915_busywait_ns(20000ULL, 4U, 12U, true), 24000ULL);
	ASSERT_EQ_U64(calc_intel_i915_busywait_ns(12000ULL, 30U, 12U, true), 6000ULL);

	ASSERT_TRUE(should_intel_i915_waitboost(4U, 12U, true, true));
	ASSERT_TRUE(!should_intel_i915_waitboost(25U, 12U, true, true));
	ASSERT_TRUE(should_intel_i915_waitboost(25U, 12U, false, true));

	calc_intel_rps_thresholds(true, true, &up, &down);
	ASSERT_TRUE(up == 75U && down == 55U);
	calc_intel_rps_thresholds(false, true, &up, &down);
	ASSERT_TRUE(up == 95U && down == 85U);

	calc_intel_rps_ei_us(true, 0, true, &ei_u, &ei_d);
	ASSERT_TRUE(ei_u == 10000U && ei_d == 32000U);
	calc_intel_rps_ei_us(true, 1, true, &ei_u, &ei_d);
	ASSERT_TRUE(ei_u == 7500U && ei_d == 32000U);
	calc_intel_rps_ei_us(true, 2, true, &ei_u, &ei_d);
	ASSERT_TRUE(ei_u == 5000U && ei_d == 32000U);

	ASSERT_EQ_U64(calc_intel_llc_ring_freq(16U, 12U, 24U, 3000U, true), 18U);
	ASSERT_EQ_U64(calc_intel_llc_ring_freq(24U, 12U, 24U, 3000U, true), 27U);
	ASSERT_EQ_U64(calc_intel_llc_ring_freq(24U, 12U, 24U, 1200U, true), 24U);

	ASSERT_TRUE(should_intel_xe_low_latency(6U, 12U, true, true, true));
	ASSERT_TRUE(!should_intel_xe_low_latency(20U, 12U, true, true, true));
	ASSERT_TRUE(!should_intel_xe_low_latency(6U, 12U, true, false, true));

	calc_intel_xe_queue_policy(true, false, true, 5000U, 640000U, true, &ts, &pt);
	ASSERT_TRUE(ts == 1000U && pt == 50000U);
	calc_intel_xe_queue_policy(true, true, false, 5000U, 640000U, true, &ts, &pt);
	ASSERT_TRUE(ts == 5000U && pt == 250000U);

	ASSERT_EQ_U64(calc_vram_bo_priority_ex(false, false, true, 40ULL * 1024ULL * 1024ULL,
					       25U, true, 12U, true, &cls), 0U);
	ASSERT_EQ_U64(cls, GPU_VRAM_BULK_DEMOTED);
	ASSERT_EQ_U64(calc_vram_bo_priority_ex(false, false, true, 40ULL * 1024ULL * 1024ULL,
					       25U, true, 12U, false, &cls), 1U);
	ASSERT_EQ_U64(cls, GPU_VRAM_NORMAL);
	ASSERT_EQ_U64(calc_vram_bo_priority_ex(false, false, true, 160ULL * 1024ULL * 1024ULL,
					       4U, true, 12U, true, &cls), 1U);
	ASSERT_EQ_U64(cls, GPU_VRAM_NORMAL);
}

static void test_bore_gpu_fair_scheduler_boost_and_dampening(void)
{
	struct gpu_sched_config cfg = gpu_sched_default_config();
	struct gpu_sched_config disabled = cfg;
	u32 shift_i = 0U, scale_i = 0U, shift_h = 0U, scale_h = 0U;
	u32 shift_k = 0U, scale_k = 0U, shift_d = 0U, scale_d = 0U;
	u8 class_i = 0U, class_h = 0U, class_k = 0U, class_d = 0U;
	u32 prev_s = 0U;
	u64 avg;
	s64 v_inter, v_heavy, v_low, v_high, u_inter, u_heavy;

	calc_gpu_vruntime_scale_q8(DRM_SCHED_PRIO_NORMAL, 1500ULL, 8000ULL, 2U,
				   &cfg, &shift_i, &scale_i, &class_i);
	ASSERT_EQ_U64(shift_i, 4U);
	ASSERT_EQ_U64(class_i, GPU_SCHED_INTERACTIVE_BOOST);
	ASSERT_TRUE(scale_i < 160U);

	calc_gpu_vruntime_scale_q8(DRM_SCHED_PRIO_NORMAL, 25000ULL, 8000ULL, 24U,
				   &cfg, &shift_h, &scale_h, &class_h);
	ASSERT_EQ_U64(shift_h, 4U);
	ASSERT_EQ_U64(class_h, GPU_SCHED_HEAVY_DAMPENED);
	ASSERT_TRUE(scale_h > 400U);

	for (avg = 0ULL; avg <= 20000ULL; avg += 500ULL) {
		u32 sh = 0U, sc = 0U;
		u8 cl = 0U;

		calc_gpu_vruntime_scale_q8(DRM_SCHED_PRIO_NORMAL, avg, 0ULL, 12U,
					   &cfg, &sh, &sc, &cl);
		ASSERT_TRUE(sc >= prev_s);
		if (prev_s != 0U)
			ASSERT_TRUE((sc - prev_s) <= 20U);
		prev_s = sc;
	}

	calc_gpu_vruntime_scale_q8(DRM_SCHED_PRIO_KERNEL, 50000ULL, 1000ULL, 39U,
				   &cfg, &shift_k, &scale_k, &class_k);
	ASSERT_TRUE(shift_k == 1U && scale_k == 256U && class_k == GPU_SCHED_NORMAL);

	disabled.enabled = false;
	calc_gpu_vruntime_scale_q8(DRM_SCHED_PRIO_NORMAL, 1000ULL, 8000ULL, 0U,
				   &disabled, &shift_d, &scale_d, &class_d);
	ASSERT_TRUE(shift_d == 4U && scale_d == 256U && class_d == GPU_SCHED_NORMAL);

	ASSERT_EQ_S64(gpu_sched_save_vruntime(10000, 4000), 6000);
	ASSERT_EQ_S64(gpu_sched_save_vruntime(3000, 4000), 0);
	ASSERT_EQ_S64(gpu_sched_save_vruntime(10000, 0), 0);

	v_inter = gpu_sched_restore_vruntime(0, 1000000, DRM_SCHED_PRIO_NORMAL,
					     DRM_SCHED_PRIO_NORMAL, 1500ULL,
					     8000ULL, 2U, &cfg, &class_i);
	v_heavy = gpu_sched_restore_vruntime(0, 1000000, DRM_SCHED_PRIO_NORMAL,
					     DRM_SCHED_PRIO_NORMAL, 25000ULL,
					     8000ULL, 24U, &cfg, &class_h);
	ASSERT_TRUE(v_inter < 1000000);
	ASSERT_TRUE(v_heavy > 1000000);

	v_low = gpu_sched_restore_vruntime(0, 1000000, DRM_SCHED_PRIO_LOW,
					   DRM_SCHED_PRIO_HIGH, 2000ULL,
					   2000ULL, 0U, &cfg, NULL);
	ASSERT_TRUE(v_low > 1000000);

	v_high = gpu_sched_restore_vruntime(0, 1000000, DRM_SCHED_PRIO_HIGH,
					    DRM_SCHED_PRIO_NORMAL, 2000ULL,
					    2000ULL, 0U, &cfg, NULL);
	ASSERT_TRUE(v_high < 1000000);

	u_inter = gpu_sched_update_vruntime(1000000, 500000, DRM_SCHED_PRIO_NORMAL,
					    1500ULL, 8000ULL, 2U, &cfg, NULL);
	u_heavy = gpu_sched_update_vruntime(1000000, 500000, DRM_SCHED_PRIO_NORMAL,
					    25000ULL, 8000ULL, 24U, &cfg, NULL);
	ASSERT_EQ_S64(u_inter, 1000000 + (s64)(((500000ULL * (u64)scale_i) << 4) >> 8));
	ASSERT_EQ_S64(u_heavy, 1000000 + (s64)(((500000ULL * (u64)scale_h) << 4) >> 8));
	ASSERT_TRUE(u_inter < u_heavy);

	ASSERT_EQ_S64(gpu_sched_update_vruntime(500, -100, DRM_SCHED_PRIO_NORMAL,
						1000ULL, 1000ULL, 0U, &cfg, NULL), 500);
	ASSERT_EQ_S64(gpu_sched_update_vruntime(RINGO_S64_MAX - 10, RINGO_S64_MAX,
						DRM_SCHED_PRIO_LOW, 50000ULL,
						1000ULL, 30U, &cfg, NULL),
		      RINGO_S64_MAX);
}

static void test_gpu_registry_upsert_dedup_and_bounds(void)
{
	struct gpu_registry reg;
	struct gpu_device_record rec_amd = {
		.occupied = true,
		.pci_bdf = 0x0300U,
		.pci_vendor = PCI_VENDOR_AMD,
		.pci_device = 0x744cU,
		.vendor = GPU_VENDOR_AMD,
		.generation = GPU_GEN_AMD_RDNA3_NAVI31,
		.backend = GPU_BACKEND_AMDGPU,
		.decision = PROBE_DECISION_ACCEPT_TIER1,
		.hw_id = gpu_amd_ip_version(11U, 0U, 0U),
	};
	struct gpu_device_record updated = rec_amd;
	struct gpu_device_record overflow = { 0 };
	u32 i;

	gpu_registry_init(&reg);
	ASSERT_EQ_U64(reg.count, 0U);
	ASSERT_EQ_S64(gpu_registry_upsert(&reg, rec_amd), 0);
	ASSERT_EQ_U64(reg.count, 1U);

	updated.generation = GPU_GEN_AMD_RDNA3_NAVI32;
	ASSERT_EQ_S64(gpu_registry_upsert(&reg, updated), 0);
	ASSERT_EQ_U64(reg.count, 1U);
	ASSERT_EQ_U64(gpu_registry_get(&reg, 0U)->generation, GPU_GEN_AMD_RDNA3_NAVI32);

	for (i = 1U; i < MAX_TRACKED_GPUS; i++) {
		struct gpu_device_record r = {
			.occupied = true,
			.pci_bdf = (u16)(i << 8),
			.pci_vendor = PCI_VENDOR_INTEL,
			.pci_device = 0xe20bU,
			.vendor = GPU_VENDOR_INTEL,
			.generation = GPU_GEN_INTEL_ARC_BATTLEMAGE,
			.backend = GPU_BACKEND_XE,
			.decision = PROBE_DECISION_ACCEPT_TIER1,
			.hw_id = 0xe20bU,
		};

		ASSERT_EQ_S64(gpu_registry_upsert(&reg, r), (s64)i);
	}
	ASSERT_EQ_U64(reg.count, MAX_TRACKED_GPUS);

	overflow.pci_bdf = 0xffffU;
	overflow.pci_vendor = PCI_VENDOR_NVIDIA;
	overflow.pci_device = 0x2684U;
	ASSERT_EQ_S64(gpu_registry_upsert(&reg, overflow), -1);
}

static void test_vram_eviction_priority_policy(void)
{
	u8 cls = 0U;

	ASSERT_EQ_U64(calc_vram_bo_priority(true, false, true, 512ULL * 1024ULL * 1024ULL,
					    39U, true, 12U, &cls), 2U);
	ASSERT_EQ_U64(cls, GPU_VRAM_NORMAL);

	ASSERT_EQ_U64(calc_vram_bo_priority(false, true, true, 4096ULL, 0U, true, 12U, &cls), 0U);
	ASSERT_EQ_U64(cls, GPU_VRAM_BULK_DEMOTED);

	ASSERT_EQ_U64(calc_vram_bo_priority(false, false, true, 16ULL * 1024ULL * 1024ULL,
					    4U, true, 12U, &cls), 2U);
	ASSERT_EQ_U64(cls, GPU_VRAM_INTERACTIVE_PROTECTED);

	ASSERT_EQ_U64(calc_vram_bo_priority(false, false, true, 128ULL * 1024ULL * 1024ULL,
					    25U, true, 12U, &cls), 0U);
	ASSERT_EQ_U64(cls, GPU_VRAM_BULK_DEMOTED);

	ASSERT_EQ_U64(calc_vram_bo_priority(false, false, true, 16ULL * 1024ULL * 1024ULL,
					    15U, true, 12U, &cls), 1U);
	ASSERT_EQ_U64(cls, GPU_VRAM_NORMAL);

	ASSERT_EQ_U64(calc_vram_bo_priority(false, false, true, 16ULL * 1024ULL * 1024ULL,
					    0U, false, 12U, &cls), 1U);
	ASSERT_EQ_U64(cls, GPU_VRAM_NORMAL);
}

/* ---- Remaining 5 subsystem tests (6) ----------------------------------- */

static void test_bore_cache_locality_bias(void)
{
	ASSERT_TRUE(bore_should_prefer_prev_llc(0U, false, true, 12U));
	ASSERT_TRUE(bore_should_prefer_prev_llc(12U, false, true, 12U));
	ASSERT_TRUE(!bore_should_prefer_prev_llc(13U, false, true, 12U));
	ASSERT_TRUE(bore_should_prefer_prev_llc(30U, true, true, 12U));
	ASSERT_TRUE(!bore_should_prefer_prev_llc(0U, true, false, 12U));
}

static void test_ntsync_state_machine_and_lock_ordering(void)
{
	struct ringo_ntsync_obj_state sem = { .kind = NTSYNC_KIND_SEM, .count = 1U, .max = 2U };
	struct ringo_ntsync_obj_state mtx = { .kind = NTSYNC_KIND_MUTEX };
	struct ringo_ntsync_obj_state ev = { .kind = NTSYNC_KIND_EVENT };
	bool dead = false;
	u32 prev = 0U;
	size_t addrs[4] = { 40U, 10U, 30U, 20U };
	size_t dup[3] = { 30U, 10U, 30U };
	size_t adj_dup[3] = { 10U, 20U, 20U };

	ASSERT_TRUE(ntsync_obj_is_signaled(&sem, 1U));
	ASSERT_TRUE(ntsync_obj_try_acquire(&sem, 1U, &dead) && !dead);
	ASSERT_TRUE(!ntsync_obj_is_signaled(&sem, 1U));
	ASSERT_TRUE(!ntsync_obj_try_acquire(&sem, 1U, &dead));
	ASSERT_EQ_S64(ntsync_obj_sem_release(&sem, 2U, &prev), 0);
	ASSERT_EQ_U64(prev, 0U);
	ASSERT_EQ_S64(ntsync_obj_sem_release(&sem, 1U, &prev), NTSYNC_EOVERFLOW);
	ASSERT_EQ_S64(ntsync_obj_sem_release(&sem, RINGO_U32_MAX, &prev), NTSYNC_EOVERFLOW);

	ASSERT_TRUE(ntsync_obj_try_acquire(&mtx, 10U, &dead) && !dead);
	ASSERT_TRUE(ntsync_obj_try_acquire(&mtx, 10U, &dead) && !dead);
	ASSERT_TRUE(!ntsync_obj_is_signaled(&mtx, 20U));
	ASSERT_EQ_S64(ntsync_obj_mutex_unlock(&mtx, 20U, &prev), NTSYNC_EPERM);
	ASSERT_EQ_S64(ntsync_obj_mutex_kill(&mtx, 10U), 0);
	ASSERT_TRUE(ntsync_obj_try_acquire(&mtx, 20U, &dead) && dead);
	ASSERT_TRUE(ntsync_obj_try_acquire(&mtx, 20U, &dead) && !dead);
	ASSERT_EQ_S64(ntsync_obj_mutex_unlock(&mtx, 20U, &prev), 0);
	ASSERT_EQ_U64(prev, 2U);
	ASSERT_EQ_S64(ntsync_obj_mutex_unlock(&mtx, 20U, &prev), 0);
	ASSERT_EQ_U64(prev, 1U);

	ASSERT_EQ_U64(ntsync_obj_event_set(&ev, false), 0U);
	ASSERT_TRUE(ntsync_obj_try_acquire(&ev, 1U, &dead) && !dead);
	ASSERT_TRUE(!ntsync_obj_is_signaled(&ev, 1U));
	ASSERT_EQ_U64(ntsync_obj_event_set(&ev, true), 0U);
	ASSERT_TRUE(!ntsync_obj_is_signaled(&ev, 1U));

	ASSERT_TRUE(ntsync_sort_unique_addrs(addrs, 4U));
	ASSERT_TRUE(addrs[0] == 10U && addrs[1] == 20U && addrs[2] == 30U && addrs[3] == 40U);
	ASSERT_TRUE(!ntsync_sort_unique_addrs(dup, 3U));
	ASSERT_TRUE(!ntsync_sort_unique_addrs(adj_dup, 3U));

	ASSERT_EQ_U64(ntsync_calc_adaptive_spin_ns(0ULL, 4U, 12U, true), 4000ULL);
	ASSERT_EQ_U64(ntsync_calc_adaptive_spin_ns(3000ULL, 4U, 12U, true), 4000ULL);
	ASSERT_EQ_U64(ntsync_calc_adaptive_spin_ns(8000ULL, 4U, 12U, true), 8000ULL);
	ASSERT_EQ_U64(ntsync_calc_adaptive_spin_ns(12000ULL, 4U, 12U, true), 2000ULL);
	ASSERT_EQ_U64(ntsync_calc_adaptive_spin_ns(20000ULL, 4U, 12U, true), 0ULL);
	ASSERT_EQ_U64(ntsync_calc_adaptive_spin_ns(0ULL, 4U, 12U, false), 0ULL);
	ASSERT_EQ_U64(ntsync_calc_adaptive_spin_ns(0ULL, 25U, 12U, true), 0ULL);
	ASSERT_EQ_U64(ntsync_update_wait_ewma_ns(0ULL, 4000ULL), 4000ULL);
	ASSERT_EQ_U64(ntsync_update_wait_ewma_ns(4000ULL, 8000ULL), 5000ULL);
	ASSERT_EQ_U64(ntsync_update_wait_ewma_ns(0ULL, 99000000ULL), NTSYNC_WAIT_EWMA_CLAMP_NS);
}

static void test_zram_same_page_entropy_and_tier_selection(void)
{
	u64 zeros[ZRAM_PAGE_U64_WORDS];
	u64 pattern[ZRAM_PAGE_U64_WORDS];
	u64 head_diff[ZRAM_PAGE_U64_WORDS];
	u64 tail_diff[ZRAM_PAGE_U64_WORDS];
	u8 buf[ZRAM_PAGE_BYTES];
	u64 elem = 0ULL;
	u32 i;
	static const u64 seeds[4] = {
		0x123456789abcdef0ULL,
		0x0f1e2d3c4b5a6978ULL,
		0xdeadbeef01234567ULL,
		0xcafebabe89abcdefULL,
	};
	struct zram_tier_decision dec;

	memset(zeros, 0, sizeof(zeros));
	ASSERT_TRUE(zram_page_same_filled_u64(zeros, &elem) && elem == 0ULL);

	for (i = 0U; i < ZRAM_PAGE_U64_WORDS; i++)
		pattern[i] = 0xdeadbeefcafebabeULL;
	ASSERT_TRUE(zram_page_same_filled_u64(pattern, &elem) && elem == 0xdeadbeefcafebabeULL);

	memcpy(head_diff, zeros, sizeof(zeros));
	head_diff[3] = 1ULL;
	ASSERT_TRUE(!zram_page_same_filled_u64(head_diff, &elem));

	memcpy(tail_diff, zeros, sizeof(zeros));
	tail_diff[511] = 1ULL;
	ASSERT_TRUE(!zram_page_same_filled_u64(tail_diff, &elem));

	memset(buf, 'A', sizeof(buf));
	ASSERT_TRUE(!zram_probe_incompressible(buf));

	for (i = 0U; i < ZRAM_PAGE_BYTES; i++)
		buf[i] = (u8)i;
	ASSERT_TRUE(!zram_probe_incompressible(buf));

	for (i = 0U; i < ZRAM_PAGE_BYTES; i++)
		buf[i] = (u8)(i * 7U);
	ASSERT_TRUE(!zram_probe_incompressible(buf));

	for (i = 0U; i < ZRAM_PAGE_U64_WORDS; i++) {
		u64 p = 0x00007f8a12000000ULL + ((u64)i) * 64ULL;
		u32 k;

		for (k = 0U; k < 8U; k++)
			buf[i * 8U + k] = (u8)(p >> (k * 8U));
	}
	ASSERT_TRUE(!zram_probe_incompressible(buf));

	{
		u64 seed32 = 0xfeedfacecafebabeULL;
		u8 pat32[32];

		for (i = 0U; i < 32U; i++) {
			seed32 ^= seed32 << 13;
			seed32 ^= seed32 >> 7;
			seed32 ^= seed32 << 17;
			pat32[i] = (u8)seed32;
		}
		for (i = 0U; i < ZRAM_PAGE_BYTES; i += 32U)
			memcpy(&buf[i], pat32, 32U);
		ASSERT_TRUE(!zram_probe_incompressible(buf));
	}

	{
		u64 seed256 = 0x9e3779b97f4a7c15ULL;
		u8 pat256[256];

		for (i = 0U; i < 256U; i++) {
			seed256 ^= seed256 << 13;
			seed256 ^= seed256 >> 7;
			seed256 ^= seed256 << 17;
			pat256[i] = (u8)seed256;
		}
		for (i = 0U; i < ZRAM_PAGE_BYTES; i += 256U)
			memcpy(&buf[i], pat256, 256U);
		ASSERT_TRUE(!zram_probe_incompressible(buf));
	}

	for (i = 0U; i < 4U; i++) {
		u64 x = seeds[i];
		u32 b;

		for (b = 0U; b < ZRAM_PAGE_BYTES; b++) {
			x ^= x << 13;
			x ^= x >> 7;
			x ^= x << 17;
			buf[b] = (u8)x;
		}
		ASSERT_TRUE(zram_probe_incompressible(buf));
	}

	dec = zram_select_tier(true, true, 12U, true, 0U, 1U, 0U, false);
	ASSERT_EQ_S64(zram_decision_as_c_prio(dec), -1);
	dec = zram_select_tier(true, true, 12U, false, 0U, 1U, 5U, false);
	ASSERT_TRUE(dec.kind == ZRAM_TIER_FAST && dec.prio == 0U);
	dec = zram_select_tier(true, true, 12U, false, 0U, 1U, 25U, false);
	ASSERT_TRUE(dec.kind == ZRAM_TIER_DENSE && dec.prio == 1U);
	dec = zram_select_tier(true, true, 12U, false, 0U, 1U, 0U, true);
	ASSERT_TRUE(dec.kind == ZRAM_TIER_DENSE && dec.prio == 1U);
}

static void test_power_idle_clamp_and_pstate_floor(void)
{
	bool clamped = false, stop_tick = false, tdp = false;
	u8 new_min = 0U, new_des = 0U;
	s32 imin = 0, itgt = 0;
	u64 e1 = 0ULL, e2 = 0ULL;
	u16 s1 = 0U, s2 = 0U;
	u32 chosen;
	static const struct ringo_cstate_desc ryzen_states[3] = {
		{ .exit_latency_ns = 0, .target_residency_ns = 0, .flags = RINGO_CSTATE_FLAG_POLLING },
		{ .exit_latency_ns = 1000, .target_residency_ns = 2000, .flags = 0U },
		{ .exit_latency_ns = 18000, .target_residency_ns = 36000, .flags = 0U },
	};

	ASSERT_TRUE(power_is_interactive_window_active(5000000ULL, 2000000ULL, 0ULL, 4000U, 8000U));
	ASSERT_TRUE(power_is_interactive_window_active(10000000ULL, 0ULL, 4000000ULL, 4000U, 8000U));
	ASSERT_TRUE(!power_is_interactive_window_active(20000000ULL, 1000000ULL, 2000000ULL, 4000U, 8000U));

	ASSERT_EQ_S64(power_calc_effective_cstate_latency_ns(200000, true, true, 20U, &clamped), 20000);
	ASSERT_TRUE(clamped);
	ASSERT_EQ_S64(power_calc_effective_cstate_latency_ns(10000, true, true, 20U, &clamped), 10000);
	ASSERT_TRUE(!clamped);
	ASSERT_EQ_S64(power_calc_effective_cstate_latency_ns(200000, false, true, 20U, &clamped), 200000);
	ASSERT_TRUE(!clamped);

	ASSERT_TRUE(power_calc_pstate_interactive_perf(10U, 20U, 200U, 10U, 160U, true, true, 25U,
						       &new_min, &new_des));
	ASSERT_TRUE(new_min == 40U && new_des == 40U);
	ASSERT_TRUE(!power_calc_pstate_interactive_perf(50U, 80U, 200U, 10U, 160U, true, true, 25U,
							&new_min, &new_des));
	ASSERT_TRUE(new_min == 50U && new_des == 80U);
	ASSERT_TRUE(power_calc_pstate_interactive_perf(10U, 20U, 30U, 10U, 160U, true, true, 25U,
						       &new_min, &new_des));
	ASSERT_TRUE(new_min == 30U && new_des == 30U);

	ASSERT_EQ_U64(power_calc_interactive_decay_tier(3000000ULL, 1000000ULL, 0ULL, 4000U, 8000U), 3U);
	ASSERT_EQ_U64(power_calc_interactive_decay_tier(7000000ULL, 1000000ULL, 0ULL, 4000U, 8000U), 2U);
	ASSERT_EQ_U64(power_calc_interactive_decay_tier(15000000ULL, 1000000ULL, 0ULL, 4000U, 8000U), 1U);
	ASSERT_EQ_U64(power_calc_interactive_decay_tier(30000000ULL, 1000000ULL, 0ULL, 4000U, 8000U), 0U);

	ASSERT_EQ_S64(power_calc_effective_cstate_latency_tiered_ns(200000, true, 3U, 20U, &clamped), 20000);
	ASSERT_TRUE(clamped);
	ASSERT_EQ_S64(power_calc_effective_cstate_latency_tiered_ns(200000, true, 2U, 20U, &clamped), 40000);
	ASSERT_TRUE(clamped);
	ASSERT_EQ_S64(power_calc_effective_cstate_latency_tiered_ns(200000, true, 1U, 20U, &clamped), 80000);
	ASSERT_TRUE(clamped);
	ASSERT_EQ_S64(power_calc_effective_cstate_latency_tiered_ns(200000, true, 0U, 20U, &clamped), 200000);
	ASSERT_TRUE(!clamped);

	ASSERT_TRUE(power_calc_intel_pstate_perf(10, 15, 60, 8, 40, 60, true, 3U, 0U, true, 50U,
						 &imin, &itgt, &tdp));
	ASSERT_TRUE(imin == 30 && itgt == 30 && !tdp);
	ASSERT_TRUE(power_calc_intel_pstate_perf(10, 15, 60, 8, 40, 60, true, 3U, 3U, true, 50U,
						 &imin, &itgt, &tdp));
	ASSERT_TRUE(imin == 15 && itgt == 15 && tdp);
	ASSERT_TRUE(power_calc_intel_pstate_perf(10, 15, 60, 8, 20, 60, true, 3U, 3U, true, 100U,
						 &imin, &itgt, &tdp));
	ASSERT_TRUE(imin == 20 && itgt == 20 && tdp);

	ASSERT_TRUE(power_should_intel_hwp_dynamic_boost(true, 3U, 0U, true));
	ASSERT_TRUE(!power_should_intel_hwp_dynamic_boost(true, 3U, 2U, true));
	ASSERT_TRUE(power_should_intel_hwp_dynamic_boost(true, 3U, 2U, false));

	chosen = power_select_cstate_edp(ryzen_states, 3U, 200000, true, 0U, 20U,
					 5000000, 500000, 1000000, false,
					 4000000ULL, 10U, &stop_tick, &clamped);
	ASSERT_TRUE(chosen == 2U && stop_tick && !clamped);

	chosen = power_select_cstate_edp(ryzen_states, 3U, 200000, true, 0U, 20U,
					 10000, 10000, 1000000, false,
					 10000ULL, 200U, &stop_tick, &clamped);
	ASSERT_TRUE(chosen == 1U && !stop_tick && !clamped);

	chosen = power_select_cstate_edp(ryzen_states, 3U, 200000, true, 3U, 20U,
					 5000000, 500000, 1000000, false,
					 0ULL, 0U, &stop_tick, &clamped);
	ASSERT_TRUE(chosen == 2U && !stop_tick && clamped);

	chosen = power_select_cstate_edp(ryzen_states, 3U, 200000, true, 2U, 20U,
					 5000000, 500000, 1000000, false,
					 4000000ULL, 20U, &stop_tick, &clamped);
	ASSERT_TRUE(chosen == 2U && stop_tick && clamped);

	chosen = power_select_cstate_edp(ryzen_states, 3U, 200000, true, 3U, 20U,
					 2000000, 20000, 1000000, false,
					 0ULL, 0U, &stop_tick, &clamped);
	ASSERT_TRUE(chosen == 1U && !stop_tick && clamped);

	power_update_idle_ewma(0ULL, 2000000ULL, 0U, false, &e1, &s1);
	ASSERT_TRUE(e1 == 2000000ULL && s1 == 0U);
	power_update_idle_ewma(e1, 200000ULL, s1, true, &e2, &s2);
	ASSERT_TRUE(e2 == 1550000ULL && s2 > 50U);

	ASSERT_TRUE(power_calc_pstate_interactive_perf_tiered(10U, 20U, 200U, 10U, 160U,
							      true, 3U, 25U, &new_min, &new_des));
	ASSERT_TRUE(new_min == 40U && new_des == 40U);
	ASSERT_TRUE(power_calc_pstate_interactive_perf_tiered(10U, 20U, 200U, 10U, 160U,
							      true, 2U, 25U, &new_min, &new_des));
	ASSERT_TRUE(new_min == 24U && new_des == 24U);
	ASSERT_TRUE(!power_calc_pstate_interactive_perf_tiered(10U, 20U, 200U, 10U, 160U,
							       true, 1U, 25U, &new_min, &new_des));
	ASSERT_TRUE(new_min == 10U && new_des == 20U);
	ASSERT_TRUE(!power_calc_pstate_interactive_perf_tiered(10U, 20U, 200U, 10U, 160U,
							       true, 0U, 25U, &new_min, &new_des));
	ASSERT_TRUE(new_min == 10U && new_des == 20U);
}

static void test_bore_io_domains_lzcnt_and_dispatch(void)
{
	u32 hist[BORE_IO_LATENCY_BUCKETS] = { 0U };
	u32 dom = 0U;
	bool new_batch = false;

	ASSERT_EQ_U64(io_classify_domain(IO_OP_READ, true, 4U, 12U), IO_DOMAIN_INTERACTIVE_READ);
	ASSERT_EQ_U64(io_classify_domain(IO_OP_READ, true, 20U, 12U), IO_DOMAIN_NORMAL_READ);
	ASSERT_EQ_U64(io_classify_domain(IO_OP_READ, false, 0U, 12U), IO_DOMAIN_NORMAL_READ);
	ASSERT_EQ_U64(io_classify_domain(IO_OP_WRITE, true, 0U, 12U), IO_DOMAIN_SYNC_WRITE);
	ASSERT_EQ_U64(io_classify_domain(IO_OP_WRITE, false, 0U, 12U), IO_DOMAIN_ASYNC_WRITE);
	ASSERT_EQ_U64(io_classify_domain(IO_OP_DISCARD_OR_OTHER, false, 0U, 12U), IO_DOMAIN_DISCARD_OTHER);

	ASSERT_EQ_U64(io_latency_bucket_lzcnt(100000ULL, 1000000ULL), 0U);
	ASSERT_EQ_U64(io_latency_bucket_lzcnt(400000ULL, 1000000ULL), 1U);
	ASSERT_EQ_U64(io_latency_bucket_lzcnt(700000ULL, 1000000ULL), 2U);
	ASSERT_EQ_U64(io_latency_bucket_lzcnt(1000000ULL, 1000000ULL), 3U);
	ASSERT_EQ_U64(io_latency_bucket_lzcnt(1500000ULL, 1000000ULL), 4U);
	ASSERT_EQ_U64(io_latency_bucket_lzcnt(3000000ULL, 1000000ULL), 5U);
	ASSERT_EQ_U64(io_latency_bucket_lzcnt(6000000ULL, 1000000ULL), 6U);
	ASSERT_EQ_U64(io_latency_bucket_lzcnt(10000000ULL, 1000000ULL), 7U);
	ASSERT_EQ_U64(io_latency_bucket_lzcnt(RINGO_U64_MAX, 1000000ULL), 7U);

	hist[1] = 98U;
	hist[5] = 2U;
	ASSERT_EQ_S64(io_calc_p99_bucket(hist), 5);

	ASSERT_EQ_U64(io_calc_adjusted_depth(IO_DOMAIN_ASYNC_WRITE, 64U, 2U, true), 32U);
	ASSERT_EQ_U64(io_calc_adjusted_depth(IO_DOMAIN_NORMAL_READ, 4U, 2U, true), 3U);
	ASSERT_EQ_U64(io_calc_adjusted_depth(IO_DOMAIN_NORMAL_READ, 1U, 2U, true), 2U);
	ASSERT_EQ_U64(io_calc_adjusted_depth_pd(IO_DOMAIN_ASYNC_WRITE, 32U, 3U, 2U, false), 32U);
	ASSERT_EQ_U64(io_calc_adjusted_depth_pd(IO_DOMAIN_ASYNC_WRITE, 32U, 4U, 3U, false), 28U);
	ASSERT_EQ_U64(io_calc_adjusted_depth_pd(IO_DOMAIN_ASYNC_WRITE, 32U, 5U, 4U, false), 24U);
	ASSERT_EQ_U64(io_calc_adjusted_depth_pd(IO_DOMAIN_ASYNC_WRITE, 32U, 6U, 5U, false), 16U);

	ASSERT_TRUE(io_pick_dispatch_domain(IO_DOMAIN_NORMAL_READ, 8U,
					    (1U << 0) | (1U << 1), &dom, &new_batch));
	ASSERT_TRUE(dom == IO_DOMAIN_INTERACTIVE_READ && new_batch);

	ASSERT_TRUE(io_pick_dispatch_domain(IO_DOMAIN_INTERACTIVE_READ, 16U,
					    (1U << 0) | (1U << 3), &dom, &new_batch));
	ASSERT_TRUE(dom == IO_DOMAIN_ASYNC_WRITE && new_batch);

	ASSERT_TRUE(!io_pick_dispatch_domain(0U, 0U, 0U, &dom, &new_batch));
}

static void test_net_bore_fq_packet_classification(void)
{
	struct net_classifier_config cfg = net_classifier_default_config();
	struct net_classifier_config off = cfg;

	ASSERT_EQ_U64(net_classify_fq_band(1U, 1400U, false, true, 46U, 30U, true, &cfg), 0U);
	ASSERT_EQ_U64(net_classify_fq_band(1U, 200U, true, false, 8U, 0U, true, &cfg), 2U);
	ASSERT_EQ_U64(net_classify_fq_band(0U, 1400U, false, true, 0U, 30U, true, &cfg), 0U);
	ASSERT_EQ_U64(net_classify_fq_band(2U, 100U, true, false, 0U, 0U, true, &cfg), 2U);
	ASSERT_EQ_U64(net_classify_fq_band(1U, 66U, false, true, 0U, 30U, false, &cfg), 0U);
	ASSERT_EQ_U64(net_classify_fq_band(1U, 1100U, true, false, 0U, 4U, true, &cfg), 0U);
	ASSERT_EQ_U64(net_classify_fq_band(1U, 1460U, false, true, 0U, 28U, true, &cfg), 2U);

	off.enabled = false;
	ASSERT_EQ_U64(net_classify_fq_band(1U, 66U, false, true, 46U, 0U, true, &off), 1U);

	ASSERT_EQ_U64(net_classify_fq_band_flow(1U, 300U, 1400U, false, true, 0U, 4U, true, &cfg), 1U);
	ASSERT_EQ_U64(net_classify_fq_band_flow(1U, 66U, 1400U, false, true, 0U, 28U, true, &cfg), 0U);
	ASSERT_EQ_U64(net_classify_fq_band_flow(1U, 300U, 280U, true, false, 0U, 4U, true, &cfg), 0U);
	ASSERT_EQ_U64(net_classify_fq_band_flow(1U, 1460U, 1400U, false, true, 0U, 28U, true, &cfg), 2U);
}

int main(void)
{
	printf("Running Ringo v4 pure C core unit tests...\n");
	RUN_TEST(test_reciprocal_lut_matches_exact_division);
	RUN_TEST(test_log2p1_edge_cases_and_monotonicity);
	RUN_TEST(test_calc_burst_penalty_matches_golden_values);
	RUN_TEST(test_weights_and_extended_priorities_match_linux_64bit);
	RUN_TEST(test_binary_smooth_asymmetric_behavior);
	RUN_TEST(test_rescale_slice_round_trip_is_accurate);
	RUN_TEST(test_v3_bore_math_eoq_renewal_concave_credit_and_bc);
	RUN_TEST(test_effective_prio_and_kthread_exemption);
	RUN_TEST(test_base_slice_and_sleep_credit);
	RUN_TEST(test_protect_slice_preempt_and_vslice_truth_tables);
	RUN_TEST(test_bore_bc_packing_and_expiry);

	RUN_TEST(test_amd_rx7000_and_rdna4_classification_and_gating);
	RUN_TEST(test_nvidia_rtx3000_plus_classification_and_nova_arbiter);
	RUN_TEST(test_intel_arc_full_lineup_unified_xe_routing);
	RUN_TEST(test_intel_igpu_i915_xe_policies_and_uma_vram);
	RUN_TEST(test_bore_gpu_fair_scheduler_boost_and_dampening);
	RUN_TEST(test_gpu_registry_upsert_dedup_and_bounds);
	RUN_TEST(test_vram_eviction_priority_policy);

	RUN_TEST(test_bore_cache_locality_bias);
	RUN_TEST(test_ntsync_state_machine_and_lock_ordering);
	RUN_TEST(test_zram_same_page_entropy_and_tier_selection);
	RUN_TEST(test_power_idle_clamp_and_pstate_floor);
	RUN_TEST(test_bore_io_domains_lzcnt_and_dispatch);
	RUN_TEST(test_net_bore_fq_packet_classification);

	printf("Result: %d/%d PASSED, %d FAILED\n",
	       g_tests_run - g_tests_failed, g_tests_run, g_tests_failed);
	return g_tests_failed == 0 ? 0 : 1;
}
