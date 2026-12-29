// SPDX-License-Identifier: GPL-2.0
/*
 * Minimal C FFI bridge for Ringo GPU-RS (`drivers/gpu/ringo_gpu_rs.rs`).
 *
 * Contains NO GPU classification, backend routing, or scheduling logic:
 * every policy and vruntime decision executes in pure Rust (`ringo_gpu_core.rs`
 * + `ringo_gpu_rs.rs`). This file provides only:
 *   1. `EXPORT_SYMBOL_GPL` forwarding shims for loadable `.ko` GPU drivers
 *      (`amdgpu`, `xe`, `i915`, `nouveau`, `nova-core`, `gpu-sched`),
 *   2. Spinlock serialization around the cold-path device registry,
 *   3. Boot-time `ringo_gpu.*` parameters, `kernel.ringo_gpu_*` sysctls,
 *      and `/proc/ringo_gpu` diagnostics.
 */
#include <linux/export.h>
#include <linux/init.h>
#include <linux/moduleparam.h>
#include <linux/proc_fs.h>
#include <linux/ringo_gpu.h>
#include <linux/seq_file.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/sysctl.h>

#ifdef CONFIG_RINGO_GPU_RS

static DEFINE_SPINLOCK(ringo_gpu_reg_lock);

static inline bool ringo_gpu_decision_allows(u8 decision)
{
	return decision == RINGO_GPU_DECISION_ACCEPT_TIER1 ||
	       decision == RINGO_GPU_DECISION_ACCEPT_COMPAT;
}

/* ---- Boot command-line parameters (`ringo_gpu.*`) ----------------------- */

static int __init ringo_gpu_setup_strict_gen(char *str)
{
	unsigned int val;

	if (!kstrtouint(str, 0, &val))
		WRITE_ONCE(ringo_gpu_strict_gen, val ? 1 : 0);
	return 1;
}
__setup("ringo_gpu.strict_gen=", ringo_gpu_setup_strict_gen);

static int __init ringo_gpu_setup_intel_arc_xe(char *str)
{
	unsigned int val;

	if (!kstrtouint(str, 0, &val))
		WRITE_ONCE(ringo_gpu_intel_arc_xe, val ? 1 : 0);
	return 1;
}
__setup("ringo_gpu.intel_arc_xe=", ringo_gpu_setup_intel_arc_xe);

static int __init ringo_gpu_setup_intel_igpu_boost(char *str)
{
	unsigned int val;

	if (!kstrtouint(str, 0, &val))
		WRITE_ONCE(ringo_gpu_intel_igpu_boost, val ? 1 : 0);
	return 1;
}
__setup("ringo_gpu.intel_igpu_boost=", ringo_gpu_setup_intel_igpu_boost);

static int __init ringo_gpu_setup_nvidia_backend(char *str)
{
	if (!strcmp(str, "nova") || !strcmp(str, "1"))
		WRITE_ONCE(ringo_gpu_nvidia_backend, RINGO_GPU_NV_MODE_NOVA);
	else if (!strcmp(str, "nouveau") || !strcmp(str, "2"))
		WRITE_ONCE(ringo_gpu_nvidia_backend, RINGO_GPU_NV_MODE_NOUVEAU);
	else if (!strcmp(str, "proprietary") || !strcmp(str, "nvidia") || !strcmp(str, "3"))
		WRITE_ONCE(ringo_gpu_nvidia_backend, RINGO_GPU_NV_MODE_PROPRIETARY);
	else
		WRITE_ONCE(ringo_gpu_nvidia_backend, RINGO_GPU_NV_MODE_AUTO);
	return 1;
}
__setup("ringo_gpu.nvidia_backend=", ringo_gpu_setup_nvidia_backend);

static int __init ringo_gpu_setup_sched_enable(char *str)
{
	unsigned int val;

	if (!kstrtouint(str, 0, &val))
		WRITE_ONCE(ringo_gpu_sched_enable, val ? 1 : 0);
	return 1;
}
__setup("ringo_gpu.sched_enable=", ringo_gpu_setup_sched_enable);

static int __init ringo_gpu_setup_bore_boost(char *str)
{
	unsigned int val;

	if (!kstrtouint(str, 0, &val))
		WRITE_ONCE(ringo_gpu_bore_boost, val ? 1 : 0);
	return 1;
}
__setup("ringo_gpu.bore_boost=", ringo_gpu_setup_bore_boost);

/* ---- EXPORT_SYMBOL_GPL forwarders to Rust (`ringo_gpu_rs.rs`) ----------- */

bool ringo_gpu_amd_pre_discovery_allow(u16 pci_bdf, u16 pci_device, u32 asic_type)
{
	unsigned long flags;
	u8 decision;

	spin_lock_irqsave(&ringo_gpu_reg_lock, flags);
	decision = ringo_gpu_rs_amd_pre_discovery(pci_bdf, pci_device, asic_type);
	spin_unlock_irqrestore(&ringo_gpu_reg_lock, flags);
	return ringo_gpu_decision_allows(decision);
}
EXPORT_SYMBOL_GPL(ringo_gpu_amd_pre_discovery_allow);

bool ringo_gpu_amd_discovery_allow(u16 pci_bdf, u16 pci_device,
				   u32 gc_ip_ver, bool is_apu)
{
	unsigned long flags;
	u8 decision;

	spin_lock_irqsave(&ringo_gpu_reg_lock, flags);
	decision = ringo_gpu_rs_amd_discovery(pci_bdf, pci_device, gc_ip_ver, is_apu);
	spin_unlock_irqrestore(&ringo_gpu_reg_lock, flags);
	return ringo_gpu_decision_allows(decision);
}
EXPORT_SYMBOL_GPL(ringo_gpu_amd_discovery_allow);

bool ringo_gpu_intel_xe_allow(u16 pci_bdf, u16 pci_device,
			      bool require_force_probe,
			      bool id_forced, bool id_blocked)
{
	unsigned long flags;
	u8 decision;

	spin_lock_irqsave(&ringo_gpu_reg_lock, flags);
	decision = ringo_gpu_rs_intel_xe_probe(pci_bdf, pci_device,
					       require_force_probe,
					       id_forced, id_blocked);
	spin_unlock_irqrestore(&ringo_gpu_reg_lock, flags);
	return ringo_gpu_decision_allows(decision);
}
EXPORT_SYMBOL_GPL(ringo_gpu_intel_xe_allow);

bool ringo_gpu_intel_i915_allow(u16 pci_bdf, u16 pci_device, bool id_forced)
{
	unsigned long flags;
	u8 decision;

	spin_lock_irqsave(&ringo_gpu_reg_lock, flags);
	decision = ringo_gpu_rs_intel_i915_probe(pci_bdf, pci_device, id_forced);
	spin_unlock_irqrestore(&ringo_gpu_reg_lock, flags);
	return ringo_gpu_decision_allows(decision);
}
EXPORT_SYMBOL_GPL(ringo_gpu_intel_i915_allow);

bool ringo_gpu_nova_allow_probe(u16 pci_device, u16 pci_bdf)
{
	unsigned long flags;
	u8 decision;

	spin_lock_irqsave(&ringo_gpu_reg_lock, flags);
	decision = ringo_gpu_rs_nova_early_probe(pci_bdf, pci_device);
	spin_unlock_irqrestore(&ringo_gpu_reg_lock, flags);
	return ringo_gpu_decision_allows(decision);
}
EXPORT_SYMBOL_GPL(ringo_gpu_nova_allow_probe);

bool ringo_gpu_nova_verify_chipset(u16 pci_device, u16 pci_bdf,
				   u32 chipset, u32 arch)
{
	unsigned long flags;
	u8 decision;

	spin_lock_irqsave(&ringo_gpu_reg_lock, flags);
	decision = ringo_gpu_rs_nova_verify_chipset(pci_bdf, pci_device, chipset, arch);
	spin_unlock_irqrestore(&ringo_gpu_reg_lock, flags);
	return ringo_gpu_decision_allows(decision);
}
EXPORT_SYMBOL_GPL(ringo_gpu_nova_verify_chipset);

bool ringo_gpu_nouveau_allow(u16 pci_bdf, u16 pci_device,
			     u32 card_type, u32 chipset)
{
	unsigned long flags;
	u8 decision;

	spin_lock_irqsave(&ringo_gpu_reg_lock, flags);
	decision = ringo_gpu_rs_nouveau_probe(pci_bdf, pci_device, card_type, chipset);
	spin_unlock_irqrestore(&ringo_gpu_reg_lock, flags);
	return ringo_gpu_decision_allows(decision);
}
EXPORT_SYMBOL_GPL(ringo_gpu_nouveau_allow);

u8 ringo_gpu_vram_bo_priority(bool is_kernel_bo, bool is_discardable,
			      bool is_vram_domain, u64 size_bytes,
			      u8 bore_score)
{
	return ringo_gpu_rs_vram_priority(is_kernel_bo, is_discardable,
					  is_vram_domain, size_bytes, bore_score);
}
EXPORT_SYMBOL_GPL(ringo_gpu_vram_bo_priority);

u8 ringo_gpu_bo_priority_ex(bool is_kernel_bo, bool is_discardable,
			    bool is_vram_domain, u64 size_bytes,
			    u8 bore_score, bool is_igpu)
{
	return ringo_gpu_rs_bo_priority_ex(is_kernel_bo, is_discardable,
					   is_vram_domain, size_bytes,
					   bore_score, is_igpu);
}
EXPORT_SYMBOL_GPL(ringo_gpu_bo_priority_ex);

bool ringo_gpu_has_intel_igpu(void)
{
	return ringo_gpu_rs_has_intel_igpu();
}
EXPORT_SYMBOL_GPL(ringo_gpu_has_intel_igpu);

int ringo_gpu_intel_i915_priority(int base_prio, u8 bore_score)
{
	return ringo_gpu_rs_intel_i915_priority(base_prio, bore_score);
}
EXPORT_SYMBOL_GPL(ringo_gpu_intel_i915_priority);

u64 ringo_gpu_intel_i915_busywait_ns(u64 base_ns, u8 bore_score)
{
	return ringo_gpu_rs_intel_i915_busywait_ns(base_ns, bore_score);
}
EXPORT_SYMBOL_GPL(ringo_gpu_intel_i915_busywait_ns);

bool ringo_gpu_intel_i915_should_waitboost(u8 bore_score, bool already_started)
{
	return ringo_gpu_rs_intel_i915_should_waitboost(bore_score,
							already_started);
}
EXPORT_SYMBOL_GPL(ringo_gpu_intel_i915_should_waitboost);

void ringo_gpu_intel_rps_defaults(bool is_igpu, u8 *up_out, u8 *down_out)
{
	ringo_gpu_rs_intel_rps_defaults(is_igpu, up_out, down_out);
}
EXPORT_SYMBOL_GPL(ringo_gpu_intel_rps_defaults);

void ringo_gpu_intel_rps_ei_us(bool is_igpu, int power_mode,
			       u32 *ei_up_out, u32 *ei_down_out)
{
	ringo_gpu_rs_intel_rps_ei_us(is_igpu, power_mode, ei_up_out, ei_down_out);
}
EXPORT_SYMBOL_GPL(ringo_gpu_intel_rps_ei_us);

u32 ringo_gpu_intel_llc_ring_freq(u32 gpu_freq, u32 min_ring_freq,
				  u32 max_gpu_freq, u32 max_ia_mhz)
{
	return ringo_gpu_rs_intel_llc_ring_freq(gpu_freq, min_ring_freq,
						max_gpu_freq, max_ia_mhz);
}
EXPORT_SYMBOL_GPL(ringo_gpu_intel_llc_ring_freq);

bool ringo_gpu_intel_xe_low_latency_hint(u8 bore_score, bool is_render_or_media,
					 bool is_igpu)
{
	return ringo_gpu_rs_intel_xe_low_latency(bore_score, is_render_or_media,
						 is_igpu);
}
EXPORT_SYMBOL_GPL(ringo_gpu_intel_xe_low_latency_hint);

void ringo_gpu_intel_xe_queue_policy(bool is_igpu, bool is_compute,
				     bool is_low_latency,
				     u32 *timeslice_us,
				     u32 *preempt_timeout_us)
{
	ringo_gpu_rs_intel_xe_queue_policy(is_igpu, is_compute, is_low_latency,
					   timeslice_us, preempt_timeout_us);
}
EXPORT_SYMBOL_GPL(ringo_gpu_intel_xe_queue_policy);

/* ---- Sysctls (`kernel.ringo_gpu_*`) ------------------------------------- */

#ifdef CONFIG_SYSCTL
static int ringo_gpu_max_bore_score	= 39;
static int ringo_gpu_max_interactive_us	= 100000;
static int ringo_gpu_min_heavy_us	= 1000;
static int ringo_gpu_max_heavy_us	= 1000000;

static struct ctl_table ringo_gpu_sysctls[] = {
	{
		.procname	= "ringo_gpu_sched_enable",
		.data		= &ringo_gpu_sched_enable,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
	{
		.procname	= "ringo_gpu_bore_boost",
		.data		= &ringo_gpu_bore_boost,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
	{
		.procname	= "ringo_gpu_interactive_us",
		.data		= &ringo_gpu_interactive_us,
		.maxlen		= sizeof(u32),
		.mode		= 0644,
		.proc_handler	= proc_douintvec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &ringo_gpu_max_interactive_us,
	},
	{
		.procname	= "ringo_gpu_heavy_us",
		.data		= &ringo_gpu_heavy_us,
		.maxlen		= sizeof(u32),
		.mode		= 0644,
		.proc_handler	= proc_douintvec_minmax,
		.extra1		= &ringo_gpu_min_heavy_us,
		.extra2		= &ringo_gpu_max_heavy_us,
	},
	{
		.procname	= "ringo_gpu_interactive_bore_max",
		.data		= &ringo_gpu_interactive_bore_max,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= &ringo_gpu_max_bore_score,
	},
	{
		.procname	= "ringo_gpu_strict_gen",
		.data		= &ringo_gpu_strict_gen,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
	{
		.procname	= "ringo_gpu_intel_arc_xe",
		.data		= &ringo_gpu_intel_arc_xe,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
	{
		.procname	= "ringo_gpu_intel_igpu_boost",
		.data		= &ringo_gpu_intel_igpu_boost,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
	{
		.procname	= "ringo_gpu_nvidia_backend",
		.data		= &ringo_gpu_nvidia_backend,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_THREE,
	},
	{
		.procname	= "ringo_gpu_vram_policy",
		.data		= &ringo_gpu_vram_policy,
		.maxlen		= sizeof(u8),
		.mode		= 0644,
		.proc_handler	= proc_dou8vec_minmax,
		.extra1		= SYSCTL_ZERO,
		.extra2		= SYSCTL_ONE,
	},
};

static int __init ringo_gpu_sysctl_init(void)
{
	register_sysctl_init("kernel", ringo_gpu_sysctls);
	return 0;
}
late_initcall(ringo_gpu_sysctl_init);
#endif /* CONFIG_SYSCTL */

/* ---- `/proc/ringo_gpu` runtime diagnostic view -------------------------- */

#ifdef CONFIG_PROC_FS
static int ringo_gpu_proc_show(struct seq_file *m, void *v)
{
	struct ringo_gpu_stats stats;
	struct ringo_gpu_slot_info slots[16];
	unsigned long flags;
	u32 count, i;
	u8 nv_mode = READ_ONCE(ringo_gpu_nvidia_backend);

	ringo_gpu_rs_get_stats(&stats);

	spin_lock_irqsave(&ringo_gpu_reg_lock, flags);
	count = ringo_gpu_rs_registry_len();
	if (count > ARRAY_SIZE(slots))
		count = ARRAY_SIZE(slots);
	for (i = 0; i < count; i++) {
		if (!ringo_gpu_rs_registry_get(i, &slots[i])) {
			count = i;
			break;
		}
	}
	spin_unlock_irqrestore(&ringo_gpu_reg_lock, flags);

	seq_printf(m,
		   "# ringo-gpu-rs %s sched=%u bore_boost=%u interactive_us=%u heavy_us=%u strict_gen=%u intel_arc_xe=%u intel_igpu_boost=%u has_intel_igpu=%u nvidia_backend=%s\n",
		   RINGO_GPU_VERSION,
		   READ_ONCE(ringo_gpu_sched_enable),
		   READ_ONCE(ringo_gpu_bore_boost),
		   READ_ONCE(ringo_gpu_interactive_us),
		   READ_ONCE(ringo_gpu_heavy_us),
		   READ_ONCE(ringo_gpu_strict_gen),
		   READ_ONCE(ringo_gpu_intel_arc_xe),
		   READ_ONCE(ringo_gpu_intel_igpu_boost),
		   ringo_gpu_rs_has_intel_igpu() ? 1 : 0,
		   ringo_gpu_rs_nvidia_mode_name(nv_mode));
	seq_printf(m,
		   "# stats jobs=%llu interactive_boosts=%llu heavy_dampens=%llu vram_boosts=%llu vram_bulk_demotes=%llu intel_igpu_boosts=%llu intel_igpu_rps_boosts=%llu probes_tier1=%llu probes_compat=%llu probes_yielded=%llu probes_rejected=%llu\n",
		   stats.jobs_scheduled,
		   stats.interactive_boosts,
		   stats.heavy_dampens,
		   stats.vram_boosts,
		   stats.vram_bulk_demotes,
		   stats.intel_igpu_boosts,
		   stats.intel_igpu_rps_boosts,
		   stats.probes_accepted_tier1,
		   stats.probes_accepted_compat,
		   stats.probes_yielded,
		   stats.probes_rejected);
	seq_puts(m, "bdf pci_id vendor generation backend status hw_id\n");

	for (i = 0; i < count; i++) {
		seq_printf(m, "%02x:%02x.%u %04x:%04x %s %s %s %s 0x%x\n",
			   (slots[i].pci_bdf >> 8) & 0xff,
			   (slots[i].pci_bdf >> 3) & 0x1f,
			   slots[i].pci_bdf & 0x07,
			   slots[i].pci_vendor,
			   slots[i].pci_device,
			   ringo_gpu_rs_vendor_name(slots[i].vendor),
			   ringo_gpu_rs_gen_name(slots[i].generation),
			   ringo_gpu_rs_backend_name(slots[i].backend),
			   ringo_gpu_rs_decision_name(slots[i].decision),
			   slots[i].hw_id);
	}
	return 0;
}

static int __init ringo_gpu_proc_init(void)
{
	return proc_create_single("ringo_gpu", 0444, NULL, ringo_gpu_proc_show) ? 0 : -ENOMEM;
}
fs_initcall(ringo_gpu_proc_init);
#endif /* CONFIG_PROC_FS */

static int __init ringo_gpu_subsys_init(void)
{
	ringo_gpu_rs_init();
	return 0;
}
subsys_initcall(ringo_gpu_subsys_init);

#endif /* CONFIG_RINGO_GPU_RS */
