/* SPDX-License-Identifier: GPL-2.0 */
/*
 * Pure, allocation-free C core of Ringo GPU policy, 3-vendor hardware
 * generation arbiter, Intel iGPU (`i915` + `xe`) performance engine, and
 * continuous Lipschitz BORE-GPU fair DRM scheduler.
 */
#ifndef _LINUX_RINGO_GPU_CORE_H
#define _LINUX_RINGO_GPU_CORE_H

#ifdef __KERNEL__
#include <linux/ringo_core_types.h>
#else
#include "ringo_core_types.h"
#endif

#define RINGO_GPU_CORE_VERSION	"4.0.0-ringo4-gpucc"
#define RINGO_GPU_CORE_PROGNAME	"Ringo GPU-C Hybrid Driver & BORE-GPU Scheduler"

#define PCI_VENDOR_AMD		0x1002U
#define PCI_VENDOR_NVIDIA	0x10deU
#define PCI_VENDOR_INTEL	0x8086U

#define AMD_CHIP_IP_DISCOVERY	36U

#define DRM_SCHED_PRIO_INVALID	(-1)
#define DRM_SCHED_PRIO_KERNEL	0
#define DRM_SCHED_PRIO_HIGH	1
#define DRM_SCHED_PRIO_NORMAL	2
#define DRM_SCHED_PRIO_LOW	3
#define DRM_SCHED_PRIO_COUNT	4

static const u32 GPU_VRUNTIME_BASE_SHIFT[DRM_SCHED_PRIO_COUNT] = { 1U, 2U, 4U, 7U };

#define DEFAULT_GPU_SCHED_ENABLE		1U
#define DEFAULT_GPU_BORE_BOOST			1U
#define DEFAULT_GPU_INTERACTIVE_US		4000U
#define DEFAULT_GPU_HEAVY_US			16000U
#define DEFAULT_GPU_INTERACTIVE_BORE_MAX	12U
#define DEFAULT_GPU_STRICT_GEN			0U
#define DEFAULT_GPU_INTEL_ARC_XE		1U
#define DEFAULT_GPU_INTEL_IGPU_BOOST		1U
#define DEFAULT_GPU_NVIDIA_BACKEND		0U
#define DEFAULT_GPU_VRAM_POLICY			1U

#define VRAM_BULK_THRESHOLD_BYTES	(64ULL * 1024ULL * 1024ULL)
#define VRAM_INTERACTIVE_MAX_BYTES	(256ULL * 1024ULL * 1024ULL)
#define UMA_BULK_THRESHOLD_BYTES	(32ULL * 1024ULL * 1024ULL)
#define UMA_INTERACTIVE_MAX_BYTES	(128ULL * 1024ULL * 1024ULL)

#define MAX_TRACKED_GPUS		16U

enum gpu_vram_class {
	GPU_VRAM_NORMAL			= 0,
	GPU_VRAM_INTERACTIVE_PROTECTED	= 1,
	GPU_VRAM_BULK_DEMOTED		= 2,
};

enum gpu_vendor {
	GPU_VENDOR_UNKNOWN	= 0,
	GPU_VENDOR_AMD		= 1,
	GPU_VENDOR_NVIDIA	= 2,
	GPU_VENDOR_INTEL	= 3,
};

enum gpu_backend {
	GPU_BACKEND_NONE		= 0,
	GPU_BACKEND_AMDGPU		= 1,
	GPU_BACKEND_XE			= 2,
	GPU_BACKEND_I915		= 3,
	GPU_BACKEND_NOVA_RS		= 4,
	GPU_BACKEND_NOUVEAU		= 5,
	GPU_BACKEND_NVIDIA_PROPRIETARY	= 6,
};

enum nvidia_backend_mode {
	NVIDIA_MODE_AUTO	= 0,
	NVIDIA_MODE_NOVA	= 1,
	NVIDIA_MODE_NOUVEAU	= 2,
	NVIDIA_MODE_PROPRIETARY	= 3,
};

enum gpu_gen {
	GPU_GEN_UNKNOWN			= 0,
	GPU_GEN_AMD_RDNA3_NAVI31	= 10,
	GPU_GEN_AMD_RDNA3_NAVI32	= 11,
	GPU_GEN_AMD_RDNA3_NAVI33	= 12,
	GPU_GEN_AMD_RDNA3_APU		= 13,
	GPU_GEN_AMD_RDNA35_APU		= 14,
	GPU_GEN_AMD_RDNA3_OTHER		= 15,
	GPU_GEN_AMD_RDNA4_NAVI44	= 16,
	GPU_GEN_AMD_RDNA4_NAVI48	= 17,
	GPU_GEN_AMD_RDNA4_OTHER		= 18,
	GPU_GEN_AMD_RDNA_FUTURE		= 19,
	GPU_GEN_AMD_LEGACY_RAPHAEL_IGPU	= 20,
	GPU_GEN_AMD_LEGACY_RDNA12	= 21,
	GPU_GEN_AMD_LEGACY_GCN_VEGA	= 22,

	GPU_GEN_NVIDIA_AMPERE		= 30,
	GPU_GEN_NVIDIA_HOPPER		= 31,
	GPU_GEN_NVIDIA_ADA		= 32,
	GPU_GEN_NVIDIA_BLACKWELL_GB10X	= 33,
	GPU_GEN_NVIDIA_BLACKWELL_GB20X	= 34,
	GPU_GEN_NVIDIA_FUTURE		= 35,
	GPU_GEN_NVIDIA_LEGACY_TURING	= 36,
	GPU_GEN_NVIDIA_LEGACY_PRE_TURING = 37,

	GPU_GEN_INTEL_ARC_ALCHEMIST_DG2	= 50,
	GPU_GEN_INTEL_ARC_ALCHEMIST_ATSM = 51,
	GPU_GEN_INTEL_ARC_METEOR_LAKE	= 52,
	GPU_GEN_INTEL_ARC_ARROW_LAKE	= 53,
	GPU_GEN_INTEL_ARC_LUNAR_LAKE	= 54,
	GPU_GEN_INTEL_ARC_BATTLEMAGE	= 55,
	GPU_GEN_INTEL_ARC_PANTHER_LAKE	= 56,
	GPU_GEN_INTEL_ARC_NOVA_LAKE	= 57,
	GPU_GEN_INTEL_ARC_CRESCENT_ISLAND = 58,
	GPU_GEN_INTEL_LEGACY_PRE_ARC	= 59,
	GPU_GEN_INTEL_IGPU_GEN95_CFL	= 60,
	GPU_GEN_INTEL_IGPU_GEN11_ICL	= 61,
	GPU_GEN_INTEL_IGPU_GEN12_TGL	= 62,
	GPU_GEN_INTEL_IGPU_GEN12_ADLRPL	= 63,
};

enum probe_decision {
	PROBE_DECISION_ACCEPT_TIER1		= 0,
	PROBE_DECISION_ACCEPT_LEGACY_COMPAT	= 1,
	PROBE_DECISION_YIELD_TO_PREFERRED	= 2,
	PROBE_DECISION_REJECT_LEGACY		= 3,
	PROBE_DECISION_REJECT_BLOCKED		= 4,
};

enum gpu_sched_class {
	GPU_SCHED_NORMAL		= 0,
	GPU_SCHED_INTERACTIVE_BOOST	= 1,
	GPU_SCHED_HEAVY_DAMPENED	= 2,
};

struct gpu_sched_config {
	bool enabled;
	bool bore_boost;
	u32 interactive_us;
	u32 heavy_us;
	u8 interactive_bore_max;
};

struct gpu_device_record {
	bool occupied;
	u16 pci_bdf;
	u16 pci_vendor;
	u16 pci_device;
	u8 vendor;
	u8 generation;
	u8 backend;
	u8 decision;
	u32 hw_id;
};

struct gpu_registry {
	struct gpu_device_record slots[MAX_TRACKED_GPUS];
	u32 count;
};

static inline const char *gpu_vendor_str(u8 v)
{
	switch (v) {
	case GPU_VENDOR_AMD:	return "amd";
	case GPU_VENDOR_NVIDIA:	return "nvidia";
	case GPU_VENDOR_INTEL:	return "intel";
	default:		return "unknown";
	}
}

static inline const char *gpu_backend_str(u8 b)
{
	switch (b) {
	case GPU_BACKEND_AMDGPU:		return "amdgpu+ringo";
	case GPU_BACKEND_XE:			return "xe+ringo";
	case GPU_BACKEND_I915:			return "i915";
	case GPU_BACKEND_NOVA_RS:		return "nova-rs";
	case GPU_BACKEND_NOUVEAU:		return "nouveau+ringo";
	case GPU_BACKEND_NVIDIA_PROPRIETARY:	return "nvidia-open";
	default:				return "none";
	}
}

static inline const char *nvidia_mode_str(u8 m)
{
	switch (m) {
	case NVIDIA_MODE_NOVA:		return "nova";
	case NVIDIA_MODE_NOUVEAU:	return "nouveau";
	case NVIDIA_MODE_PROPRIETARY:	return "proprietary";
	default:			return "auto";
	}
}

static inline const char *gpu_decision_str(u8 d)
{
	switch (d) {
	case PROBE_DECISION_ACCEPT_TIER1:		return "tier1-active";
	case PROBE_DECISION_ACCEPT_LEGACY_COMPAT:	return "legacy-compat";
	case PROBE_DECISION_YIELD_TO_PREFERRED:		return "yielded";
	case PROBE_DECISION_REJECT_LEGACY:		return "rejected-legacy";
	case PROBE_DECISION_REJECT_BLOCKED:		return "blocked";
	default:					return "unknown";
	}
}

static inline const char *gpu_gen_str(u8 g)
{
	switch (g) {
	case GPU_GEN_AMD_RDNA3_NAVI31:		return "amd-rdna3-navi31(rx7900)";
	case GPU_GEN_AMD_RDNA3_NAVI32:		return "amd-rdna3-navi32(rx7800/7700)";
	case GPU_GEN_AMD_RDNA3_NAVI33:		return "amd-rdna3-navi33(rx7600)";
	case GPU_GEN_AMD_RDNA3_APU:		return "amd-rdna3-apu";
	case GPU_GEN_AMD_RDNA35_APU:		return "amd-rdna3.5-apu";
	case GPU_GEN_AMD_RDNA3_OTHER:		return "amd-rdna3-gfx11";
	case GPU_GEN_AMD_RDNA4_NAVI44:		return "amd-rdna4-navi44(rx9060)";
	case GPU_GEN_AMD_RDNA4_NAVI48:		return "amd-rdna4-navi48(rx9070)";
	case GPU_GEN_AMD_RDNA4_OTHER:		return "amd-rdna4-gfx12";
	case GPU_GEN_AMD_RDNA_FUTURE:		return "amd-rdna-next";
	case GPU_GEN_AMD_LEGACY_RAPHAEL_IGPU:	return "amd-legacy-raphael-igpu";
	case GPU_GEN_AMD_LEGACY_RDNA12:		return "amd-legacy-rdna1/2";
	case GPU_GEN_AMD_LEGACY_GCN_VEGA:	return "amd-legacy-gcn/vega";
	case GPU_GEN_NVIDIA_AMPERE:		return "nvidia-ampere(rtx3000)";
	case GPU_GEN_NVIDIA_HOPPER:		return "nvidia-hopper";
	case GPU_GEN_NVIDIA_ADA:		return "nvidia-ada(rtx4000)";
	case GPU_GEN_NVIDIA_BLACKWELL_GB10X:	return "nvidia-blackwell-gb10x";
	case GPU_GEN_NVIDIA_BLACKWELL_GB20X:	return "nvidia-blackwell(rtx5000)";
	case GPU_GEN_NVIDIA_FUTURE:		return "nvidia-gsp-next";
	case GPU_GEN_NVIDIA_LEGACY_TURING:	return "nvidia-legacy-turing(rtx2000)";
	case GPU_GEN_NVIDIA_LEGACY_PRE_TURING:	return "nvidia-legacy-pre-turing";
	case GPU_GEN_INTEL_ARC_ALCHEMIST_DG2:	return "intel-arc-alchemist(dg2)";
	case GPU_GEN_INTEL_ARC_ALCHEMIST_ATSM:	return "intel-arc-alchemist(ats-m)";
	case GPU_GEN_INTEL_ARC_METEOR_LAKE:	return "intel-arc-meteor-lake";
	case GPU_GEN_INTEL_ARC_ARROW_LAKE:	return "intel-arc-arrow-lake";
	case GPU_GEN_INTEL_ARC_LUNAR_LAKE:	return "intel-arc-lunar-lake";
	case GPU_GEN_INTEL_ARC_BATTLEMAGE:	return "intel-arc-battlemage(bmg)";
	case GPU_GEN_INTEL_ARC_PANTHER_LAKE:	return "intel-arc-panther-lake";
	case GPU_GEN_INTEL_ARC_NOVA_LAKE:	return "intel-arc-nova-lake";
	case GPU_GEN_INTEL_ARC_CRESCENT_ISLAND:	return "intel-arc-crescent-island";
	case GPU_GEN_INTEL_LEGACY_PRE_ARC:	return "intel-legacy-pre-arc";
	case GPU_GEN_INTEL_IGPU_GEN95_CFL:	return "intel-igpu-gen9.5(kbl-r/cfl/whl/cml)";
	case GPU_GEN_INTEL_IGPU_GEN11_ICL:	return "intel-igpu-gen11(icl/ehl/jsl)";
	case GPU_GEN_INTEL_IGPU_GEN12_TGL:	return "intel-igpu-gen12(tgl/rkl)";
	case GPU_GEN_INTEL_IGPU_GEN12_ADLRPL:	return "intel-igpu-gen12(adl/rpl)";
	default:				return "unknown";
	}
}

static inline u8 calc_vram_bo_priority_ex(bool is_kernel_bo,
					  bool is_discardable,
					  bool is_vram_domain,
					  u64 size_bytes,
					  u8 score,
					  bool cfg_enabled,
					  u8 interactive_max,
					  bool is_igpu,
					  u8 *class_out)
{
	u64 inter_max_bytes, bulk_min_bytes;

	if (is_kernel_bo) {
		if (class_out)
			*class_out = GPU_VRAM_NORMAL;
		return 2U;
	}
	if (is_discardable) {
		if (class_out)
			*class_out = GPU_VRAM_BULK_DEMOTED;
		return 0U;
	}
	if (!cfg_enabled || !is_vram_domain) {
		if (class_out)
			*class_out = GPU_VRAM_NORMAL;
		return 1U;
	}
	inter_max_bytes = is_igpu ? UMA_INTERACTIVE_MAX_BYTES : VRAM_INTERACTIVE_MAX_BYTES;
	bulk_min_bytes = is_igpu ? UMA_BULK_THRESHOLD_BYTES : VRAM_BULK_THRESHOLD_BYTES;
	if (score <= interactive_max && size_bytes < inter_max_bytes) {
		if (class_out)
			*class_out = GPU_VRAM_INTERACTIVE_PROTECTED;
		return 2U;
	}
	if (size_bytes >= bulk_min_bytes && score >= 20U) {
		if (class_out)
			*class_out = GPU_VRAM_BULK_DEMOTED;
		return 0U;
	}
	if (class_out)
		*class_out = GPU_VRAM_NORMAL;
	return 1U;
}

static inline u8 calc_vram_bo_priority(bool is_kernel_bo,
				       bool is_discardable,
				       bool is_vram_domain,
				       u64 size_bytes,
				       u8 score,
				       bool cfg_enabled,
				       u8 interactive_max,
				       u8 *class_out)
{
	return calc_vram_bo_priority_ex(is_kernel_bo, is_discardable,
					 is_vram_domain, size_bytes, score,
					 cfg_enabled, interactive_max, false,
					 class_out);
}

static inline bool gpu_gen_is_intel_arc(u8 gen)
{
	return gen >= GPU_GEN_INTEL_ARC_ALCHEMIST_DG2 &&
	       gen <= GPU_GEN_INTEL_ARC_CRESCENT_ISLAND;
}

static inline bool gpu_gen_is_intel_igpu(u8 gen)
{
	return (gen >= GPU_GEN_INTEL_IGPU_GEN95_CFL &&
		gen <= GPU_GEN_INTEL_IGPU_GEN12_ADLRPL) ||
	       gen == GPU_GEN_INTEL_ARC_METEOR_LAKE ||
	       gen == GPU_GEN_INTEL_ARC_ARROW_LAKE ||
	       gen == GPU_GEN_INTEL_ARC_LUNAR_LAKE ||
	       gen == GPU_GEN_INTEL_ARC_PANTHER_LAKE ||
	       gen == GPU_GEN_INTEL_ARC_NOVA_LAKE;
}

static inline bool gpu_gen_is_tier1_target(u8 gen)
{
	if (gen >= GPU_GEN_AMD_RDNA3_NAVI31 && gen <= GPU_GEN_AMD_RDNA_FUTURE)
		return true;
	if (gen >= GPU_GEN_NVIDIA_AMPERE && gen <= GPU_GEN_NVIDIA_FUTURE)
		return true;
	if (gpu_gen_is_intel_arc(gen))
		return true;
	if (gen >= GPU_GEN_INTEL_IGPU_GEN95_CFL && gen <= GPU_GEN_INTEL_IGPU_GEN12_ADLRPL)
		return true;
	return false;
}

static inline bool gpu_decision_allows_probe(u8 decision)
{
	return decision == PROBE_DECISION_ACCEPT_TIER1 ||
	       decision == PROBE_DECISION_ACCEPT_LEGACY_COMPAT;
}

/* ---- 1. AMD Radeon RX 7000+ Classifier --------------------------------- */

static inline u8 gpu_amd_ip_major(u32 ip_ver) { return (u8)((ip_ver >> 24) & 0xffU); }
static inline u8 gpu_amd_ip_minor(u32 ip_ver) { return (u8)((ip_ver >> 16) & 0xffU); }
static inline u8 gpu_amd_ip_rev(u32 ip_ver) { return (u8)((ip_ver >> 8) & 0xffU); }

static inline u32 gpu_amd_ip_version(u8 major, u8 minor, u8 rev)
{
	return (((u32)major) << 24) | (((u32)minor) << 16) | (((u32)rev) << 8);
}

static inline u8 decide_amd_pre_discovery(u32 asic_type, bool strict_gen)
{
	if (asic_type >= AMD_CHIP_IP_DISCOVERY)
		return PROBE_DECISION_ACCEPT_TIER1;
	return strict_gen ? PROBE_DECISION_REJECT_LEGACY : PROBE_DECISION_ACCEPT_LEGACY_COMPAT;
}

static inline u8 classify_amd_gc_ip(u32 gc_ip_ver, bool is_apu)
{
	u8 major = gpu_amd_ip_major(gc_ip_ver);
	u8 minor = gpu_amd_ip_minor(gc_ip_ver);
	u8 rev = gpu_amd_ip_rev(gc_ip_ver);

	if (major == 11U) {
		if (minor == 0U && rev == 0U)
			return GPU_GEN_AMD_RDNA3_NAVI31;
		if (minor == 0U && rev == 2U)
			return GPU_GEN_AMD_RDNA3_NAVI33;
		if (minor == 0U && rev == 3U)
			return GPU_GEN_AMD_RDNA3_NAVI32;
		if (minor == 0U && (rev == 1U || rev == 4U))
			return GPU_GEN_AMD_RDNA3_APU;
		if (minor == 5U || minor == 7U)
			return GPU_GEN_AMD_RDNA35_APU;
		return GPU_GEN_AMD_RDNA3_OTHER;
	}
	if (major == 12U) {
		if (minor == 0U && rev == 0U)
			return GPU_GEN_AMD_RDNA4_NAVI44;
		if (minor == 0U && rev == 1U)
			return GPU_GEN_AMD_RDNA4_NAVI48;
		return GPU_GEN_AMD_RDNA4_OTHER;
	}
	if (major >= 13U)
		return GPU_GEN_AMD_RDNA_FUTURE;
	if (major == 10U) {
		if (minor == 3U && rev == 6U && is_apu)
			return GPU_GEN_AMD_LEGACY_RAPHAEL_IGPU;
		return GPU_GEN_AMD_LEGACY_RDNA12;
	}
	if (major >= 1U && major <= 9U)
		return GPU_GEN_AMD_LEGACY_GCN_VEGA;
	return GPU_GEN_UNKNOWN;
}

static inline void decide_amd_discovery(u32 gc_ip_ver, bool is_apu, bool strict_gen,
					u8 *gen_out, u8 *decision_out)
{
	u8 gen = classify_amd_gc_ip(gc_ip_ver, is_apu);
	u8 dec;

	if (gpu_gen_is_tier1_target(gen))
		dec = PROBE_DECISION_ACCEPT_TIER1;
	else
		dec = strict_gen ? PROBE_DECISION_REJECT_LEGACY
				 : PROBE_DECISION_ACCEPT_LEGACY_COMPAT;
	*gen_out = gen;
	*decision_out = dec;
}

/* ---- 2. NVIDIA GeForce RTX 3000+ Classifier & Arbiter ------------------ */

static inline u32 normalize_nvidia_arch(u32 arch_or_chip)
{
	return arch_or_chip >= 0x100U ? (arch_or_chip >> 4) : arch_or_chip;
}

static inline u8 classify_nvidia_arch(u32 arch_or_chip)
{
	u32 arch;

	if (arch_or_chip == 0U)
		return GPU_GEN_UNKNOWN;
	arch = normalize_nvidia_arch(arch_or_chip);
	if (arch == 0x17U)
		return GPU_GEN_NVIDIA_AMPERE;
	if (arch == 0x18U)
		return GPU_GEN_NVIDIA_HOPPER;
	if (arch == 0x19U)
		return GPU_GEN_NVIDIA_ADA;
	if (arch == 0x1aU)
		return GPU_GEN_NVIDIA_BLACKWELL_GB10X;
	if (arch == 0x1bU)
		return GPU_GEN_NVIDIA_BLACKWELL_GB20X;
	if (arch >= 0x1cU && arch <= 0xffU)
		return GPU_GEN_NVIDIA_FUTURE;
	if (arch == 0x16U)
		return GPU_GEN_NVIDIA_LEGACY_TURING;
	return GPU_GEN_NVIDIA_LEGACY_PRE_TURING;
}

static inline bool is_nvidia_rtx3000_plus(u32 arch_or_chip)
{
	return gpu_gen_is_tier1_target(classify_nvidia_arch(arch_or_chip));
}

static inline u8 decide_nvidia_nova_early_probe(u8 backend_mode)
{
	return backend_mode == NVIDIA_MODE_NOVA
		? PROBE_DECISION_ACCEPT_TIER1
		: PROBE_DECISION_YIELD_TO_PREFERRED;
}

static inline void decide_nvidia_nova_chipset(u32 chipset, u32 arch, bool strict_gen,
					      u8 *gen_out, u8 *decision_out)
{
	u32 key = arch != 0U ? arch : chipset;
	u8 gen = classify_nvidia_arch(key);
	u8 dec;

	if (gpu_gen_is_tier1_target(gen))
		dec = PROBE_DECISION_ACCEPT_TIER1;
	else if (gen == GPU_GEN_NVIDIA_LEGACY_TURING && !strict_gen)
		dec = PROBE_DECISION_ACCEPT_LEGACY_COMPAT;
	else
		dec = PROBE_DECISION_REJECT_LEGACY;
	*gen_out = gen;
	*decision_out = dec;
}

static inline void decide_nvidia_nouveau_probe(u32 card_type, u8 backend_mode,
					       bool strict_gen,
					       u8 *gen_out, u8 *decision_out)
{
	u8 gen = classify_nvidia_arch(card_type);
	u8 dec;

	if (backend_mode == NVIDIA_MODE_PROPRIETARY) {
		dec = PROBE_DECISION_YIELD_TO_PREFERRED;
	} else if (backend_mode == NVIDIA_MODE_NOVA && gpu_gen_is_tier1_target(gen)) {
		dec = PROBE_DECISION_YIELD_TO_PREFERRED;
	} else if (gpu_gen_is_tier1_target(gen)) {
		dec = PROBE_DECISION_ACCEPT_TIER1;
	} else {
		dec = strict_gen ? PROBE_DECISION_REJECT_LEGACY
				 : PROBE_DECISION_ACCEPT_LEGACY_COMPAT;
	}
	*gen_out = gen;
	*decision_out = dec;
}

/* ---- 3. Intel Arc Full-Lineup & Win11 iGPU Classifier ------------------ */

static inline u8 classify_intel_pci_id(u16 d)
{
	/* Intel Arc Alchemist discrete (DG2-G10 / G11 / G12) */
	if ((d >= 0x5690U && d <= 0x5697U) ||
	    (d >= 0x56a0U && d <= 0x56a6U) ||
	    (d >= 0x56b0U && d <= 0x56b3U) ||
	    (d >= 0x56baU && d <= 0x56bfU))
		return GPU_GEN_INTEL_ARC_ALCHEMIST_DG2;

	/* Intel Data Center GPU Flex (Alchemist ATS-M) */
	if (d >= 0x56c0U && d <= 0x56c2U)
		return GPU_GEN_INTEL_ARC_ALCHEMIST_ATSM;

	/* Meteor Lake */
	if (d == 0x7d40U || d == 0x7d45U || d == 0x7d55U || d == 0x7d60U || d == 0x7dd5U)
		return GPU_GEN_INTEL_ARC_METEOR_LAKE;

	/* Arrow Lake */
	if (d == 0x7d41U || d == 0x7d51U || d == 0x7d67U || d == 0x7dd1U || d == 0xb640U)
		return GPU_GEN_INTEL_ARC_ARROW_LAKE;

	/* Lunar Lake */
	if (d == 0x6420U || d == 0x64a0U || d == 0x64b0U)
		return GPU_GEN_INTEL_ARC_LUNAR_LAKE;

	/* Battlemage discrete */
	if (d == 0xe202U || d == 0xe209U ||
	    (d >= 0xe20bU && d <= 0xe20dU) ||
	    (d >= 0xe210U && d <= 0xe212U) ||
	    d == 0xe216U ||
	    (d >= 0xe220U && d <= 0xe223U))
		return GPU_GEN_INTEL_ARC_BATTLEMAGE;

	/* Panther Lake / Wildcat Lake */
	if ((d >= 0xb080U && d <= 0xb087U) ||
	    d == 0xb08fU || d == 0xb090U ||
	    (d >= 0xb0a0U && d <= 0xb0a1U) ||
	    d == 0xb0b0U ||
	    (d >= 0xfd80U && d <= 0xfd81U))
		return GPU_GEN_INTEL_ARC_PANTHER_LAKE;

	/* Nova Lake */
	if ((d >= 0xd740U && d <= 0xd743U) ||
	    d == 0xd745U ||
	    (d >= 0xd74aU && d <= 0xd74bU) ||
	    (d >= 0xd750U && d <= 0xd754U))
		return GPU_GEN_INTEL_ARC_NOVA_LAKE;

	/* Crescent Island */
	if (d >= 0x674cU && d <= 0x6750U)
		return GPU_GEN_INTEL_ARC_CRESCENT_ISLAND;

	/* Intel Gen12.x Alder Lake & Raptor Lake */
	if (d == 0x4626U || d == 0x4628U || d == 0x462aU ||
	    (d >= 0x4680U && d <= 0x46d4U) ||
	    (d >= 0xa720U && d <= 0xa721U) ||
	    (d >= 0xa780U && d <= 0xa78bU) ||
	    (d >= 0xa7a0U && d <= 0xa7a1U) ||
	    (d >= 0xa7a8U && d <= 0xa7adU))
		return GPU_GEN_INTEL_IGPU_GEN12_ADLRPL;

	/* Intel Gen12 Tiger Lake & Rocket Lake */
	if (d == 0x9a40U || d == 0x9a49U || d == 0x9a59U || d == 0x9a60U ||
	    d == 0x9a68U || d == 0x9a70U || d == 0x9a78U || d == 0x9ac0U ||
	    d == 0x9ac9U || d == 0x9ad9U || d == 0x9af8U || d == 0x4c80U ||
	    (d >= 0x4c8aU && d <= 0x4c8cU) ||
	    d == 0x4c90U || d == 0x4c9aU)
		return GPU_GEN_INTEL_IGPU_GEN12_TGL;

	/* Intel Gen11 Ice Lake / Elkhart Lake / Jasper Lake */
	if ((d >= 0x8a50U && d <= 0x8a5dU) ||
	    (d >= 0x8a70U && d <= 0x8a71U) ||
	    d == 0x4541U || d == 0x4551U || d == 0x4555U || d == 0x4557U ||
	    (d >= 0x4570U && d <= 0x4571U) ||
	    d == 0x4e51U || d == 0x4e55U || d == 0x4e57U || d == 0x4e61U || d == 0x4e71U)
		return GPU_GEN_INTEL_IGPU_GEN11_ICL;

	/* Intel Gen9.5 Kaby Lake-R / Coffee Lake / Whiskey Lake / Comet Lake */
	if ((d >= 0x5912U && d <= 0x591eU) ||
	    d == 0x87c0U || d == 0x87caU ||
	    (d >= 0x3e90U && d <= 0x3e9cU) ||
	    (d >= 0x3ea0U && d <= 0x3ea9U) ||
	    d == 0x9b21U || d == 0x9b41U || d == 0x9ba2U ||
	    (d >= 0x9ba4U && d <= 0x9ba5U) ||
	    d == 0x9ba8U || d == 0x9baaU || d == 0x9bacU || d == 0x9bc2U ||
	    (d >= 0x9bc4U && d <= 0x9bc6U) ||
	    d == 0x9bc8U || d == 0x9bcaU || d == 0x9bccU || d == 0x9be6U || d == 0x9bf6U)
		return GPU_GEN_INTEL_IGPU_GEN95_CFL;

	return GPU_GEN_INTEL_LEGACY_PRE_ARC;
}

static inline bool is_intel_arc_pci_id(u16 d)
{
	return gpu_gen_is_intel_arc(classify_intel_pci_id(d));
}

static inline bool is_intel_igpu_pci_id(u16 d)
{
	return gpu_gen_is_intel_igpu(classify_intel_pci_id(d));
}

static inline void decide_intel_xe_probe(u16 device_id,
					 bool require_force_probe,
					 bool id_forced,
					 bool id_blocked,
					 bool intel_arc_xe_unified,
					 bool strict_gen,
					 u8 *gen_out,
					 u8 *decision_out)
{
	u8 gen = classify_intel_pci_id(device_id);
	u8 dec;

	if (id_blocked) {
		dec = PROBE_DECISION_REJECT_BLOCKED;
	} else if (gpu_gen_is_intel_arc(gen)) {
		if (intel_arc_xe_unified || !require_force_probe || id_forced)
			dec = PROBE_DECISION_ACCEPT_TIER1;
		else
			dec = PROBE_DECISION_YIELD_TO_PREFERRED;
	} else if (gpu_gen_is_intel_igpu(gen)) {
		if (id_forced)
			dec = PROBE_DECISION_ACCEPT_TIER1;
		else if (require_force_probe)
			dec = PROBE_DECISION_YIELD_TO_PREFERRED;
		else
			dec = PROBE_DECISION_ACCEPT_TIER1;
	} else if (strict_gen && !id_forced) {
		dec = PROBE_DECISION_REJECT_LEGACY;
	} else if (require_force_probe && !id_forced) {
		dec = PROBE_DECISION_YIELD_TO_PREFERRED;
	} else {
		dec = PROBE_DECISION_ACCEPT_LEGACY_COMPAT;
	}
	*gen_out = gen;
	*decision_out = dec;
}

static inline void decide_intel_i915_probe(u16 device_id,
					   bool id_forced,
					   bool intel_arc_xe_unified,
					   bool strict_gen,
					   u8 *gen_out,
					   u8 *decision_out)
{
	u8 gen = classify_intel_pci_id(device_id);
	u8 dec;

	if (gpu_gen_is_intel_arc(gen)) {
		if (intel_arc_xe_unified && !id_forced)
			dec = PROBE_DECISION_YIELD_TO_PREFERRED;
		else
			dec = PROBE_DECISION_ACCEPT_TIER1;
	} else if (gpu_gen_is_intel_igpu(gen)) {
		dec = PROBE_DECISION_ACCEPT_TIER1;
	} else if (strict_gen && !id_forced) {
		dec = PROBE_DECISION_REJECT_LEGACY;
	} else {
		dec = PROBE_DECISION_ACCEPT_LEGACY_COMPAT;
	}
	*gen_out = gen;
	*decision_out = dec;
}

/* ---- 4. Continuous Lipschitz BORE-GPU Fair DRM Scheduler --------------- */

static inline struct gpu_sched_config gpu_sched_default_config(void)
{
	struct gpu_sched_config cfg = {
		.enabled = DEFAULT_GPU_SCHED_ENABLE != 0U,
		.bore_boost = DEFAULT_GPU_BORE_BOOST != 0U,
		.interactive_us = DEFAULT_GPU_INTERACTIVE_US,
		.heavy_us = DEFAULT_GPU_HEAVY_US,
		.interactive_bore_max = DEFAULT_GPU_INTERACTIVE_BORE_MAX,
	};
	return cfg;
}

static inline u32 clamp_drm_prio(s32 prio)
{
	if (prio <= DRM_SCHED_PRIO_KERNEL)
		return 0U;
	if (prio >= DRM_SCHED_PRIO_LOW)
		return DRM_SCHED_PRIO_COUNT - 1U;
	return (u32)prio;
}

static inline u32 base_vruntime_shift(s32 prio)
{
	return GPU_VRUNTIME_BASE_SHIFT[clamp_drm_prio(prio)];
}

static inline void calc_gpu_vruntime_scale_q8(s32 prio, u64 avg_us, u64 sched_avg_us,
					      u8 score, const struct gpu_sched_config *cfg,
					      u32 *shift_out, u32 *scale_out, u8 *class_out)
{
	u32 base = base_vruntime_shift(prio);
	u64 inter_us, heavy_us, eff_avg, span;
	u32 dur_scale, scale_q8;
	u8 cls;

	if (!cfg->enabled || prio <= DRM_SCHED_PRIO_KERNEL) {
		*shift_out = base;
		*scale_out = 256U;
		*class_out = GPU_SCHED_NORMAL;
		return;
	}

	inter_us = (u64)cfg->interactive_us;
	heavy_us = ((u64)cfg->heavy_us > inter_us) ? (u64)cfg->heavy_us : (inter_us + 1ULL);
	eff_avg = (sched_avg_us > 0ULL && avg_us < (sched_avg_us >> 1) && avg_us > inter_us)
		? inter_us : avg_us;
	span = heavy_us - inter_us;

	if (eff_avg <= inter_us) {
		dur_scale = 128U;
	} else if (eff_avg >= heavy_us) {
		dur_scale = 512U;
	} else {
		u64 delta = eff_avg - inter_us;

		/* Avoid overflow if delta * 384 could wrap (though span <= U32_MAX). */
		dur_scale = 128U + (u32)((delta * 384ULL) / span);
	}

	if (cfg->bore_boost) {
		u32 s = score > 39U ? 39U : (u32)score;
		u32 inter_max = cfg->interactive_bore_max > 39U
			? 39U : (u32)cfg->interactive_bore_max;
		u32 bore_scale, blended;

		if (s <= inter_max) {
			bore_scale = 128U + ((s * 128U) / (inter_max + 1U));
		} else {
			u32 tail = 39U - inter_max;

			bore_scale = tail == 0U
				? 512U
				: (256U + (((s - inter_max) * 256U) / tail));
		}
		blended = (dur_scale * 3U + bore_scale * 2U + 2U) / 5U;
		if (prio < DRM_SCHED_PRIO_NORMAL && blended > 256U)
			scale_q8 = 256U;
		else if (blended < 128U)
			scale_q8 = 128U;
		else if (blended > 512U)
			scale_q8 = 512U;
		else
			scale_q8 = blended;
	} else if (prio < DRM_SCHED_PRIO_NORMAL && dur_scale > 256U) {
		scale_q8 = 256U;
	} else {
		scale_q8 = dur_scale;
	}

	if (scale_q8 <= 208U)
		cls = GPU_SCHED_INTERACTIVE_BOOST;
	else if (prio >= DRM_SCHED_PRIO_NORMAL && scale_q8 >= 320U)
		cls = GPU_SCHED_HEAVY_DAMPENED;
	else
		cls = GPU_SCHED_NORMAL;

	*shift_out = base;
	*scale_out = scale_q8;
	*class_out = cls;
}

static inline s64 gpu_sched_save_vruntime(s64 vruntime_ns, s64 min_vruntime_ns)
{
	if (min_vruntime_ns != 0 && vruntime_ns > min_vruntime_ns)
		return ringo_sat_sub_s64(vruntime_ns, min_vruntime_ns);
	return 0;
}

static inline s64 gpu_sched_restore_vruntime(s64 saved_vruntime_ns,
					     s64 min_vruntime_ns,
					     s32 prio,
					     s32 rq_prio,
					     u64 avg_us,
					     u64 sched_avg_us,
					     u8 score,
					     const struct gpu_sched_config *cfg,
					     u8 *class_out)
{
	u32 shift = 0, scale_q8 = 256U;
	u8 cls = GPU_SCHED_NORMAL;
	s64 rel = saved_vruntime_ns;

	calc_gpu_vruntime_scale_q8(prio, avg_us, sched_avg_us, score, cfg,
				   &shift, &scale_q8, &cls);

	if (rel == 0 && rq_prio != DRM_SCHED_PRIO_INVALID) {
		if (prio > rq_prio) {
			u64 sum_us = ringo_sat_add_u64(1ULL,
					ringo_sat_add_u64(avg_us, sched_avg_us));
			u32 clamped_shift = shift > 12U ? 12U : shift;
			s64 scaled_us = ringo_gpu_scale_shift_ns(sum_us, scale_q8, clamped_shift);
			u64 ns_val = ringo_sat_mul_u64((u64)scaled_us, 1000ULL);

			rel = ns_val > (u64)RINGO_S64_MAX ? RINGO_S64_MAX : (s64)ns_val;
		} else if (prio < rq_prio) {
			s64 diff = (s64)rq_prio - (s64)prio;

			rel = -diff;
		} else {
			if (cls == GPU_SCHED_INTERACTIVE_BOOST)
				rel = -2;
			else if (cls == GPU_SCHED_HEAVY_DAMPENED)
				rel = 2;
			else
				rel = (avg_us <= sched_avg_us) ? -1 : 1;
		}
	} else if (rel > 0 && cls == GPU_SCHED_INTERACTIVE_BOOST) {
		rel = ringo_sat_mul_s64_pos(rel, scale_q8);
	}

	if (class_out)
		*class_out = cls;
	return ringo_sat_add_s64(min_vruntime_ns, rel);
}

static inline s64 gpu_sched_update_vruntime(s64 cur_vruntime_ns,
					    s64 delta_ns,
					    s32 prio,
					    u64 avg_us,
					    u64 sched_avg_us,
					    u8 score,
					    const struct gpu_sched_config *cfg,
					    u8 *class_out)
{
	u32 shift = 0, scale_q8 = 256U;
	u8 cls = GPU_SCHED_NORMAL;
	s64 scaled;

	calc_gpu_vruntime_scale_q8(prio, avg_us, sched_avg_us, score, cfg,
				   &shift, &scale_q8, &cls);
	if (class_out)
		*class_out = cls;
	if (delta_ns <= 0)
		return cur_vruntime_ns;

	scaled = ringo_gpu_scale_shift_ns((u64)delta_ns, scale_q8, shift);
	return ringo_sat_add_s64(cur_vruntime_ns, scaled);
}

/* ---- 4b. Intel Integrated GPU (`i915` & `xe`) Performance Policies ----- */

static inline s32 calc_intel_i915_priority(s32 base_prio, u8 score,
					   u8 interactive_max,
					   bool igpu_boost_enabled,
					   bool *was_boosted_out)
{
	if (was_boosted_out)
		*was_boosted_out = false;
	if (!igpu_boost_enabled || base_prio != 0)
		return base_prio;
	if (score <= interactive_max) {
		s32 denom = interactive_max == 0U ? 1 : (s32)interactive_max;
		s32 bonus = 64 + (((s32)(interactive_max - score) * 192) / denom);

		if (bonus > 256)
			bonus = 256;
		if (was_boosted_out)
			*was_boosted_out = true;
		return bonus;
	}
	if (score >= 22U) {
		s32 penalty = 64 + (((s32)(score - 22U) * 192) / 17);

		if (penalty > 256)
			penalty = 256;
		return -penalty;
	}
	return 0;
}

static inline u64 calc_intel_i915_busywait_ns(u64 base_ns, u8 score,
					      u8 interactive_max,
					      bool igpu_boost_enabled)
{
	if (!igpu_boost_enabled || base_ns == 0ULL)
		return base_ns;
	if (score <= interactive_max) {
		u64 doubled = ringo_sat_mul_u64(base_ns, 2ULL);

		return doubled > 24000ULL ? 24000ULL : doubled;
	}
	if (score >= 22U)
		return base_ns >> 1;
	return base_ns;
}

static inline bool should_intel_i915_waitboost(u8 score, u8 interactive_max,
					       bool already_started,
					       bool igpu_boost_enabled)
{
	if (!already_started)
		return true;
	return igpu_boost_enabled && score <= interactive_max;
}

static inline void calc_intel_rps_thresholds(bool is_igpu, bool igpu_boost_enabled,
					     u8 *up_out, u8 *down_out)
{
	if (is_igpu && igpu_boost_enabled) {
		*up_out = 75U;
		*down_out = 55U;
	} else {
		*up_out = 95U;
		*down_out = 85U;
	}
}

static inline void calc_intel_rps_ei_us(bool is_igpu, s32 power_mode,
					bool igpu_boost_enabled,
					u32 *ei_up_out, u32 *ei_down_out)
{
	if (!is_igpu || !igpu_boost_enabled) {
		*ei_up_out = power_mode == 0 ? 16000U : (power_mode == 1 ? 13000U : 10000U);
		*ei_down_out = 32000U;
		return;
	}
	*ei_up_out = power_mode == 0 ? 10000U : (power_mode == 1 ? 7500U : 5000U);
	*ei_down_out = 32000U;
}

static inline u32 calc_intel_llc_ring_freq(u32 gpu_freq, u32 min_ring_freq,
					   u32 max_gpu_freq, u32 max_ia_mhz,
					   bool igpu_boost_enabled)
{
	u32 base = gpu_freq >= min_ring_freq ? gpu_freq : min_ring_freq;
	u32 boosted, candidate, ia_cap, hard_cap;

	if (!igpu_boost_enabled)
		return base;
	boosted = ringo_sat_add_u32(gpu_freq, gpu_freq >> 3);
	candidate = boosted >= min_ring_freq ? boosted : min_ring_freq;
	ia_cap = max_ia_mhz >= 100U ? (max_ia_mhz / 50U) : max_gpu_freq;
	hard_cap = max_gpu_freq >= ia_cap ? max_gpu_freq : ia_cap;
	if (hard_cap > 0U && candidate > hard_cap)
		return hard_cap;
	return candidate;
}

static inline bool should_intel_xe_low_latency(u8 score, u8 interactive_max,
					       bool is_render_or_media,
					       bool is_igpu, bool igpu_boost_enabled)
{
	return igpu_boost_enabled && is_igpu && is_render_or_media && score <= interactive_max;
}

static inline void calc_intel_xe_queue_policy(bool is_igpu, bool is_compute,
					      bool is_low_latency,
					      u32 cur_timeslice_us,
					      u32 cur_preempt_us,
					      bool igpu_boost_enabled,
					      u32 *timeslice_out,
					      u32 *preempt_out)
{
	u32 new_ts, target_pt, new_pt;

	if (!igpu_boost_enabled || !is_igpu) {
		*timeslice_out = cur_timeslice_us;
		*preempt_out = cur_preempt_us;
		return;
	}
	if (is_low_latency && cur_timeslice_us > 1000U)
		new_ts = 1000U;
	else
		new_ts = cur_timeslice_us;

	target_pt = is_compute ? 250000U : (is_low_latency ? 50000U : 100000U);
	new_pt = (cur_preempt_us == 0U || cur_preempt_us > target_pt) ? target_pt : cur_preempt_us;
	*timeslice_out = new_ts;
	*preempt_out = new_pt;
}

/* ---- 5. Fixed-Size Probed GPU Registry --------------------------------- */

static inline void gpu_registry_init(struct gpu_registry *reg)
{
	u32 i;

	reg->count = 0U;
	for (i = 0U; i < MAX_TRACKED_GPUS; i++) {
		reg->slots[i].occupied = false;
		reg->slots[i].pci_bdf = 0U;
		reg->slots[i].pci_vendor = 0U;
		reg->slots[i].pci_device = 0U;
		reg->slots[i].vendor = GPU_VENDOR_UNKNOWN;
		reg->slots[i].generation = GPU_GEN_UNKNOWN;
		reg->slots[i].backend = GPU_BACKEND_NONE;
		reg->slots[i].decision = PROBE_DECISION_REJECT_LEGACY;
		reg->slots[i].hw_id = 0U;
	}
}

static inline s32 gpu_registry_upsert(struct gpu_registry *reg,
				      struct gpu_device_record rec)
{
	u32 i;

	rec.occupied = true;
	for (i = 0U; i < reg->count; i++) {
		const struct gpu_device_record *cur = &reg->slots[i];

		if (cur->occupied &&
		    cur->pci_bdf == rec.pci_bdf &&
		    cur->pci_vendor == rec.pci_vendor &&
		    cur->pci_device == rec.pci_device) {
			reg->slots[i] = rec;
			return (s32)i;
		}
	}
	if (reg->count >= MAX_TRACKED_GPUS)
		return -1;
	i = reg->count;
	reg->slots[i] = rec;
	reg->count++;
	return (s32)i;
}

static inline const struct gpu_device_record *gpu_registry_get(const struct gpu_registry *reg,
							       u32 idx)
{
	if (idx < reg->count && reg->slots[idx].occupied)
		return &reg->slots[idx];
	return NULL;
}

#endif /* _LINUX_RINGO_GPU_CORE_H */
