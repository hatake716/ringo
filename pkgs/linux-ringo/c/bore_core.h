/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Pure, allocation-free C core of the Ringo BORE (Burst-Oriented Response
 * Enhancer) CPU scheduler — shared verbatim between kernel (`bore_c.c`) and
 * host unit tests (`tests/test_ringo_core.c`).
 */
#ifndef _LINUX_RINGO_BORE_CORE_H
#define _LINUX_RINGO_BORE_CORE_H

#ifdef __KERNEL__
#include <linux/ringo_core_types.h>
#else
#include "ringo_core_types.h"
#endif

#define BORE_CORE_VERSION	"7.2.0-ringo4-gpucc"
#define BORE_CORE_AUTHOR	"Masahito Suzuki"
#define BORE_CORE_PROGNAME	"Ringo BORE-C CPU Scheduler"

#define MAX_BURST_PENALTY		((40U << 8) - 1U)
#define BURST_CACHE_SAMPLE_LIMIT	63U
#define BURST_CACHE_SCAN_LIMIT		(BURST_CACHE_SAMPLE_LIMIT * 2U)
#define BURST_CACHE_THREAD_LIMIT	126U

#ifndef BORE_BC_TIMESTAMP_SHIFT
#define BORE_BC_TIMESTAMP_SHIFT		16U
#endif

#define BORE_PRIO_EXT			7U
#define BORE_NICE_WIDTH			40U
#define BORE_MAX_PRIO			(BORE_NICE_WIDTH - 1U + BORE_PRIO_EXT)
#define BORE_NICE_0_LOAD_SHIFT		20U
#define BORE_NSEC_PER_USEC		1000ULL

#define DEFAULT_SCHED_BORE		1U
#define DEFAULT_BURST_INHERIT_TYPE	2U
#define DEFAULT_BURST_PROTECT_SLICE_LV	1U
#define DEFAULT_BURST_SMOOTHNESS	1U
#define DEFAULT_BURST_PENALTY_OFFSET	24U
#define DEFAULT_BURST_PENALTY_SCALE	1536U
#define DEFAULT_BURST_CACHE_LIFETIME_NS	75000000U
#define DEFAULT_CREDIT_CAP_US		16000U
#define DEFAULT_BORE_CACHE_BIAS		1U
#define DEFAULT_BORE_MATH_OPT		1U
#define DEFAULT_BORE_INTERACTIVE_MAX	12U

static inline u64 bore_const_isqrt(u64 n)
{
	u64 x;

	if (n < 2ULL)
		return n;
	x = 1ULL << (((64U - ringo_clz64(n)) + 1U) >> 1);
	for (;;) {
		u64 next = (x + n / x) >> 1;

		if (next >= x)
			return x;
		x = next;
	}
}

/*
 * Precomputed EOQ optimal virtual slice multipliers (Q8, indexed by score 0..=39):
 * `floor(sqrt(96^2 + s * (384^2 - 96^2) / 39))`.
 */
static const u16 BORE_VSLICE_SCALE_Q8[BORE_NICE_WIDTH] = {
	96,  112, 127, 140, 152, 164, 174, 184, 193, 202,
	211, 219, 227, 235, 242, 249, 256, 263, 270, 276,
	283, 289, 295, 301, 307, 312, 318, 323, 329, 334,
	339, 345, 350, 355, 360, 365, 369, 374, 379, 384,
};

/* Linux 7.4 sched_prio_to_weight[40] */
static const u32 BORE_SCHED_PRIO_TO_WEIGHT[BORE_NICE_WIDTH] = {
	/* -20 */ 88761U, 71755U, 56483U, 46273U, 36291U,
	/* -15 */ 29154U, 23254U, 18705U, 14949U, 11916U,
	/* -10 */ 9548U,  7620U,  6100U,  4904U,  3906U,
	/*  -5 */ 3121U,  2501U,  1991U,  1586U,  1277U,
	/*   0 */ 1024U,  820U,   655U,   526U,   423U,
	/*   5 */ 335U,   272U,   215U,   172U,   137U,
	/*  10 */ 110U,   87U,    70U,    56U,    45U,
	/*  15 */ 36U,    29U,    23U,    18U,    15U,
};

/* Linux 7.4 sched_prio_to_wmult[40] */
static const u32 BORE_SCHED_PRIO_TO_WMULT[BORE_NICE_WIDTH] = {
	/* -20 */ 48388U,     59856U,     76040U,     92818U,     118348U,
	/* -15 */ 147320U,    184698U,    229616U,    287308U,    360437U,
	/* -10 */ 449829U,    563644U,    704093U,    875809U,    1099582U,
	/*  -5 */ 1376151U,   1717300U,   2157191U,   2708050U,   3363326U,
	/*   0 */ 4194304U,   5237765U,   6557202U,   8165337U,   10153587U,
	/*   5 */ 12820798U,  15790321U,  19976592U,  24970740U,  31350126U,
	/*  10 */ 39045157U,  49367440U,  61356676U,  76695844U,  95443717U,
	/*  15 */ 119304647U, 148102320U, 186737708U, 238609294U, 286331153U,
};

static const u32 BORE_EXT_WEIGHT_FP[BORE_PRIO_EXT] = {
	12288U, 9830U, 7864U, 6291U, 5033U, 4027U, 3221U,
};

static const u32 BORE_EXT_WMULT[BORE_PRIO_EXT] = {
	357913941U, 447410632U, 559263290U, 699101337U,
	873841945U, 1092139685U, 1365428908U,
};

/* Precomputed ceil(2^32 / i) truncated to u32 (`lut[0] = 0`, `lut[1] = 0` unused). */
static const u32 BORE_RECIPROCAL_LUT[BURST_CACHE_SAMPLE_LIMIT + 1U] = {
	0x00000000U, 0x00000000U, 0x80000000U, 0x55555556U,
	0x40000000U, 0x33333334U, 0x2aaaaaabU, 0x24924925U,
	0x20000000U, 0x1c71c71dU, 0x1999999aU, 0x1745d175U,
	0x15555556U, 0x13b13b14U, 0x12492493U, 0x11111112U,
	0x10000000U, 0x0f0f0f10U, 0x0e38e38fU, 0x0d79435fU,
	0x0ccccccdU, 0x0c30c30dU, 0x0ba2e8bbU, 0x0b21642dU,
	0x0aaaaaabU, 0x0a3d70a4U, 0x09d89d8aU, 0x097b425fU,
	0x0924924aU, 0x08d3dcb1U, 0x08888889U, 0x08421085U,
	0x08000000U, 0x07c1f07dU, 0x07878788U, 0x07507508U,
	0x071c71c8U, 0x06eb3e46U, 0x06bca1b0U, 0x06906907U,
	0x06666667U, 0x063e7064U, 0x06186187U, 0x05f417d1U,
	0x05d1745eU, 0x05b05b06U, 0x0590b217U, 0x0572620bU,
	0x05555556U, 0x0539782aU, 0x051eb852U, 0x05050506U,
	0x04ec4ec5U, 0x04d4873fU, 0x04bda130U, 0x04a7904bU,
	0x04924925U, 0x047dc120U, 0x0469ee59U, 0x0456c798U,
	0x04444445U, 0x04325c54U, 0x04210843U, 0x04104105U,
};

static inline u32 bore_ewma_u32_alpha4(u32 prev, u32 sample)
{
	u64 weighted;

	if (prev == 0U)
		return sample;
	weighted = (u64)prev * 3ULL + (u64)sample + 2ULL;
	return (u32)(weighted >> 2);
}

static inline u16 bore_ewma_u16_alpha4(u16 prev, u16 sample)
{
	u32 weighted;

	if (prev == 0U)
		return sample;
	weighted = (u32)prev * 3U + (u32)sample + 2U;
	return (u16)(weighted >> 2);
}

static inline u8 bore_calc_duty_cycle_q8(u32 run_us, u32 sleep_us)
{
	u64 total = (u64)run_us + (u64)sleep_us;
	u64 scaled;

	if (total == 0ULL)
		return 0U;
	scaled = ((u64)run_us * 255ULL + (total >> 1)) / total;
	return scaled > 255ULL ? 255U : (u8)scaled;
}

static inline bool bore_should_prefer_prev_llc(u8 score, bool futex_waiting,
					       bool bias_enabled, u8 interactive_max)
{
	if (!bias_enabled)
		return false;
	return futex_waiting || score <= interactive_max;
}

static inline u32 bore_clamp_prio_idx(u32 prio)
{
	return prio > BORE_MAX_PRIO ? BORE_MAX_PRIO : prio;
}

static inline u32 bore_prio_weight_fp(u32 prio)
{
	u32 p = bore_clamp_prio_idx(prio);

	if (p < BORE_NICE_WIDTH)
		return BORE_SCHED_PRIO_TO_WEIGHT[p] << 10;
	return BORE_EXT_WEIGHT_FP[p - BORE_NICE_WIDTH];
}

static inline u32 bore_prio_wmult(u32 prio)
{
	u32 p = bore_clamp_prio_idx(prio);

	if (p < BORE_NICE_WIDTH)
		return BORE_SCHED_PRIO_TO_WMULT[p];
	return BORE_EXT_WMULT[p - BORE_NICE_WIDTH];
}

static inline void bore_calc_load_weight(s32 prio, u64 *weight_out, u32 *inv_weight_out)
{
	u32 idx = prio < 0 ? 0U : (u32)prio;
	u32 clamped = bore_clamp_prio_idx(idx);

	*weight_out = (u64)(bore_prio_weight_fp(clamped) >> (20U - BORE_NICE_0_LOAD_SHIFT));
	*inv_weight_out = bore_prio_wmult(clamped);
}

static inline u32 bore_log2p1_u64_u32fp(u64 v, u8 fp)
{
	u32 clz, exponent, frac_bits, mantissa;

	if (v == 0ULL)
		return 0U;
	clz = ringo_clz64(v);
	exponent = 64U - clz;
	frac_bits = (u32)fp;
	if (frac_bits == 0U || frac_bits >= 64U) {
		mantissa = 0U;
	} else {
		u32 m = (u32)(((v << clz) << 1) >> (64U - frac_bits));

		if (frac_bits == 8U) {
			u32 corr = (m * (256U - m) * (433U - ((m * 162U) >> 8)) + (1U << 17)) >> 18;
			u32 sum = m + corr;

			mantissa = sum > 255U ? 255U : sum;
		} else {
			mantissa = m;
		}
	}
	return (exponent << frac_bits) | mantissa;
}

static inline u32 bore_calc_burst_penalty(u64 burst_time, u8 offset, u32 scale)
{
	u32 greed = bore_log2p1_u64_u32fp(burst_time, 8U);
	u32 tolerance = ((u32)offset) << 8;
	s32 diff = (s32)(greed - tolerance);
	u32 penalty = (u32)(diff & ~(diff >> 31));
	u32 scaled_penalty = (u32)(((u64)penalty * (u64)scale) >> 10);
	s32 overflow = (s32)(scaled_penalty - MAX_BURST_PENALTY);

	return scaled_penalty - (u32)(overflow & ~(overflow >> 31));
}

static inline u64 bore_rescale_slice(u64 delta, u8 old_prio, u8 new_prio)
{
	u64 old_w, new_inv, ratio_q32;

	if (old_prio == new_prio)
		return delta;
	old_w = (u64)bore_prio_weight_fp((u32)old_prio);
	new_inv = (u64)bore_prio_wmult((u32)new_prio);
	ratio_q32 = (old_w * new_inv + (1ULL << 9)) >> 10;
	return ringo_mul_u64_shr32_round(delta, ratio_q32);
}

static inline u32 bore_binary_smooth(u32 new_val, u32 old_val, u8 smoothness)
{
	if (new_val > old_val) {
		u32 shift = smoothness > 3U ? 3U : (u32)smoothness;
		u32 increment = new_val - old_val;
		u32 round = (1U << shift) - 1U;

		return old_val + (ringo_sat_add_u32(increment, round) >> shift);
	}
	return new_val;
}

static inline u32 bore_smooth_penalty_v3(u32 new_val, u32 old_val, u8 smoothness,
					 u8 duty_q8, u16 mad, bool math_opt)
{
	if (!math_opt)
		return bore_binary_smooth(new_val, old_val, smoothness);

	if (new_val > old_val) {
		u8 base_s = smoothness > 3U ? 3U : smoothness;
		u32 diff = new_val - old_val;
		u8 eff_smooth = base_s;

		if (duty_q8 < 64U || mad >= 256U) {
			u8 inc = base_s + 1U;

			eff_smooth = inc > 3U ? 3U : inc;
		} else if (mad < 64U && diff >= 512U && duty_q8 >= 128U) {
			eff_smooth = base_s > 0U ? (u8)(base_s - 1U) : 0U;
		}
		return bore_binary_smooth(new_val, old_val, eff_smooth);
	}
	if (duty_q8 > 192U)
		return old_val - ((old_val - new_val) >> 1);
	if (duty_q8 > 128U && mad >= 384U) {
		u32 drop = old_val - new_val;

		return old_val - (ringo_sat_mul_u32(drop, 3U) >> 2);
	}
	return new_val;
}

static inline u8 bore_score_from_penalty(u16 penalty)
{
	return (u8)(penalty >> 8);
}

static inline u8 bore_calc_effective_prio(s32 static_prio, s32 max_rt_prio,
					  u16 penalty, bool bore_enabled)
{
	s32 prio = static_prio - max_rt_prio;

	if (bore_enabled)
		prio += (s32)bore_score_from_penalty(penalty);
	if (prio < 0)
		return 0U;
	if (prio > (s32)BORE_MAX_PRIO)
		return (u8)BORE_MAX_PRIO;
	return (u8)prio;
}

static inline u16 bore_calc_updated_penalty(u16 curr_penalty, u16 prev_penalty,
					    bool is_kthread)
{
	if (is_kthread)
		return 0U;
	return curr_penalty >= prev_penalty ? curr_penalty : prev_penalty;
}

static inline u64 bore_calc_sleep_credit_ns(s64 slept_ns, u32 credit_cap_us)
{
	u64 cap, uslept;

	if (slept_ns <= 0 || credit_cap_us == 0U)
		return 0ULL;
	cap = ringo_sat_mul_u64((u64)credit_cap_us, BORE_NSEC_PER_USEC);
	uslept = (u64)slept_ns;
	return uslept < cap ? uslept : cap;
}

static inline u64 bore_calc_sleep_credit_concave_ns(s64 slept_ns, u32 credit_cap_us,
						    u8 duty_q8, bool math_opt)
{
	u64 cap_us, slept_us, k_us, denom, prod, sub, raw_us, interactivity, scaled_us;

	if (!math_opt)
		return bore_calc_sleep_credit_ns(slept_ns, credit_cap_us);
	if (slept_ns <= 0 || credit_cap_us == 0U)
		return 0ULL;
	cap_us = (u64)credit_cap_us;
	slept_us = ((u64)slept_ns) / BORE_NSEC_PER_USEC;
	if (slept_us == 0ULL)
		return 0ULL;
	k_us = cap_us >> 2;
	if (k_us < 1000ULL)
		k_us = 1000ULL;
	denom = ringo_sat_add_u64(slept_us, k_us);
	prod = cap_us * k_us;
	sub = (prod + denom - 1ULL) / denom;
	raw_us = ringo_sat_sub_u64(cap_us, sub);
	interactivity = 256ULL - (u64)duty_q8;
	scaled_us = (raw_us * interactivity) >> 8;
	if (scaled_us > cap_us)
		scaled_us = cap_us;
	return ringo_sat_mul_u64(scaled_us, BORE_NSEC_PER_USEC);
}

static inline u32 bore_calc_base_slice_ns(u32 min_base_slice_ns, u32 hz)
{
	u32 safe_hz = hz < 1U ? 1U : hz;
	u32 tick = 1000000000U / safe_hz;
	u32 mult = (min_base_slice_ns + tick - 1U) / tick;

	if (mult < 1U)
		mult = 1U;
	return ringo_sat_mul_u32(tick, mult);
}

static inline bool bore_should_allow_protect_slice(bool bore_enabled,
						   bool cond_enabled,
						   bool prefer_enabled,
						   bool is_task,
						   bool futex_waiting)
{
	if (!bore_enabled)
		return true;
	return (cond_enabled || prefer_enabled) && (!is_task || !futex_waiting);
}

static inline bool bore_should_preempt_weight(bool bore_enabled,
					      bool cond_enabled,
					      bool prefer_enabled,
					      u64 pse_weight,
					      u64 se_weight,
					      bool pse_eligible,
					      bool pse_before_se,
					      bool se_eligible)
{
	bool not_heavier;

	if (!bore_enabled || !cond_enabled)
		return false;
	not_heavier = prefer_enabled ? (pse_weight <= se_weight) : (pse_weight < se_weight);
	if (not_heavier || !pse_eligible)
		return false;
	return pse_before_se || !se_eligible;
}

static inline u64 bore_calc_place_vslice(u64 vslice, bool bore_enabled,
					 bool is_initial_or_wakeup,
					 bool futex_waiting)
{
	if (bore_enabled && futex_waiting)
		return 0ULL;
	if (bore_enabled && is_initial_or_wakeup)
		return vslice >> 1;
	return vslice;
}

static inline u64 bore_calc_place_vslice_v3(u64 vslice, bool bore_enabled,
					    bool math_opt,
					    bool is_initial_or_wakeup,
					    bool futex_waiting,
					    u8 score)
{
	u32 idx;
	u32 base_scale, scale_q8;

	if (!bore_enabled)
		return vslice;
	if (futex_waiting)
		return 0ULL;
	if (!math_opt)
		return is_initial_or_wakeup ? (vslice >> 1) : vslice;

	idx = ((u32)score >= BORE_NICE_WIDTH) ? (BORE_NICE_WIDTH - 1U) : (u32)score;
	base_scale = (u32)BORE_VSLICE_SCALE_Q8[idx];
	if (is_initial_or_wakeup) {
		u32 half = base_scale >> 1;

		scale_q8 = half < 64U ? 64U : half;
	} else {
		scale_q8 = base_scale;
	}
	return ringo_mul_u64_q8_shr8(vslice, scale_q8);
}

static inline void bore_compute_inherit_key_states(u8 inherit_type,
						   bool *inherit_out,
						   bool *ancestor_out)
{
	if (inherit_type == 1U) {
		*inherit_out = true;
		*ancestor_out = false;
	} else if (inherit_type == 2U) {
		*inherit_out = true;
		*ancestor_out = true;
	} else {
		*inherit_out = false;
		*ancestor_out = false;
	}
}

static inline void bore_compute_protect_slice_key_states(u8 lv,
							 bool *cond_out,
							 bool *prefer_out)
{
	*cond_out = (lv == 1U || lv == 2U);
	*prefer_out = (lv >= 2U);
}

#define BORE_BC_TIMESTAMP_MASK ((1ULL << 48) - 1ULL)

static inline u64 bore_bc_pack(u64 shifted_timestamp, u16 penalty)
{
	return (shifted_timestamp & BORE_BC_TIMESTAMP_MASK) | (((u64)penalty) << 48);
}

static inline u64 bore_bc_timestamp(u64 raw)
{
	return (raw & BORE_BC_TIMESTAMP_MASK) << BORE_BC_TIMESTAMP_SHIFT;
}

static inline u16 bore_bc_penalty(u64 raw)
{
	return (u16)(raw >> 48);
}

static inline bool bore_bc_is_expired(u64 raw, u64 now, u32 lifetime_ns)
{
	return (now - bore_bc_timestamp(raw)) > (u64)lifetime_ns;
}

static inline u32 bore_bc_average(u32 count, u32 total)
{
	u32 idx;

	if (count == 0U)
		return 0U;
	if (count == 1U)
		return total;
	idx = count > BURST_CACHE_SAMPLE_LIMIT ? BURST_CACHE_SAMPLE_LIMIT : count;
	return (u32)(((u64)total * (u64)BORE_RECIPROCAL_LUT[idx]) >> 32);
}

static inline u64 bore_bc_updated_value(u16 cur_task_penalty, u32 count,
					u32 total, u64 now)
{
	u32 avg = bore_bc_average(count, total);
	u32 cur = (u32)cur_task_penalty;
	u16 pen = (u16)(avg > cur ? avg : cur);

	return bore_bc_pack(now >> BORE_BC_TIMESTAMP_SHIFT, pen);
}

static inline u64 bore_bc_updated_value_v3(u16 cur_task_penalty, u32 count,
					   u32 total, u32 active_count,
					   u32 active_total, u64 now)
{
	u32 avg_all = bore_bc_average(count, total);
	u32 avg_active = bore_bc_average(active_count, active_total);
	u32 blended = active_count > 0U
		? (ringo_sat_add_u32(ringo_sat_mul_u32(avg_all, 3U), avg_active) >> 2)
		: avg_all;
	u32 cur = (u32)cur_task_penalty;
	u16 pen = (u16)(blended > cur ? blended : cur);

	return bore_bc_pack(now >> BORE_BC_TIMESTAMP_SHIFT, pen);
}

#endif /* _LINUX_RINGO_BORE_CORE_H */
