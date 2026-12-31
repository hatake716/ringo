// SPDX-License-Identifier: GPL-2.0
/*
 * Ringo GPU-C — pure C in-kernel GPU generation arbiter, unified backend router,
 * Intel iGPU (`i915` + `xe`) performance engine, and continuous BORE-GPU
 * burst-aware fair DRM scheduler for Ringo Kernel v4 (`7.4.0-ringo4-gpucc`).
 */
#include <linux/atomic.h>
#include <linux/cache.h>
#include <linux/kernel.h>
#include <linux/printk.h>
#include <linux/ringo_gpu.h>
#ifdef CONFIG_RINGO_POWER_RS
#include <linux/ringo_power.h>
#endif
#include <linux/smp.h>
#include "ringo_gpu_core.h"

#ifdef CONFIG_RINGO_GPU_RS

u8  ringo_gpu_sched_enable		= DEFAULT_GPU_SCHED_ENABLE;
u8  ringo_gpu_bore_boost		= DEFAULT_GPU_BORE_BOOST;
u32 ringo_gpu_interactive_us		= DEFAULT_GPU_INTERACTIVE_US;
u32 ringo_gpu_heavy_us			= DEFAULT_GPU_HEAVY_US;
u8  ringo_gpu_interactive_bore_max	= DEFAULT_GPU_INTERACTIVE_BORE_MAX;
u8  ringo_gpu_strict_gen		= DEFAULT_GPU_STRICT_GEN;
u8  ringo_gpu_intel_arc_xe		= DEFAULT_GPU_INTEL_ARC_XE;
u8  ringo_gpu_intel_igpu_boost		= DEFAULT_GPU_INTEL_IGPU_BOOST;
u8  ringo_gpu_nvidia_backend		= DEFAULT_GPU_NVIDIA_BACKEND;
u8  ringo_gpu_vram_policy		= DEFAULT_GPU_VRAM_POLICY;

static atomic_t has_intel_igpu = ATOMIC_INIT(0);

#define PERCPU_GPU_SLOTS 256U

struct percpu_gpu_stats {
	atomic64_t jobs;
	atomic64_t interactive;
	atomic64_t heavy;
	atomic64_t vram_boosts;
	atomic64_t vram_bulk_demotes;
	atomic64_t intel_igpu_boosts;
	atomic64_t intel_igpu_rps_boosts;
} ____cacheline_aligned_in_smp;

static struct percpu_gpu_stats percpu_gpu_stats[PERCPU_GPU_SLOTS];

static atomic64_t stat_probes_tier1	= ATOMIC64_INIT(0);
static atomic64_t stat_probes_compat	= ATOMIC64_INIT(0);
static atomic64_t stat_probes_yielded	= ATOMIC64_INIT(0);
static atomic64_t stat_probes_rejected	= ATOMIC64_INIT(0);

/* Protected by `ringo_gpu_reg_lock` in `ringo_gpu_ffi.c`. */
static struct gpu_registry ringo_gpu_registry;

static inline struct gpu_sched_config load_sched_config(void)
{
	struct gpu_sched_config cfg = {
		.enabled = READ_ONCE(ringo_gpu_sched_enable) != 0,
		.bore_boost = READ_ONCE(ringo_gpu_bore_boost) != 0,
		.interactive_us = READ_ONCE(ringo_gpu_interactive_us),
		.heavy_us = READ_ONCE(ringo_gpu_heavy_us),
		.interactive_bore_max = READ_ONCE(ringo_gpu_interactive_bore_max),
	};
	return cfg;
}

static inline bool strict_gen_enabled(void)
{
	return READ_ONCE(ringo_gpu_strict_gen) != 0;
}

static inline bool intel_arc_xe_enabled(void)
{
	return READ_ONCE(ringo_gpu_intel_arc_xe) != 0;
}

static inline bool intel_igpu_boost_enabled(void)
{
	return READ_ONCE(ringo_gpu_intel_igpu_boost) != 0;
}

static inline u8 nvidia_backend_mode(void)
{
	u8 val = READ_ONCE(ringo_gpu_nvidia_backend);

	return val <= NVIDIA_MODE_PROPRIETARY ? val : (u8)NVIDIA_MODE_AUTO;
}

static inline void record_probe_stat(u8 decision)
{
	switch (decision) {
	case PROBE_DECISION_ACCEPT_TIER1:
		atomic64_inc(&stat_probes_tier1);
		break;
	case PROBE_DECISION_ACCEPT_LEGACY_COMPAT:
		atomic64_inc(&stat_probes_compat);
		break;
	case PROBE_DECISION_YIELD_TO_PREFERRED:
		atomic64_inc(&stat_probes_yielded);
		break;
	default:
		atomic64_inc(&stat_probes_rejected);
		break;
	}
}

static inline struct percpu_gpu_stats *current_cpu_slot(void)
{
	return &percpu_gpu_stats[raw_smp_processor_id() & (PERCPU_GPU_SLOTS - 1U)];
}

static inline void notify_power_gpu_interactive(void)
{
#ifdef CONFIG_RINGO_POWER_RS
	ringo_power_notify_gpu_interactive_now();
#endif
}

static inline void record_sched_class(u8 cls)
{
	struct percpu_gpu_stats *slot = current_cpu_slot();

	/* Invoked under `stats->lock` (preemption disabled): avoid locked xadd. */
	atomic64_set(&slot->jobs, atomic64_read(&slot->jobs) + 1);
	if (cls == GPU_SCHED_INTERACTIVE_BOOST) {
		atomic64_set(&slot->interactive, atomic64_read(&slot->interactive) + 1);
		notify_power_gpu_interactive();
	} else if (cls == GPU_SCHED_HEAVY_DAMPENED) {
		atomic64_set(&slot->heavy, atomic64_read(&slot->heavy) + 1);
	}
}

static inline void record_vram_class(u8 cls)
{
	struct percpu_gpu_stats *slot = current_cpu_slot();

	if (cls == GPU_VRAM_INTERACTIVE_PROTECTED)
		atomic64_inc(&slot->vram_boosts);
	else if (cls == GPU_VRAM_BULK_DEMOTED)
		atomic64_inc(&slot->vram_bulk_demotes);
}

void ringo_gpu_rs_init(void)
{
	gpu_registry_init(&ringo_gpu_registry);
	pr_info("%s %s (Tier-1: Radeon RX 7000+ RDNA3/4, GeForce RTX 3000+ [backend=%s], Intel Arc->xe=%u, strict_gen=%u)\n",
		RINGO_GPU_PROGNAME,
		RINGO_GPU_VERSION,
		nvidia_mode_str(nvidia_backend_mode()),
		intel_arc_xe_enabled() ? 1U : 0U,
		strict_gen_enabled() ? 1U : 0U);
}

u8 ringo_gpu_rs_amd_pre_discovery(u16 pci_bdf, u16 pci_device, u32 asic_type)
{
	u8 decision = decide_amd_pre_discovery(asic_type, strict_gen_enabled());

	if (asic_type < AMD_CHIP_IP_DISCOVERY) {
		struct gpu_device_record rec = {
			.occupied = true,
			.pci_bdf = pci_bdf,
			.pci_vendor = PCI_VENDOR_AMD,
			.pci_device = pci_device,
			.vendor = GPU_VENDOR_AMD,
			.generation = asic_type >= 26U ? GPU_GEN_AMD_LEGACY_RDNA12
						       : GPU_GEN_AMD_LEGACY_GCN_VEGA,
			.backend = GPU_BACKEND_AMDGPU,
			.decision = decision,
			.hw_id = asic_type,
		};

		record_probe_stat(decision);
		gpu_registry_upsert(&ringo_gpu_registry, rec);
		if (!gpu_decision_allows_probe(decision)) {
			pr_info("AMD PCI %04x (asic_type=%u) rejected by strict RX 7000+ (RDNA3/4) policy\n",
				pci_device, asic_type);
		}
	}
	return decision;
}

u8 ringo_gpu_rs_amd_discovery(u16 pci_bdf, u16 pci_device, u32 gc_ip_ver, bool is_apu)
{
	u8 gen = 0, decision = 0;
	struct gpu_device_record rec;

	decide_amd_discovery(gc_ip_ver, is_apu, strict_gen_enabled(), &gen, &decision);
	record_probe_stat(decision);

	rec.occupied = true;
	rec.pci_bdf = pci_bdf;
	rec.pci_vendor = PCI_VENDOR_AMD;
	rec.pci_device = pci_device;
	rec.vendor = GPU_VENDOR_AMD;
	rec.generation = gen;
	rec.backend = GPU_BACKEND_AMDGPU;
	rec.decision = decision;
	rec.hw_id = gc_ip_ver;
	gpu_registry_upsert(&ringo_gpu_registry, rec);

	pr_info("AMD PCI %04x GC IP %u.%u.%u -> %s [%s]\n",
		pci_device,
		gpu_amd_ip_major(gc_ip_ver),
		gpu_amd_ip_minor(gc_ip_ver),
		gpu_amd_ip_rev(gc_ip_ver),
		gpu_gen_str(gen),
		gpu_decision_str(decision));

	return decision;
}

u8 ringo_gpu_rs_intel_xe_probe(u16 pci_bdf, u16 pci_device,
			       bool require_force_probe,
			       bool id_forced, bool id_blocked)
{
	u8 gen = 0, decision = 0;

	decide_intel_xe_probe(pci_device, require_force_probe, id_forced, id_blocked,
			      intel_arc_xe_enabled(), strict_gen_enabled(),
			      &gen, &decision);
	record_probe_stat(decision);

	if (gpu_decision_allows_probe(decision) || gpu_gen_is_tier1_target(gen)) {
		struct gpu_device_record rec = {
			.occupied = true,
			.pci_bdf = pci_bdf,
			.pci_vendor = PCI_VENDOR_INTEL,
			.pci_device = pci_device,
			.vendor = GPU_VENDOR_INTEL,
			.generation = gen,
			.backend = GPU_BACKEND_XE,
			.decision = decision,
			.hw_id = (u32)pci_device,
		};

		if (gpu_gen_is_intel_igpu(gen) && gpu_decision_allows_probe(decision))
			atomic_set(&has_intel_igpu, 1);
		gpu_registry_upsert(&ringo_gpu_registry, rec);
	}

	if (gpu_gen_is_tier1_target(gen)) {
		pr_info("Intel PCI %04x -> %s via xe [%s]\n",
			pci_device, gpu_gen_str(gen), gpu_decision_str(decision));
	}
	return decision;
}

u8 ringo_gpu_rs_intel_i915_probe(u16 pci_bdf, u16 pci_device, bool id_forced)
{
	u8 gen = 0, decision = 0;

	decide_intel_i915_probe(pci_device, id_forced,
				intel_arc_xe_enabled(), strict_gen_enabled(),
				&gen, &decision);
	record_probe_stat(decision);

	if (gpu_decision_allows_probe(decision)) {
		struct gpu_device_record rec = {
			.occupied = true,
			.pci_bdf = pci_bdf,
			.pci_vendor = PCI_VENDOR_INTEL,
			.pci_device = pci_device,
			.vendor = GPU_VENDOR_INTEL,
			.generation = gen,
			.backend = GPU_BACKEND_I915,
			.decision = decision,
			.hw_id = (u32)pci_device,
		};

		if (gpu_gen_is_intel_igpu(gen))
			atomic_set(&has_intel_igpu, 1);
		gpu_registry_upsert(&ringo_gpu_registry, rec);
	} else if (decision == PROBE_DECISION_YIELD_TO_PREFERRED) {
		pr_info("Intel PCI %04x (%s) yielded from i915 to unified xe driver\n",
			pci_device, gpu_gen_str(gen));
	}
	return decision;
}

u8 ringo_gpu_rs_nova_early_probe(u16 pci_bdf, u16 pci_device)
{
	u8 decision = decide_nvidia_nova_early_probe(nvidia_backend_mode());

	(void)pci_bdf;
	(void)pci_device;
	if (!gpu_decision_allows_probe(decision))
		record_probe_stat(decision);
	return decision;
}

u8 ringo_gpu_rs_nova_verify_chipset(u16 pci_bdf, u16 pci_device,
				    u32 chipset, u32 arch)
{
	u8 gen = 0, decision = 0;
	struct gpu_device_record rec;

	decide_nvidia_nova_chipset(chipset, arch, strict_gen_enabled(), &gen, &decision);
	record_probe_stat(decision);

	rec.occupied = true;
	rec.pci_bdf = pci_bdf;
	rec.pci_vendor = PCI_VENDOR_NVIDIA;
	rec.pci_device = pci_device;
	rec.vendor = GPU_VENDOR_NVIDIA;
	rec.generation = gen;
	rec.backend = GPU_BACKEND_NOVA_RS;
	rec.decision = decision;
	rec.hw_id = chipset;
	gpu_registry_upsert(&ringo_gpu_registry, rec);

	pr_info("NVIDIA PCI %04x chipset=0x%x arch=0x%x -> %s [%s]\n",
		pci_device, chipset, arch, gpu_gen_str(gen), gpu_decision_str(decision));
	return decision;
}

u8 ringo_gpu_rs_nouveau_probe(u16 pci_bdf, u16 pci_device,
			      u32 card_type, u32 chipset)
{
	u8 mode = nvidia_backend_mode();
	u8 gen = 0, decision = 0, backend;
	struct gpu_device_record rec;

	decide_nvidia_nouveau_probe(card_type, mode, strict_gen_enabled(), &gen, &decision);
	record_probe_stat(decision);

	if (mode == NVIDIA_MODE_PROPRIETARY && decision == PROBE_DECISION_YIELD_TO_PREFERRED)
		backend = GPU_BACKEND_NVIDIA_PROPRIETARY;
	else if (mode == NVIDIA_MODE_NOVA && decision == PROBE_DECISION_YIELD_TO_PREFERRED)
		backend = GPU_BACKEND_NOVA_RS;
	else
		backend = GPU_BACKEND_NOUVEAU;

	rec.occupied = true;
	rec.pci_bdf = pci_bdf;
	rec.pci_vendor = PCI_VENDOR_NVIDIA;
	rec.pci_device = pci_device;
	rec.vendor = GPU_VENDOR_NVIDIA;
	rec.generation = gen;
	rec.backend = backend;
	rec.decision = decision;
	rec.hw_id = chipset != 0U ? chipset : card_type;
	gpu_registry_upsert(&ringo_gpu_registry, rec);

	pr_info("NVIDIA PCI %04x card_type=0x%x -> %s (mode=%s) [%s]\n",
		pci_device, card_type, gpu_gen_str(gen),
		nvidia_mode_str(mode), gpu_decision_str(decision));
	return decision;
}

s64 ringo_gpu_rs_sched_save_vruntime(s64 vruntime_ns, s64 min_vruntime_ns)
{
	return gpu_sched_save_vruntime(vruntime_ns, min_vruntime_ns);
}

s64 ringo_gpu_rs_sched_restore_vruntime(s64 saved_vruntime_ns,
					s64 min_vruntime_ns,
					int prio, int rq_prio,
					u64 avg_us, u64 sched_avg_us,
					u8 bore_score)
{
	struct gpu_sched_config cfg = load_sched_config();
	u8 cls = GPU_SCHED_NORMAL;
	s64 vruntime = gpu_sched_restore_vruntime(saved_vruntime_ns,
						  min_vruntime_ns,
						  prio, rq_prio,
						  avg_us, sched_avg_us,
						  bore_score, &cfg, &cls);

	record_sched_class(cls);
	return vruntime;
}

s64 ringo_gpu_rs_sched_update_vruntime(s64 cur_vruntime_ns,
				       s64 delta_ns, int prio,
				       u64 avg_us, u64 sched_avg_us,
				       u8 bore_score)
{
	struct gpu_sched_config cfg = load_sched_config();
	u8 cls = GPU_SCHED_NORMAL;
	s64 vruntime = gpu_sched_update_vruntime(cur_vruntime_ns,
						 delta_ns, prio,
						 avg_us, sched_avg_us,
						 bore_score, &cfg, &cls);

	record_sched_class(cls);
	return vruntime;
}

u8 ringo_gpu_rs_vram_priority(bool is_kernel_bo, bool is_discardable,
			      bool is_vram_domain, u64 size_bytes,
			      u8 bore_score)
{
	u8 cls = GPU_VRAM_NORMAL;
	u8 prio = calc_vram_bo_priority(is_kernel_bo, is_discardable,
					is_vram_domain, size_bytes, bore_score,
					READ_ONCE(ringo_gpu_vram_policy) != 0,
					READ_ONCE(ringo_gpu_interactive_bore_max),
					&cls);

	record_vram_class(cls);
	return prio;
}

u8 ringo_gpu_rs_bo_priority_ex(bool is_kernel_bo, bool is_discardable,
			       bool is_vram_domain, u64 size_bytes,
			       u8 bore_score, bool is_igpu)
{
	u8 cls = GPU_VRAM_NORMAL;
	u8 prio = calc_vram_bo_priority_ex(is_kernel_bo, is_discardable,
					   is_vram_domain, size_bytes, bore_score,
					   READ_ONCE(ringo_gpu_vram_policy) != 0,
					   READ_ONCE(ringo_gpu_interactive_bore_max),
					   is_igpu, &cls);

	record_vram_class(cls);
	return prio;
}

bool ringo_gpu_rs_has_intel_igpu(void)
{
	return atomic_read(&has_intel_igpu) != 0;
}

int ringo_gpu_rs_intel_i915_priority(int base_prio, u8 bore_score)
{
	bool boosted = false;
	s32 prio = calc_intel_i915_priority(base_prio, bore_score,
					    READ_ONCE(ringo_gpu_interactive_bore_max),
					    intel_igpu_boost_enabled(), &boosted);

	if (boosted) {
		atomic64_inc(&current_cpu_slot()->intel_igpu_boosts);
		notify_power_gpu_interactive();
	}
	return prio;
}

u64 ringo_gpu_rs_intel_i915_busywait_ns(u64 base_ns, u8 bore_score)
{
	return calc_intel_i915_busywait_ns(base_ns, bore_score,
					   READ_ONCE(ringo_gpu_interactive_bore_max),
					   intel_igpu_boost_enabled());
}

bool ringo_gpu_rs_intel_i915_should_waitboost(u8 bore_score, bool already_started)
{
	bool boost = should_intel_i915_waitboost(bore_score,
						 READ_ONCE(ringo_gpu_interactive_bore_max),
						 already_started,
						 intel_igpu_boost_enabled());

	if (boost && already_started)
		atomic64_inc(&current_cpu_slot()->intel_igpu_rps_boosts);
	return boost;
}

void ringo_gpu_rs_intel_rps_defaults(bool is_igpu, u8 *up_out, u8 *down_out)
{
	u8 up = 95, down = 85;

	calc_intel_rps_thresholds(is_igpu, intel_igpu_boost_enabled(), &up, &down);
	if (up_out)
		*up_out = up;
	if (down_out)
		*down_out = down;
}

void ringo_gpu_rs_intel_rps_ei_us(bool is_igpu, int power_mode,
				  u32 *ei_up_out, u32 *ei_down_out)
{
	u32 up = 10000, down = 32000;

	calc_intel_rps_ei_us(is_igpu, power_mode, intel_igpu_boost_enabled(), &up, &down);
	if (ei_up_out)
		*ei_up_out = up;
	if (ei_down_out)
		*ei_down_out = down;
}

u32 ringo_gpu_rs_intel_llc_ring_freq(u32 gpu_freq, u32 min_ring_freq,
				     u32 max_gpu_freq, u32 max_ia_mhz)
{
	return calc_intel_llc_ring_freq(gpu_freq, min_ring_freq, max_gpu_freq,
					  max_ia_mhz, intel_igpu_boost_enabled());
}

bool ringo_gpu_rs_intel_xe_low_latency(u8 bore_score,
				       bool is_render_or_media,
				       bool is_igpu)
{
	bool enable = should_intel_xe_low_latency(bore_score,
						  READ_ONCE(ringo_gpu_interactive_bore_max),
						  is_render_or_media, is_igpu,
						  intel_igpu_boost_enabled());

	if (enable)
		atomic64_inc(&current_cpu_slot()->intel_igpu_boosts);
	return enable;
}

void ringo_gpu_rs_intel_xe_queue_policy(bool is_igpu, bool is_compute,
					bool is_low_latency,
					u32 *timeslice_us,
					u32 *preempt_timeout_us)
{
	u32 new_ts, new_pt;

	if (!timeslice_us || !preempt_timeout_us)
		return;
	calc_intel_xe_queue_policy(is_igpu, is_compute, is_low_latency,
				   *timeslice_us, *preempt_timeout_us,
				   intel_igpu_boost_enabled(), &new_ts, &new_pt);
	*timeslice_us = new_ts;
	*preempt_timeout_us = new_pt;
}

u32 ringo_gpu_rs_registry_len(void)
{
	return ringo_gpu_registry.count;
}

bool ringo_gpu_rs_registry_get(u32 idx, struct ringo_gpu_slot_info *out)
{
	const struct gpu_device_record *rec;

	if (!out)
		return false;
	rec = gpu_registry_get(&ringo_gpu_registry, idx);
	if (!rec)
		return false;
	out->pci_bdf = rec->pci_bdf;
	out->pci_vendor = rec->pci_vendor;
	out->pci_device = rec->pci_device;
	out->vendor = rec->vendor;
	out->generation = rec->generation;
	out->backend = rec->backend;
	out->decision = rec->decision;
	out->_pad = 0;
	out->hw_id = rec->hw_id;
	return true;
}

void ringo_gpu_rs_get_stats(struct ringo_gpu_stats *out)
{
	u32 i;

	if (!out)
		return;
	memset(out, 0, sizeof(*out));
	for (i = 0; i < PERCPU_GPU_SLOTS; i++) {
		out->jobs_scheduled += (u64)atomic64_read(&percpu_gpu_stats[i].jobs);
		out->interactive_boosts += (u64)atomic64_read(&percpu_gpu_stats[i].interactive);
		out->heavy_dampens += (u64)atomic64_read(&percpu_gpu_stats[i].heavy);
		out->vram_boosts += (u64)atomic64_read(&percpu_gpu_stats[i].vram_boosts);
		out->vram_bulk_demotes += (u64)atomic64_read(&percpu_gpu_stats[i].vram_bulk_demotes);
		out->intel_igpu_boosts += (u64)atomic64_read(&percpu_gpu_stats[i].intel_igpu_boosts);
		out->intel_igpu_rps_boosts += (u64)atomic64_read(&percpu_gpu_stats[i].intel_igpu_rps_boosts);
	}
	out->probes_accepted_tier1 = (u64)atomic64_read(&stat_probes_tier1);
	out->probes_accepted_compat = (u64)atomic64_read(&stat_probes_compat);
	out->probes_yielded = (u64)atomic64_read(&stat_probes_yielded);
	out->probes_rejected = (u64)atomic64_read(&stat_probes_rejected);
}

const char *ringo_gpu_rs_vendor_name(u8 vendor)
{
	return gpu_vendor_str(vendor);
}

const char *ringo_gpu_rs_gen_name(u8 generation)
{
	return gpu_gen_str(generation);
}

const char *ringo_gpu_rs_backend_name(u8 backend)
{
	return gpu_backend_str(backend);
}

const char *ringo_gpu_rs_decision_name(u8 decision)
{
	return gpu_decision_str(decision);
}

const char *ringo_gpu_rs_nvidia_mode_name(u8 mode)
{
	return nvidia_mode_str(mode);
}

#endif /* CONFIG_RINGO_GPU_RS */
