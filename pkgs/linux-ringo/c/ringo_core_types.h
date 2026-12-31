/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _LINUX_RINGO_CORE_TYPES_H
#define _LINUX_RINGO_CORE_TYPES_H

#ifdef __KERNEL__
#include <linux/types.h>
#else
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int8_t s8;
typedef int16_t s16;
typedef int32_t s32;
typedef int64_t s64;
#endif

#ifndef RINGO_U32_MAX
#define RINGO_U32_MAX ((u32)0xffffffffU)
#endif

#ifndef RINGO_U64_MAX
#define RINGO_U64_MAX ((u64)0xffffffffffffffffULL)
#endif

#ifndef RINGO_S64_MAX
#define RINGO_S64_MAX ((s64)0x7fffffffffffffffLL)
#endif

#ifndef RINGO_S64_MIN
#define RINGO_S64_MIN ((s64)(-RINGO_S64_MAX - 1LL))
#endif

static inline u32 ringo_sat_add_u32(u32 a, u32 b)
{
	u32 sum = a + b;

	return sum < a ? RINGO_U32_MAX : sum;
}

static inline u32 ringo_sat_sub_u32(u32 a, u32 b)
{
	return a >= b ? (a - b) : 0U;
}

static inline u32 ringo_sat_mul_u32(u32 a, u32 b)
{
	u64 p = (u64)a * (u64)b;

	return p > (u64)RINGO_U32_MAX ? RINGO_U32_MAX : (u32)p;
}

static inline u64 ringo_sat_add_u64(u64 a, u64 b)
{
	u64 sum = a + b;

	return sum < a ? RINGO_U64_MAX : sum;
}

static inline u64 ringo_sat_sub_u64(u64 a, u64 b)
{
	return a >= b ? (a - b) : 0ULL;
}

static inline u64 ringo_sat_mul_u64(u64 a, u64 b)
{
	if (a == 0ULL || b == 0ULL)
		return 0ULL;
	if (a > RINGO_U64_MAX / b)
		return RINGO_U64_MAX;
	return a * b;
}

static inline s64 ringo_sat_add_s64(s64 a, s64 b)
{
	if (b > 0 && a > RINGO_S64_MAX - b)
		return RINGO_S64_MAX;
	if (b < 0 && a < RINGO_S64_MIN - b)
		return RINGO_S64_MIN;
	return a + b;
}

static inline s64 ringo_sat_sub_s64(s64 a, s64 b)
{
	if (b < 0 && a > RINGO_S64_MAX + b)
		return RINGO_S64_MAX;
	if (b > 0 && a < RINGO_S64_MIN + b)
		return RINGO_S64_MIN;
	return a - b;
}

static inline s64 ringo_sat_mul_s64_pos(s64 a, u32 scale_q8)
{
	u64 ua;
	u64 q, r, prod;

	if (a <= 0 || scale_q8 == 0)
		return 0;
	ua = (u64)a;
	q = (ua >> 8) * (u64)scale_q8;
	r = ((ua & 0xffULL) * (u64)scale_q8) >> 8;
	if (q > (u64)RINGO_S64_MAX)
		return RINGO_S64_MAX;
	prod = ringo_sat_add_u64(q, r);
	return prod > (u64)RINGO_S64_MAX ? RINGO_S64_MAX : (s64)prod;
}

/*
 * Computes `((u128)a * b + (1 << 31)) >> 32` using exact 32-bit limb arithmetic,
 * never emitting `__udivti3` or relying on 128-bit compiler types.
 */
static inline u64 ringo_mul_u64_shr32_round(u64 a, u64 b)
{
	u64 a_lo = a & 0xffffffffULL;
	u64 a_hi = a >> 32;
	u64 b_lo = b & 0xffffffffULL;
	u64 b_hi = b >> 32;
	u64 p0 = a_lo * b_lo;
	u64 p1 = a_lo * b_hi;
	u64 p2 = a_hi * b_lo;
	u64 p3 = a_hi * b_hi;
	u64 round_carry = (p0 + 0x80000000ULL) >> 32;

	return (p3 << 32) + p1 + p2 + round_carry;
}

static inline u64 ringo_mul_u64_q8_shr8(u64 v, u32 scale_q8)
{
	return ((v >> 8) * (u64)scale_q8) + (((v & 0xffULL) * (u64)scale_q8) >> 8);
}

/*
 * Computes `min(S64_MAX, ((u128)delta * scale_q8 << shift) >> 8)` cleanly in 64-bit math.
 */
static inline s64 ringo_gpu_scale_shift_ns(u64 delta, u32 scale_q8, u32 shift)
{
	u32 clamped_shift = shift > 12U ? 12U : shift;
	u64 factor = ((u64)scale_q8) << clamped_shift;
	u64 q, r, res;

	if (delta == 0ULL || factor == 0ULL)
		return 0;
	q = delta >> 8;
	r = delta & 0xffULL;
	if (q > (u64)RINGO_S64_MAX / factor)
		return RINGO_S64_MAX;
	res = ringo_sat_add_u64(q * factor, (r * factor) >> 8);
	return res > (u64)RINGO_S64_MAX ? RINGO_S64_MAX : (s64)res;
}

/*
 * Overflow-free EWMA (alpha = 1/4): `((prev * 3 + sample + 2) >> 2)`.
 */
static inline u64 ringo_ewma_u64_alpha4(u64 prev, u64 sample)
{
	u64 rem;

	if (prev == 0ULL)
		return sample;
	rem = ((prev & 3ULL) * 3ULL) + (sample & 3ULL) + 2ULL;
	return ((prev >> 2) * 3ULL) + (sample >> 2) + (rem >> 2);
}

static inline u32 ringo_clz64(u64 v)
{
	if (v == 0ULL)
		return 64U;
	return (u32)__builtin_clzll(v);
}

static inline u32 ringo_popcnt64(u64 v)
{
	return (u32)__builtin_popcountll(v);
}

#endif /* _LINUX_RINGO_CORE_TYPES_H */
