/* SPDX-License-Identifier: GPL-2.0 */
#ifndef _LINUX_RINGO_GPU_H
#define _LINUX_RINGO_GPU_H

#include <linux/types.h>

#define RINGO_GPU_VERSION	"4.0.0-ringo4-gpucc"
#define RINGO_GPU_PROGNAME	"Ringo GPU-C Hybrid Driver & Continuous BORE-GPU Scheduler"

/*
 * Probe arbitration outcomes (must match `ProbeDecision` in ringo_gpu_core.rs).
 */
enum ringo_gpu_decision {
	RINGO_GPU_DECISION_ACCEPT_TIER1		= 0,
	RINGO_GPU_DECISION_ACCEPT_COMPAT	= 1,
	RINGO_GPU_DECISION_YIELD		= 2,
	RINGO_GPU_DECISION_REJECT_LEGACY	= 3,
	RINGO_GPU_DECISION_REJECT_BLOCKED	= 4,
};

/*
 * NVIDIA backend selection modes (must match `NvidiaBackendMode` in ringo_gpu_core.rs).
 */
enum ringo_gpu_nvidia_mode {
	RINGO_GPU_NV_MODE_AUTO		= 0,
	RINGO_GPU_NV_MODE_NOVA		= 1,
	RINGO_GPU_NV_MODE_NOUVEAU	= 2,
	RINGO_GPU_NV_MODE_PROPRIETARY	= 3,
};

struct ringo_gpu_slot_info {
	u16 pci_bdf;
	u16 pci_vendor;
	u16 pci_device;
	u8  vendor;
	u8  generation;
	u8  backend;
	u8  decision;
	u16 _pad;
	u32 hw_id;
};

struct ringo_gpu_stats {
	u64 jobs_scheduled;
	u64 interactive_boosts;
	u64 heavy_dampens;
	u64 vram_boosts;
	u64 vram_bulk_demotes;
	u64 intel_igpu_boosts;
	u64 intel_igpu_rps_boosts;
	u64 probes_accepted_tier1;
	u64 probes_accepted_compat;
	u64 probes_yielded;
	u64 probes_rejected;
};

#ifdef CONFIG_RINGO_GPU_RS

/*
 * Runtime tunables defined as #[no_mangle] AtomicU8/AtomicU32 statics in
 * drivers/gpu/ringo_gpu_rs.rs.
 */
extern u8  ringo_gpu_sched_enable;
extern u8  ringo_gpu_bore_boost;
extern u32 ringo_gpu_interactive_us;
extern u32 ringo_gpu_heavy_us;
extern u8  ringo_gpu_interactive_bore_max;
extern u8  ringo_gpu_strict_gen;
extern u8  ringo_gpu_intel_arc_xe;
extern u8  ringo_gpu_intel_igpu_boost;
extern u8  ringo_gpu_nvidia_backend;
extern u8  ringo_gpu_vram_policy;

/*
 * Internal built-in Rust entry points (implemented in drivers/gpu/ringo_gpu_rs.rs,
 * ABI-checked via #[export] against this header).
 * `gpu-sched` is built-in when CONFIG_RINGO_GPU_RS=y (`select DRM_SCHED`), so it
 * invokes `ringo_gpu_rs_sched_*` directly with zero forwarding shim overhead.
 */
extern void ringo_gpu_rs_init(void);
extern u8   ringo_gpu_rs_amd_pre_discovery(u16 pci_bdf, u16 pci_device, u32 asic_type);
extern u8   ringo_gpu_rs_amd_discovery(u16 pci_bdf, u16 pci_device, u32 gc_ip_ver, bool is_apu);
extern u8   ringo_gpu_rs_intel_xe_probe(u16 pci_bdf, u16 pci_device,
					bool require_force_probe,
					bool id_forced, bool id_blocked);
extern u8   ringo_gpu_rs_intel_i915_probe(u16 pci_bdf, u16 pci_device, bool id_forced);
extern u8   ringo_gpu_rs_nova_early_probe(u16 pci_bdf, u16 pci_device);
extern u8   ringo_gpu_rs_nova_verify_chipset(u16 pci_bdf, u16 pci_device,
					     u32 chipset, u32 arch);
extern u8   ringo_gpu_rs_nouveau_probe(u16 pci_bdf, u16 pci_device,
				       u32 card_type, u32 chipset);
extern s64  ringo_gpu_rs_sched_save_vruntime(s64 vruntime_ns, s64 min_vruntime_ns);
extern s64  ringo_gpu_rs_sched_restore_vruntime(s64 saved_vruntime_ns,
						s64 min_vruntime_ns,
						int prio, int rq_prio,
						u64 avg_us, u64 sched_avg_us,
						u8 bore_score);
extern s64  ringo_gpu_rs_sched_update_vruntime(s64 cur_vruntime_ns,
					       s64 delta_ns, int prio,
					       u64 avg_us, u64 sched_avg_us,
					       u8 bore_score);
extern u8   ringo_gpu_rs_vram_priority(bool is_kernel_bo, bool is_discardable,
				       bool is_vram_domain, u64 size_bytes,
				       u8 bore_score);
extern u8   ringo_gpu_rs_bo_priority_ex(bool is_kernel_bo, bool is_discardable,
					bool is_vram_domain, u64 size_bytes,
					u8 bore_score, bool is_igpu);
extern bool ringo_gpu_rs_has_intel_igpu(void);
extern int  ringo_gpu_rs_intel_i915_priority(int base_prio, u8 bore_score);
extern u64  ringo_gpu_rs_intel_i915_busywait_ns(u64 base_ns, u8 bore_score);
extern bool ringo_gpu_rs_intel_i915_should_waitboost(u8 bore_score,
						     bool already_started);
extern void ringo_gpu_rs_intel_rps_defaults(bool is_igpu, u8 *up_out,
					    u8 *down_out);
extern void ringo_gpu_rs_intel_rps_ei_us(bool is_igpu, int power_mode,
					 u32 *ei_up_out, u32 *ei_down_out);
extern u32  ringo_gpu_rs_intel_llc_ring_freq(u32 gpu_freq, u32 min_ring_freq,
					     u32 max_gpu_freq, u32 max_ia_mhz);
extern bool ringo_gpu_rs_intel_xe_low_latency(u8 bore_score,
					      bool is_render_or_media,
					      bool is_igpu);
extern void ringo_gpu_rs_intel_xe_queue_policy(bool is_igpu, bool is_compute,
					       bool is_low_latency,
					       u32 *timeslice_us,
					       u32 *preempt_timeout_us);
extern u32  ringo_gpu_rs_registry_len(void);
extern bool ringo_gpu_rs_registry_get(u32 idx, struct ringo_gpu_slot_info *out);
extern void ringo_gpu_rs_get_stats(struct ringo_gpu_stats *out);
extern const char *ringo_gpu_rs_vendor_name(u8 vendor);
extern const char *ringo_gpu_rs_gen_name(u8 generation);
extern const char *ringo_gpu_rs_backend_name(u8 backend);
extern const char *ringo_gpu_rs_decision_name(u8 decision);
extern const char *ringo_gpu_rs_nvidia_mode_name(u8 mode);

/*
 * Public EXPORT_SYMBOL_GPL API for loadable GPU modules
 * (`amdgpu`, `xe`, `i915`, `nouveau`, `nova-core`),
 * implemented as thin locking/export forwarders in drivers/gpu/ringo_gpu_ffi.c.
 */
extern bool ringo_gpu_amd_pre_discovery_allow(u16 pci_bdf, u16 pci_device, u32 asic_type);
extern bool ringo_gpu_amd_discovery_allow(u16 pci_bdf, u16 pci_device,
					  u32 gc_ip_ver, bool is_apu);
extern bool ringo_gpu_intel_xe_allow(u16 pci_bdf, u16 pci_device,
				     bool require_force_probe,
				     bool id_forced, bool id_blocked);
extern bool ringo_gpu_intel_i915_allow(u16 pci_bdf, u16 pci_device, bool id_forced);
extern bool ringo_gpu_nova_allow_probe(u16 pci_device, u16 pci_bdf);
extern bool ringo_gpu_nova_verify_chipset(u16 pci_device, u16 pci_bdf,
					  u32 chipset, u32 arch);
extern bool ringo_gpu_nouveau_allow(u16 pci_bdf, u16 pci_device,
				    u32 card_type, u32 chipset);
extern u8   ringo_gpu_vram_bo_priority(bool is_kernel_bo, bool is_discardable,
				       bool is_vram_domain, u64 size_bytes,
				       u8 bore_score);
extern u8   ringo_gpu_bo_priority_ex(bool is_kernel_bo, bool is_discardable,
				     bool is_vram_domain, u64 size_bytes,
				     u8 bore_score, bool is_igpu);
extern bool ringo_gpu_has_intel_igpu(void);
extern int  ringo_gpu_intel_i915_priority(int base_prio, u8 bore_score);
extern u64  ringo_gpu_intel_i915_busywait_ns(u64 base_ns, u8 bore_score);
extern bool ringo_gpu_intel_i915_should_waitboost(u8 bore_score,
						  bool already_started);
extern void ringo_gpu_intel_rps_defaults(bool is_igpu, u8 *up_out,
					 u8 *down_out);
extern void ringo_gpu_intel_rps_ei_us(bool is_igpu, int power_mode,
				      u32 *ei_up_out, u32 *ei_down_out);
extern u32  ringo_gpu_intel_llc_ring_freq(u32 gpu_freq, u32 min_ring_freq,
					  u32 max_gpu_freq, u32 max_ia_mhz);
extern bool ringo_gpu_intel_xe_low_latency_hint(u8 bore_score,
						bool is_render_or_media,
						bool is_igpu);
extern void ringo_gpu_intel_xe_queue_policy(bool is_igpu, bool is_compute,
					    bool is_low_latency,
					    u32 *timeslice_us,
					    u32 *preempt_timeout_us);

#else /* !CONFIG_RINGO_GPU_RS */

static inline bool ringo_gpu_amd_pre_discovery_allow(u16 pci_bdf, u16 pci_device, u32 asic_type)
{
	return true;
}

static inline bool ringo_gpu_amd_discovery_allow(u16 pci_bdf, u16 pci_device,
						 u32 gc_ip_ver, bool is_apu)
{
	return true;
}

static inline bool ringo_gpu_intel_xe_allow(u16 pci_bdf, u16 pci_device,
					    bool require_force_probe,
					    bool id_forced, bool id_blocked)
{
	return !id_blocked && (!require_force_probe || id_forced);
}

static inline bool ringo_gpu_intel_i915_allow(u16 pci_bdf, u16 pci_device, bool id_forced)
{
	return true;
}

static inline bool ringo_gpu_nova_allow_probe(u16 pci_device, u16 pci_bdf)
{
	return true;
}

static inline bool ringo_gpu_nova_verify_chipset(u16 pci_device, u16 pci_bdf,
						 u32 chipset, u32 arch)
{
	return true;
}

static inline bool ringo_gpu_nouveau_allow(u16 pci_bdf, u16 pci_device,
					   u32 card_type, u32 chipset)
{
	return true;
}

static inline u8 ringo_gpu_vram_bo_priority(bool is_kernel_bo, bool is_discardable,
					    bool is_vram_domain, u64 size_bytes,
					    u8 bore_score)
{
	if (is_kernel_bo)
		return 2;
	return is_discardable ? 0 : 1;
}

static inline u8 ringo_gpu_bo_priority_ex(bool is_kernel_bo, bool is_discardable,
					  bool is_vram_domain, u64 size_bytes,
					  u8 bore_score, bool is_igpu)
{
	if (is_kernel_bo)
		return 2;
	return is_discardable ? 0 : 1;
}

static inline bool ringo_gpu_has_intel_igpu(void)
{
	return false;
}

static inline int ringo_gpu_intel_i915_priority(int base_prio, u8 bore_score)
{
	return base_prio;
}

static inline u64 ringo_gpu_intel_i915_busywait_ns(u64 base_ns, u8 bore_score)
{
	return base_ns;
}

static inline bool ringo_gpu_intel_i915_should_waitboost(u8 bore_score,
							 bool already_started)
{
	return !already_started;
}

static inline void ringo_gpu_intel_rps_defaults(bool is_igpu, u8 *up_out,
						u8 *down_out)
{
}

static inline void ringo_gpu_intel_rps_ei_us(bool is_igpu, int power_mode,
					     u32 *ei_up_out, u32 *ei_down_out)
{
}

static inline u32 ringo_gpu_intel_llc_ring_freq(u32 gpu_freq, u32 min_ring_freq,
						u32 max_gpu_freq, u32 max_ia_mhz)
{
	return gpu_freq >= min_ring_freq ? gpu_freq : min_ring_freq;
}

static inline bool ringo_gpu_intel_xe_low_latency_hint(u8 bore_score,
						       bool is_render_or_media,
						       bool is_igpu)
{
	return false;
}

static inline void ringo_gpu_intel_xe_queue_policy(bool is_igpu, bool is_compute,
						   bool is_low_latency,
						   u32 *timeslice_us,
						   u32 *preempt_timeout_us)
{
}

#endif /* CONFIG_RINGO_GPU_RS */

#endif /* _LINUX_RINGO_GPU_H */
