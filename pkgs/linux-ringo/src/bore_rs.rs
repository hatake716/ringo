// SPDX-License-Identifier: GPL-2.0
//! Ringo BORE-RS CPU Scheduler — full in-kernel Rust implementation of the
//! Burst-Oriented Response Enhancer (BORE) scheduler for Linux 7.4.
//!
//! v2 optimizations:
//! - Zero-cost x86 jump-label static keys checked directly in Rust (replacing
//!   repeated `AtomicU8::load` checks on hot paths).
//! - Direct Rust inspection of `task_struct` fields, bitfields, and RCU
//!   child/sibling/thread-group rings (eliminating dozens-to-hundreds of FFI
//!   round trips per `fork`/`clone` and `bore_sleep`).
//! - BORE-aware LLC / 3D V-Cache locality hint (`bore_prefer_prev_llc`) for
//!   `select_idle_sibling()` in `kernel/sched/fair.c`.
//! - Direct interactive activity signal to `ringo_power_rs` for C-state/P-state
//!   coordination.

use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use kernel::bindings;
use kernel::ffi::{c_int, c_ulong};
use kernel::prelude::*;

include!("bore_core.rs");

/// Log prefix used by `kernel::pr_info!` for this built-in Rust crate.
const __LOG_PREFIX: &[u8] = b"bore_rs\0";

/// Runtime sysctl toggle for BORE (`0` = disabled, `1` = enabled).
#[no_mangle]
pub static sched_bore: AtomicU8 = AtomicU8::new(DEFAULT_SCHED_BORE);

/// Runtime sysctl selecting burst penalty inheritance mode (`0`, `1`, `2`).
#[no_mangle]
pub static sched_burst_inherit_type: AtomicU8 = AtomicU8::new(DEFAULT_BURST_INHERIT_TYPE);

/// Runtime sysctl controlling slice protection bypass level (`0..=3`).
#[no_mangle]
pub static sched_burst_protect_slice_lv: AtomicU8 = AtomicU8::new(DEFAULT_BURST_PROTECT_SLICE_LV);

/// Runtime sysctl controlling binary smoothing shift for burst restarts (`0..=3`).
#[no_mangle]
pub static sched_burst_smoothness: AtomicU8 = AtomicU8::new(DEFAULT_BURST_SMOOTHNESS);

/// Runtime sysctl controlling log2 burst penalty offset (`0..=63`).
#[no_mangle]
pub static sched_burst_penalty_offset: AtomicU8 = AtomicU8::new(DEFAULT_BURST_PENALTY_OFFSET);

/// Runtime sysctl controlling fixed-point burst penalty scale (`0..=4095`).
#[no_mangle]
pub static sched_burst_penalty_scale: AtomicU32 = AtomicU32::new(DEFAULT_BURST_PENALTY_SCALE);

/// Runtime sysctl controlling burst cache lifetime in nanoseconds.
#[no_mangle]
pub static sched_burst_cache_lifetime: AtomicU32 = AtomicU32::new(DEFAULT_BURST_CACHE_LIFETIME_NS);

/// Runtime sysctl capping sleep wakeup credit in microseconds (`0` = disabled).
#[no_mangle]
pub static sched_credit_cap_us: AtomicU32 = AtomicU32::new(DEFAULT_CREDIT_CAP_US);

/// Runtime sysctl toggling BORE-aware LLC/3D V-Cache previous-CPU preference.
#[no_mangle]
pub static sched_bore_cache_bias: AtomicU8 = AtomicU8::new(DEFAULT_BORE_CACHE_BIAS);

/// Runtime sysctl toggling v3 mathematical optimizations (minimax log2, EOQ vslice,
/// concave sleep credit, renewal duty-cycle hysteresis, active-weighted burst cache).
#[no_mangle]
pub static sched_bore_math_opt: AtomicU8 = AtomicU8::new(DEFAULT_BORE_MATH_OPT);

/// Zero-cost check for a C `DEFINE_STATIC_KEY_TRUE` jump label.
///
/// On x86-64 with `CONFIG_JUMP_LABEL=y`, `arch_static_branch!(key, true)`
/// jumps when the key is *disabled*, so we invert the result to match
/// Linux's `static_branch_likely()`.
macro_rules! bore_key_true {
    ($key:path) => {{
        #[cfg(not(CONFIG_JUMP_LABEL))]
        {
            // SAFETY: `$key` is a valid `static_key_true` defined in `bore_ffi.c`.
            let k = ::core::ptr::addr_of!($key);
            unsafe {
                ::kernel::bindings::static_key_count(
                    ::core::ptr::addr_of!((*k).key).cast_mut(),
                ) > 0
            }
        }
        #[cfg(CONFIG_JUMP_LABEL)]
        {
            // SAFETY: `$key` is a valid `static_key_true` defined in `bore_ffi.c`.
            !unsafe {
                ::kernel::jump_label::arch_static_branch!(
                    $key,
                    ::kernel::bindings::static_key_true,
                    key,
                    true
                )
            }
        }
    }};
}

/// Zero-cost check for a C `DEFINE_STATIC_KEY_FALSE` jump label.
macro_rules! bore_key_false {
    ($key:path) => {{
        #[cfg(not(CONFIG_JUMP_LABEL))]
        {
            // SAFETY: `$key` is a valid `static_key_false` defined in `bore_ffi.c`.
            let k = ::core::ptr::addr_of!($key);
            unsafe {
                ::kernel::bindings::static_key_count(
                    ::core::ptr::addr_of!((*k).key).cast_mut(),
                ) > 0
            }
        }
        #[cfg(CONFIG_JUMP_LABEL)]
        {
            // SAFETY: `$key` is a valid `static_key_false` defined in `bore_ffi.c`.
            unsafe {
                ::kernel::jump_label::arch_static_branch!(
                    $key,
                    ::kernel::bindings::static_key_false,
                    key,
                    false
                )
            }
        }
    }};
}

#[inline]
fn bore_enabled() -> bool {
    bore_key_true!(bindings::sched_bore_key)
}

#[inline]
fn protect_slice_cond_enabled() -> bool {
    bore_key_true!(bindings::sched_burst_protect_slice_cond_key)
}

#[inline]
fn protect_slice_prefer_enabled() -> bool {
    bore_key_false!(bindings::sched_burst_protect_slice_prefer_key)
}

#[inline]
fn read_once_u64(ptr: *const u64) -> u64 {
    // SAFETY: Caller guarantees `ptr` points to an aligned, valid `u64` field.
    unsafe { core::ptr::read_volatile(ptr) }
}

#[inline]
fn write_once_u64(ptr: *mut u64, val: u64) {
    // SAFETY: Caller guarantees `ptr` points to an aligned, writable `u64` field.
    unsafe { core::ptr::write_volatile(ptr, val) }
}

#[inline]
fn read_once_u32(ptr: *const u32) -> u32 {
    // SAFETY: Caller guarantees `ptr` points to an aligned, valid `u32` field.
    unsafe { core::ptr::read_volatile(ptr) }
}

#[inline]
fn read_rcu_ptr<T>(ptr: *const *mut T) -> *mut T {
    // SAFETY: Caller holds RCU read lock; on x86-64 TSO a volatile pointer load
    // satisfies `rcu_dereference()` / `rcu_access_pointer()` ordering.
    unsafe { core::ptr::read_volatile(ptr) }
}

#[inline]
fn set_static_key(key_id: u32, enable: bool) {
    // SAFETY: `bore_ffi_set_static_key` accepts any `BORE_KEY_*` identifier.
    unsafe { bindings::bore_ffi_set_static_key(key_id, enable) };
}

/// SAFETY: Caller must guarantee `p` is a valid non-null `task_struct` pointer.
#[inline]
unsafe fn task_is_idle_policy(p: *mut bindings::task_struct) -> bool {
    // SAFETY: `p` is valid per caller contract.
    unsafe { (*p).policy == bindings::bore_consts_BORE_SCHED_IDLE }
}

/// SAFETY: Caller must guarantee `p` is either null or a valid `task_struct` pointer.
#[inline]
unsafe fn task_is_fair_eligible(p: *mut bindings::task_struct) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: `p` is non-null and valid per caller contract.
    unsafe {
        (*p).sched_class == core::ptr::addr_of!(bindings::fair_sched_class)
            && (*p).exit_state == 0
    }
}

/// SAFETY: Caller must guarantee `p` is a valid non-null `task_struct` pointer.
#[inline]
unsafe fn task_in_iowait(p: *mut bindings::task_struct) -> bool {
    // SAFETY: `p` is valid per caller contract.
    unsafe { (*p).in_iowait() != 0 }
}

/// SAFETY: Caller must guarantee `p` is a valid non-null `task_struct` pointer.
#[inline]
unsafe fn task_cgroup_frozen(p: *mut bindings::task_struct) -> bool {
    #[cfg(CONFIG_CGROUPS)]
    {
        // SAFETY: `p` is valid per caller contract.
        unsafe { (*p).frozen() != 0 }
    }
    #[cfg(not(CONFIG_CGROUPS))]
    {
        let _ = p;
        false
    }
}

/// SAFETY: Caller must hold RCU read lock and pass a valid non-null `p`.
#[inline]
unsafe fn real_parent_rcu(p: *mut bindings::task_struct) -> *mut bindings::task_struct {
    // SAFETY: `p` is valid under RCU.
    read_rcu_ptr(unsafe { core::ptr::addr_of!((*p).real_parent) })
}

/// SAFETY: Caller must hold RCU read lock and pass a valid non-null `p`.
#[inline]
unsafe fn first_child_rcu(p: *mut bindings::task_struct) -> *mut bindings::task_struct {
    // SAFETY: `p` is valid under RCU.
    let head = unsafe { core::ptr::addr_of!((*p).children) };
    // SAFETY: `head` points to `p->children`.
    let next = read_rcu_ptr(unsafe { core::ptr::addr_of!((*head).next) });
    if next.is_null() || next as *const bindings::list_head == head {
        return core::ptr::null_mut();
    }
    // SAFETY: `next` points to `child->sibling` within a live RCU-protected `task_struct`.
    unsafe {
        (next as *mut u8)
            .sub(core::mem::offset_of!(bindings::task_struct, sibling))
            .cast::<bindings::task_struct>()
    }
}

/// SAFETY: Caller must hold RCU read lock and pass valid `parent` and `child`.
#[inline]
unsafe fn next_child_rcu(
    parent: *mut bindings::task_struct,
    child: *mut bindings::task_struct,
) -> *mut bindings::task_struct {
    // SAFETY: `parent` and `child` are valid under RCU.
    let head = unsafe { core::ptr::addr_of!((*parent).children) };
    // SAFETY: `child` is valid under RCU.
    let next = read_rcu_ptr(unsafe { core::ptr::addr_of!((*child).sibling.next) });
    if next.is_null() || next as *const bindings::list_head == head {
        return core::ptr::null_mut();
    }
    // SAFETY: `next` points to `sibling` within the next child `task_struct`.
    unsafe {
        (next as *mut u8)
            .sub(core::mem::offset_of!(bindings::task_struct, sibling))
            .cast::<bindings::task_struct>()
    }
}

/// Mirrors Linux 7.4 `next_thread(p)` from `include/linux/sched/signal.h`.
///
/// SAFETY: Caller must hold RCU read lock and pass a valid non-null `p`.
#[inline]
unsafe fn next_thread_rcu(p: *mut bindings::task_struct) -> *mut bindings::task_struct {
    // SAFETY: `p` is valid under RCU.
    let sig = read_rcu_ptr(unsafe { core::ptr::addr_of!((*p).signal) });
    if sig.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: `sig` is non-null and valid under RCU.
    let head = unsafe { core::ptr::addr_of!((*sig).thread_head) };
    // SAFETY: `p` is valid under RCU.
    let next = read_rcu_ptr(unsafe { core::ptr::addr_of!((*p).thread_node.next) });
    if next.is_null() || next as *const bindings::list_head == head {
        // SAFETY: Wrap back to `p->group_leader` matching upstream `next_thread()`.
        return read_rcu_ptr(unsafe { core::ptr::addr_of!((*p).group_leader) });
    }
    // SAFETY: `next` points to `thread_node` within the next `task_struct`.
    unsafe {
        (next as *mut u8)
            .sub(core::mem::offset_of!(bindings::task_struct, thread_node))
            .cast::<bindings::task_struct>()
    }
}

#[inline]
fn notify_power_interactive() {
    #[cfg(CONFIG_RINGO_POWER_RS)]
    // SAFETY: Pure lock-free per-CPU monotonic timestamp store.
    unsafe {
        bindings::ringo_power_notify_cpu_interactive_now();
    }
}

/// SAFETY: Caller must guarantee `p` is a valid non-null `task_struct` pointer.
#[inline]
unsafe fn task_bore_prio(p: *mut bindings::task_struct) -> u8 {
    // SAFETY: `p` is valid per caller contract.
    let (static_prio, penalty) = unsafe { ((*p).static_prio, (*p).bore.penalty) };
    calc_effective_prio(
        static_prio,
        bindings::bore_consts_BORE_MAX_RT_PRIO as i32,
        penalty,
        bore_enabled(),
    )
}

/// SAFETY: Caller must hold the appropriate rq lock if `p->se.on_rq != 0`.
unsafe fn reweight_task_by_prio(p: *mut bindings::task_struct, prio: u8) {
    // SAFETY: `p` is valid per caller contract.
    if unsafe { task_is_idle_policy(p) } {
        return;
    }

    let (weight, inv_weight) = calc_load_weight(i32::from(prio));
    let mut lw = bindings::load_weight {
        weight: weight as c_ulong,
        inv_weight,
    };

    // SAFETY: `p` is valid per caller contract.
    if unsafe { (*p).se.on_rq } != 0 {
        // SAFETY: `stop_update` prevents re-entrant burst updates during
        // `reweight_task_fair()` -> `update_curr_fair()`.
        unsafe {
            (*p).bore.stop_update = true;
            bindings::bore_ffi_reweight_task_fair(p, core::ptr::addr_of_mut!(lw));
            (*p).bore.stop_update = false;
        }
    } else {
        // SAFETY: Task is not on a runqueue, so updating its load weight fields directly is safe.
        unsafe {
            (*p).se.load.weight = lw.weight;
            (*p).se.load.inv_weight = lw.inv_weight;
        }
    }
}

/// SAFETY: Caller must guarantee `p` is a valid non-null `task_struct` pointer.
unsafe fn update_penalty(p: *mut bindings::task_struct) {
    // SAFETY: `p` is valid per caller contract.
    let prev_prio = unsafe { task_bore_prio(p) };
    // SAFETY: `p` is valid per caller contract.
    let (curr_p, prev_p, flags) =
        unsafe { ((*p).bore.curr_penalty, (*p).bore.prev_penalty, (*p).flags) };
    let is_kthread = (flags & bindings::bore_consts_BORE_PF_KTHREAD) != 0;

    // SAFETY: `p` is valid per caller contract.
    unsafe {
        (*p).bore.penalty = calc_updated_penalty(curr_p, prev_p, is_kthread);
    }

    // SAFETY: `p` is valid per caller contract.
    let new_prio = unsafe { task_bore_prio(p) };
    if new_prio != prev_prio {
        // SAFETY: Caller holds task/rq context matching `bore_run`/`bore_sleep`/`bore_yield`/`bore_fork`.
        unsafe { reweight_task_by_prio(p, new_prio) };
    }
}

/// SAFETY: Caller must guarantee `p` is a valid non-null `task_struct` pointer.
unsafe fn restart_burst(p: *mut bindings::task_struct) {
    let smoothness = sched_burst_smoothness.load(Ordering::Relaxed);
    let math_opt = sched_bore_math_opt.load(Ordering::Relaxed) != 0;
    // SAFETY: `p` is valid per caller contract.
    let (curr_p, prev_p, burst_time, prev_run, sleep_ewma, prev_mad) = unsafe {
        (
            (*p).bore.curr_penalty,
            (*p).bore.prev_penalty,
            (*p).bore.burst_time,
            (*p).bore.run_ewma_us,
            (*p).bore.sleep_ewma_us,
            (*p).bore.penalty_mad,
        )
    };
    let run_sample_us = ((burst_time >> 10).min(1_000_000)) as u32;
    let new_run = ewma_u32_alpha4(prev_run, run_sample_us);
    let mad_sample = curr_p.abs_diff(prev_p);
    let new_mad = ewma_u16_alpha4(prev_mad, mad_sample);
    let duty_q8 = calc_duty_cycle_q8(new_run, sleep_ewma);
    let smoothed =
        smooth_penalty_v3(u32::from(curr_p), u32::from(prev_p), smoothness, duty_q8, new_mad, math_opt)
            as u16;
    // SAFETY: `p` is valid per caller contract.
    unsafe {
        (*p).bore.run_ewma_us = new_run;
        (*p).bore.penalty_mad = new_mad;
        (*p).bore.duty_q8 = duty_q8;
        (*p).bore.prev_penalty = smoothed;
        (*p).bore.curr_penalty = 0;
        (*p).bore.burst_time = 0;
        update_penalty(p);
    }
}

/// SAFETY: Caller must guarantee `p` is a valid non-null `task_struct` pointer.
unsafe fn stop_is_voluntary(p: *mut bindings::task_struct) -> bool {
    // SAFETY: `p` is valid per caller contract.
    if unsafe { task_in_iowait(p) } {
        return true;
    }
    // SAFETY: `p` is valid per caller contract.
    let state = read_once_u32(unsafe { core::ptr::addr_of!((*p).__state) });
    if (state & bindings::bore_consts_BORE_FORCED_STOP_MASK) != 0 {
        return false;
    }
    // SAFETY: `p` is valid per caller contract.
    !unsafe { task_cgroup_frozen(p) }
}

/// SAFETY: Caller must hold RCU read lock and pass a valid `p`.
unsafe fn has_more_children(p: *mut bindings::task_struct, limit: u32) -> bool {
    let mut thread = p;
    let mut count = 0u32;
    let mut thread_count = 0u32;

    loop {
        // SAFETY: RCU read lock is held by caller; `thread` is a valid task.
        let mut child = unsafe { first_child_rcu(thread) };
        while !child.is_null() {
            // SAFETY: `child` is RCU-protected and non-null.
            if unsafe { real_parent_rcu(child) } != thread {
                break;
            }
            count += 1;
            if count > limit {
                return true;
            }
            // SAFETY: `child` is still RCU-protected and belongs to `thread->children`.
            child = unsafe { next_child_rcu(thread, child) };
        }
        // SAFETY: RCU read lock is held; walk thread group ring bounded by `BURST_CACHE_THREAD_LIMIT`.
        thread = unsafe { next_thread_rcu(thread) };
        thread_count += 1;
        if thread.is_null() || thread == p || thread_count >= BURST_CACHE_THREAD_LIMIT {
            break;
        }
    }

    false
}

/// SAFETY: Caller must hold RCU read lock; `bc` and `leader` must be valid.
unsafe fn update_burst_cache(
    bc: *mut bindings::bore_bc,
    leader: *mut bindings::task_struct,
    count: u32,
    total: u32,
    active_count: u32,
    active_total: u32,
    now: u64,
) {
    // SAFETY: `leader` is valid per caller contract.
    let leader_penalty = unsafe { (*leader).bore.penalty };
    let new_val = if sched_bore_math_opt.load(Ordering::Relaxed) != 0 {
        BoreBc::updated_value_v3(leader_penalty, count, total, active_count, active_total, now)
    } else {
        BoreBc::updated_value(leader_penalty, count, total, now)
    };
    // SAFETY: `bc` is valid per caller contract.
    write_once_u64(unsafe { core::ptr::addr_of_mut!((*bc).value) }, new_val);
}

/// SAFETY: Caller must hold RCU read lock and pass a valid `p`.
unsafe fn update_subtree_cache(p: *mut bindings::task_struct, use_leaves: bool, now: u64) {
    // SAFETY: `p` is valid per caller contract.
    let leader = unsafe { (*p).group_leader };
    if leader.is_null() {
        return;
    }

    let mut thread = p;
    let mut count = 0u32;
    let mut total = 0u32;
    let mut active_count = 0u32;
    let mut active_total = 0u32;
    let mut scan_count = 0u32;
    let mut thread_count = 0u32;

    'outer: loop {
        // SAFETY: RCU read lock is held by caller.
        let mut child = unsafe { first_child_rcu(thread) };
        while !child.is_null() {
            // SAFETY: `child` is RCU-protected and non-null.
            if unsafe { real_parent_rcu(child) } != thread {
                break;
            }
            if count >= BURST_CACHE_SAMPLE_LIMIT || scan_count >= BURST_CACHE_SCAN_LIMIT {
                break 'outer;
            }
            scan_count += 1;

            let mut sample = child;
            if use_leaves {
                let mut depth = 0u32;
                while depth < BURST_CACHE_SCAN_LIMIT {
                    // SAFETY: RCU read lock is held; descend child list boundedly.
                    let next = unsafe { first_child_rcu(sample) };
                    if next.is_null() {
                        break;
                    }
                    sample = next;
                    depth += 1;
                }
            }

            // SAFETY: `sample` is RCU-protected and non-null.
            if unsafe { task_is_fair_eligible(sample) } {
                count += 1;
                // SAFETY: `sample` is valid under RCU.
                let pen = u32::from(unsafe { (*sample).bore.penalty });
                total = total.wrapping_add(pen);
                if pen > 0 {
                    active_count += 1;
                    active_total = active_total.wrapping_add(pen);
                }
            }

            // SAFETY: `child` is valid under RCU.
            child = unsafe { next_child_rcu(thread, child) };
        }

        // SAFETY: RCU read lock is held.
        thread = unsafe { next_thread_rcu(thread) };
        thread_count += 1;
        if thread.is_null() || thread == p || thread_count >= BURST_CACHE_THREAD_LIMIT {
            break;
        }
    }

    // SAFETY: `leader` is valid under RCU.
    unsafe {
        update_burst_cache(
            core::ptr::addr_of_mut!((*leader).bore.subtree),
            leader,
            count,
            total,
            active_count,
            active_total,
            now,
        );
    }
}

/// SAFETY: Caller must hold RCU read lock and pass a valid `parent`.
unsafe fn inherit_from_parent(
    mut parent: *mut bindings::task_struct,
    clone_flags: u64,
    now: u64,
) -> u32 {
    if (clone_flags & u64::from(bindings::bore_consts_BORE_CLONE_PARENT)) != 0 {
        // SAFETY: RCU read lock is held by caller.
        parent = unsafe { real_parent_rcu(parent) };
    }
    if parent.is_null() {
        return 0;
    }
    // SAFETY: `parent` is valid under RCU.
    let leader = unsafe { (*parent).group_leader };
    if leader.is_null() {
        return 0;
    }
    let lifetime = sched_burst_cache_lifetime.load(Ordering::Relaxed);
    // SAFETY: `leader` is valid under RCU.
    let bc = unsafe { core::ptr::addr_of_mut!((*leader).bore.subtree) };
    // SAFETY: `bc` points to `leader->bore.subtree`.
    let raw = read_once_u64(unsafe { core::ptr::addr_of!((*bc).value) });
    if BoreBc::is_expired(raw, now, lifetime) {
        // SAFETY: RCU read lock is held; `parent` is valid.
        unsafe { update_subtree_cache(parent, false, now) };
    }
    // SAFETY: `bc` points to `leader->bore.subtree`.
    u32::from(BoreBc::penalty(read_once_u64(unsafe {
        core::ptr::addr_of!((*bc).value)
    })))
}

/// SAFETY: Caller must hold RCU read lock and pass a valid `parent`.
unsafe fn inherit_from_ancestor_hub(
    parent: *mut bindings::task_struct,
    clone_flags: u64,
    now: u64,
) -> u32 {
    let lifetime = sched_burst_cache_lifetime.load(Ordering::Relaxed);
    let mut ancestor = parent;
    let mut known_children = 0u32;

    if (clone_flags & u64::from(bindings::bore_consts_BORE_CLONE_PARENT)) != 0 {
        // SAFETY: RCU read lock is held.
        ancestor = unsafe { real_parent_rcu(ancestor) };
        known_children = 1;
    }

    let mut steps = 0u32;
    while !ancestor.is_null() && steps < BURST_CACHE_SCAN_LIMIT {
        // SAFETY: RCU read lock is held; `ancestor` is valid.
        let next = unsafe { real_parent_rcu(ancestor) };
        if next.is_null() || next == ancestor {
            break;
        }
        // SAFETY: `ancestor` is valid under RCU.
        let leader = unsafe { (*ancestor).group_leader };
        if leader.is_null() {
            break;
        }
        // SAFETY: `leader` is valid under RCU.
        let raw = read_once_u64(unsafe { core::ptr::addr_of!((*leader).bore.subtree.value) });
        if !BoreBc::is_expired(raw, now, lifetime) {
            break;
        }
        // SAFETY: RCU read lock is held; `ancestor` is valid.
        if unsafe { has_more_children(ancestor, known_children) } {
            break;
        }
        ancestor = next;
        known_children = 1;
        steps += 1;
    }

    if ancestor.is_null() {
        return 0;
    }
    // SAFETY: `ancestor` is valid under RCU.
    let leader = unsafe { (*ancestor).group_leader };
    if leader.is_null() {
        return 0;
    }
    // SAFETY: `leader` is valid under RCU.
    let bc = unsafe { core::ptr::addr_of_mut!((*leader).bore.subtree) };
    // SAFETY: `bc` points to `leader->bore.subtree`.
    let raw = read_once_u64(unsafe { core::ptr::addr_of!((*bc).value) });
    if BoreBc::is_expired(raw, now, lifetime) {
        // SAFETY: RCU read lock is held; `ancestor` is valid.
        unsafe { update_subtree_cache(ancestor, true, now) };
    }
    // SAFETY: `bc` points to `leader->bore.subtree`.
    u32::from(BoreBc::penalty(read_once_u64(unsafe {
        core::ptr::addr_of!((*bc).value)
    })))
}

/// SAFETY: Caller must hold RCU read lock and pass a valid `parent`.
unsafe fn inherit_from_thread_group(parent: *mut bindings::task_struct, now: u64) -> u32 {
    // SAFETY: `parent` is valid under RCU.
    let leader = unsafe { (*parent).group_leader };
    if leader.is_null() {
        return 0;
    }
    let lifetime = sched_burst_cache_lifetime.load(Ordering::Relaxed);
    // SAFETY: `leader` is valid under RCU.
    let bc = unsafe { core::ptr::addr_of_mut!((*leader).bore.group) };
    // SAFETY: `bc` points to `leader->bore.group`.
    let raw = read_once_u64(unsafe { core::ptr::addr_of!((*bc).value) });

    if BoreBc::is_expired(raw, now, lifetime) {
        let mut sibling = leader;
        let mut count = 0u32;
        let mut total = 0u32;
        let mut active_count = 0u32;
        let mut active_total = 0u32;
        let mut scan_count = 0u32;

        loop {
            if count >= BURST_CACHE_SAMPLE_LIMIT || scan_count >= BURST_CACHE_SCAN_LIMIT {
                break;
            }
            scan_count += 1;
            // SAFETY: `sibling` is valid under RCU.
            if unsafe { task_is_fair_eligible(sibling) } {
                count += 1;
                // SAFETY: `sibling` is valid under RCU.
                let pen = u32::from(unsafe { (*sibling).bore.penalty });
                total = total.wrapping_add(pen);
                if pen > 0 {
                    active_count += 1;
                    active_total = active_total.wrapping_add(pen);
                }
            }
            // SAFETY: RCU read lock is held.
            sibling = unsafe { next_thread_rcu(sibling) };
            if sibling.is_null() || sibling == leader {
                break;
            }
        }

        // SAFETY: `bc` and `leader` are valid under RCU.
        unsafe { update_burst_cache(bc, leader, count, total, active_count, active_total, now) };
    }

    // SAFETY: `bc` points to `leader->bore.group`.
    u32::from(BoreBc::penalty(read_once_u64(unsafe {
        core::ptr::addr_of!((*bc).value)
    })))
}

/// SAFETY: Caller must hold RCU read lock and pass a valid `parent`.
unsafe fn inherited_penalty(
    parent: *mut bindings::task_struct,
    clone_flags: u64,
    now: u64,
) -> u32 {
    if (clone_flags & u64::from(bindings::bore_consts_BORE_CLONE_THREAD)) != 0 {
        // SAFETY: RCU read lock is held; `parent` is valid.
        return unsafe { inherit_from_thread_group(parent, now) };
    }
    if !bore_key_true!(bindings::sched_burst_inherit_key) {
        return 0;
    }
    if bore_key_true!(bindings::sched_burst_ancestor_key) {
        // SAFETY: RCU read lock is held; `parent` is valid.
        unsafe { inherit_from_ancestor_hub(parent, clone_flags, now) }
    } else {
        // SAFETY: RCU read lock is held; `parent` is valid.
        unsafe { inherit_from_parent(parent, clone_flags, now) }
    }
}

/// Populates a Linux `struct load_weight` for the given BORE effective priority.
///
/// # Safety
///
/// `lw` must be a valid writable pointer to `struct load_weight`.
#[export]
pub unsafe extern "C" fn bore_load_weight(prio: c_int, lw: *mut bindings::load_weight) {
    if lw.is_null() {
        return;
    }
    let (weight, inv_weight) = calc_load_weight(prio);
    // SAFETY: `lw` is non-null and writable per caller contract.
    unsafe {
        (*lw).weight = weight as c_ulong;
        (*lw).inv_weight = inv_weight;
    }
}

/// Returns the BORE effective priority index for task `p`.
///
/// # Safety
///
/// `p` must be a valid pointer to `struct task_struct`.
#[export]
pub unsafe extern "C" fn bore_prio(p: *mut bindings::task_struct) -> u8 {
    if p.is_null() {
        return 20;
    }
    // SAFETY: `p` is non-null and valid per caller contract.
    unsafe { task_bore_prio(p) }
}

/// Reweights task `p` according to its current BORE effective priority.
///
/// # Safety
///
/// Caller must hold `p`'s runqueue lock (or guarantee `p` is not running).
#[export]
pub unsafe extern "C" fn bore_reweight_task(p: *mut bindings::task_struct) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` is valid and caller holds rq lock per contract.
    unsafe {
        let prio = task_bore_prio(p);
        reweight_task_by_prio(p, prio);
    }
}

/// Accounts `delta_exec` nanoseconds of continuous runtime to task `p`.
///
/// # Safety
///
/// `p` must be a valid `struct task_struct` pointer with its rq lock held.
#[export]
pub unsafe extern "C" fn bore_run(p: *mut bindings::task_struct, delta_exec: u64) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` is valid per caller contract.
    if unsafe { (*p).bore.stop_update } {
        return;
    }
    // SAFETY: `p` is valid and exclusively locked by its rq lock.
    let burst_time = unsafe {
        let next = (*p).bore.burst_time.wrapping_add(delta_exec);
        (*p).bore.burst_time = next;
        next
    };

    let offset = sched_burst_penalty_offset.load(Ordering::Relaxed);
    let scale = sched_burst_penalty_scale.load(Ordering::Relaxed);
    let curr_penalty = calc_burst_penalty(burst_time, offset, scale) as u16;

    // SAFETY: `p` is valid per caller contract.
    unsafe {
        (*p).bore.curr_penalty = curr_penalty;
        if curr_penalty > (*p).bore.prev_penalty {
            update_penalty(p);
        }
    }
}

/// Records task sleep and restarts the burst window on voluntary stops.
///
/// # Safety
///
/// `p` must be a valid `struct task_struct` pointer with its rq lock held.
#[export]
pub unsafe extern "C" fn bore_sleep(p: *mut bindings::task_struct, bore_flags: u32, now: u64) {
    if p.is_null() {
        return;
    }
    if (bore_flags & bindings::bore_consts_BORE_SLEEP_FLAG_SLEEP) == 0
        || (bore_flags & bindings::bore_consts_BORE_SLEEP_FLAG_AWAKE) != 0
    {
        return;
    }
    // SAFETY: `p` is valid and locked by its rq lock.
    unsafe {
        (*p).bore.sleep_start = now;
        if stop_is_voluntary(p) {
            restart_burst(p);
            let score = bore_score_from_penalty((*p).bore.penalty);
            if (*p).bore.futex_waiting || score <= DEFAULT_BORE_INTERACTIVE_SCORE_MAX {
                notify_power_interactive();
            }
        }
    }
}

/// Applies bounded sleep wakeup deadline credit to task `p`.
///
/// # Safety
///
/// `p` must be a valid `struct task_struct` pointer with its rq lock held.
#[export]
pub unsafe extern "C" fn bore_wake(p: *mut bindings::task_struct, now: u64) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` is valid and locked by its rq lock.
    let (sleep_start, penalty, futex_waiting) =
        unsafe { ((*p).bore.sleep_start, (*p).bore.penalty, (*p).bore.futex_waiting) };
    if futex_waiting || bore_score_from_penalty(penalty) <= DEFAULT_BORE_INTERACTIVE_SCORE_MAX {
        notify_power_interactive();
    }
    if sleep_start == 0 {
        return;
    }
    let slept = now.wrapping_sub(sleep_start) as i64;
    if slept <= 0 {
        return;
    }
    let sleep_sample_us = (((slept as u64) >> 10).min(1_000_000)) as u32;
    let math_opt = sched_bore_math_opt.load(Ordering::Relaxed) != 0;
    // SAFETY: `p` is valid and locked by its rq lock.
    let (prev_sleep, run_ewma) =
        unsafe { ((*p).bore.sleep_ewma_us, (*p).bore.run_ewma_us) };
    let new_sleep = ewma_u32_alpha4(prev_sleep, sleep_sample_us);
    let duty_q8 = calc_duty_cycle_q8(run_ewma, new_sleep);
    unsafe {
        (*p).bore.sleep_start = 0;
        (*p).bore.sleep_ewma_us = new_sleep;
        (*p).bore.duty_q8 = duty_q8;
    }

    let credit = calc_sleep_credit_concave_ns(
        slept,
        sched_credit_cap_us.load(Ordering::Relaxed),
        duty_q8,
        math_opt,
    );
    // SAFETY: `p` is valid and locked by its rq lock.
    unsafe {
        if credit != 0 && (*p).se.deadline > credit {
            (*p).se.deadline -= credit;
        }
    }
}

/// Restarts the burst window of a yielding task and rescales its deadline.
///
/// # Safety
///
/// `p` must be a valid `struct task_struct` pointer with its rq lock held.
#[export]
pub unsafe extern "C" fn bore_yield(p: *mut bindings::task_struct) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` is valid and locked by its rq lock.
    let (vremain, old_prio) = unsafe {
        let rem = (*p).se.deadline.wrapping_sub((*p).se.vruntime) as i64;
        (rem, task_bore_prio(p))
    };
    // SAFETY: `p` is valid and locked by its rq lock.
    unsafe { restart_burst(p) };
    // SAFETY: `p` is valid and locked by its rq lock.
    let new_prio = unsafe { task_bore_prio(p) };

    if old_prio > new_prio {
        let abs_rem = vremain.unsigned_abs();
        let rescaled = rescale_slice(abs_rem, old_prio, new_prio);
        let vscaled = if vremain < 0 {
            rescaled.wrapping_neg()
        } else {
            rescaled
        };
        // SAFETY: `p` is valid and locked by its rq lock.
        unsafe {
            (*p).se.deadline = (*p).se.vruntime.wrapping_add(vscaled);
        }
    }
}

/// Re-applies BORE load weighting when a task switches to `fair_sched_class`.
///
/// # Safety
///
/// `p` must be a valid `struct task_struct` pointer with its rq lock held.
#[export]
pub unsafe extern "C" fn bore_switched_to_fair(p: *mut bindings::task_struct) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` is valid and caller holds rq lock.
    unsafe { bindings::bore_ffi_set_load_weight(p, true) };
}

/// Initializes a forked child task's BORE context with inherited burst penalty.
///
/// # Safety
///
/// `p` and `parent` must be valid `struct task_struct` pointers.
#[export]
pub unsafe extern "C" fn bore_fork(
    p: *mut bindings::task_struct,
    parent: *mut bindings::task_struct,
    clone_flags: u64,
    now: u64,
) {
    if !bore_enabled() || p.is_null() || parent.is_null() {
        return;
    }
    // SAFETY: `p` is valid per caller contract.
    if !unsafe { task_is_fair_eligible(p) } {
        return;
    }

    // SAFETY: Protect sibling/parent list traversal with inlined RCU read lock.
    unsafe { bindings::rcu_read_lock() };
    // SAFETY: RCU read lock is held; `parent` is valid.
    let inherited = unsafe { inherited_penalty(parent, clone_flags, now) };
    // SAFETY: Balances `rcu_read_lock()` above.
    unsafe { bindings::rcu_read_unlock() };
    // SAFETY: `p` is a newly forked task not yet visible on any runqueue.
    unsafe {
        let prev = u32::from((*p).bore.prev_penalty).max(inherited) as u16;
        (*p).bore.prev_penalty = prev;
        (*p).bore.curr_penalty = 0;
        (*p).bore.burst_time = 0;
        (*p).bore.sleep_start = 0;
        (*p).bore.stop_update = false;
        (*p).bore.futex_waiting = false;
        (*p).bore.run_ewma_us = 0;
        (*p).bore.sleep_ewma_us = 0;
        (*p).bore.penalty_mad = 0;
        (*p).bore.duty_q8 = 0;
        (*p).bore._pad = 0;
        (*p).bore.subtree.value = 0;
        (*p).bore.group.value = 0;
        update_penalty(p);
    }
}

/// Initializes the Ringo BORE-RS scheduler during `sched_init()`.
///
/// # Safety
///
/// Must be called once during early single-CPU scheduler initialization.
#[export]
pub unsafe extern "C" fn bore_init() {
    pr_info!(
        "{} {} (pure Rust v4: minimax log2 + EOQ vslice + concave credit + MAD Kalman hysteresis + active BC + Intel hybrid guard, based on BORE by {})\n",
        BORE_PROGNAME,
        BORE_VERSION,
        BORE_AUTHOR
    );

    // SAFETY: `init_task` is valid during `sched_init()`.
    let init = unsafe { bindings::bore_ffi_init_task() };
    if !init.is_null() {
        // SAFETY: Single-threaded boot init; zero-initialize `init_task.bore`.
        unsafe {
            (*init).bore.burst_time = 0;
            (*init).bore.sleep_start = 0;
            (*init).bore.prev_penalty = 0;
            (*init).bore.curr_penalty = 0;
            (*init).bore.penalty = 0;
            (*init).bore.stop_update = false;
            (*init).bore.futex_waiting = false;
            (*init).bore.run_ewma_us = 0;
            (*init).bore.sleep_ewma_us = 0;
            (*init).bore.penalty_mad = 0;
            (*init).bore.duty_q8 = 0;
            (*init).bore._pad = 0;
            (*init).bore.subtree.value = 0;
            (*init).bore.group.value = 0;
        }
    }

    // SAFETY: Static-key helpers are safe during/after `sched_init()`.
    unsafe {
        bore_sysctl_apply_inherit_type();
        bore_sysctl_apply_protect_slice_lv();
        bore_sysctl_apply_credit_cap();
    }
}

/// Computes the BORE base time slice in nanoseconds for a given `hz`.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn bore_calc_base_slice(min_base_slice_ns: u32, hz: u32) -> u32 {
    calc_base_slice_ns(min_base_slice_ns, hz)
}

/// Evaluates whether EEVDF slice protection remains active for the current entity.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn bore_allow_protect_slice(is_task: bool, futex_waiting: bool) -> bool {
    should_allow_protect_slice(
        bore_enabled(),
        protect_slice_cond_enabled(),
        protect_slice_prefer_enabled(),
        is_task,
        futex_waiting,
    )
}

/// Evaluates whether a heavier waking task may preempt current's protected slice.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn bore_do_preempt_weight(
    pse_weight: c_ulong,
    se_weight: c_ulong,
    pse_eligible: bool,
    pse_before_se: bool,
    se_eligible: bool,
) -> bool {
    should_preempt_weight(
        bore_enabled(),
        protect_slice_cond_enabled(),
        protect_slice_prefer_enabled(),
        pse_weight as u64,
        se_weight as u64,
        pse_eligible,
        pse_before_se,
        se_eligible,
    )
}

/// Computes the virtual slice offset used in `place_entity()`.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn bore_place_vslice(
    vslice: u64,
    is_initial_or_wakeup: bool,
    futex_waiting: bool,
    bore_score: u8,
) -> u64 {
    calc_place_vslice_v3(
        vslice,
        bore_enabled(),
        sched_bore_math_opt.load(Ordering::Relaxed) != 0,
        is_initial_or_wakeup,
        futex_waiting,
        bore_score,
    )
}

/// Returns `true` when `select_idle_sibling()` should prefer keeping `p` on its
/// previous idle CPU inside the same LLC / 3D V-Cache domain.
///
/// # Safety
///
/// `p` must be a valid pointer to `struct task_struct` or null.
#[export]
pub unsafe extern "C" fn bore_prefer_prev_llc(p: *mut bindings::task_struct) -> bool {
    if p.is_null() || !bore_enabled() {
        return false;
    }
    let bias_on = sched_bore_cache_bias.load(Ordering::Relaxed) != 0;
    // SAFETY: `p` is non-null and valid per caller contract.
    let (penalty, futex_waiting) = unsafe { ((*p).bore.penalty, (*p).bore.futex_waiting) };
    should_prefer_prev_llc(
        bore_score_from_penalty(penalty),
        futex_waiting,
        bias_on,
        DEFAULT_BORE_INTERACTIVE_SCORE_MAX,
    )
}

/// Applies changes to `kernel.sched_bore` and reweights all eligible tasks.
///
/// # Safety
///
/// Must be called from process context (sysctl write handler).
#[export]
pub unsafe extern "C" fn bore_sysctl_apply_enabled() {
    set_static_key(bindings::bore_consts_BORE_KEY_BORE, sched_bore.load(Ordering::Relaxed) != 0);
    // SAFETY: Process context per caller contract.
    unsafe { bindings::bore_ffi_readjust_all_tasks() };
}

/// Applies changes to `kernel.sched_burst_inherit_type` static keys.
///
/// # Safety
///
/// Always safe to call from sleepable context.
#[export]
pub unsafe extern "C" fn bore_sysctl_apply_inherit_type() {
    let (inherit, ancestor) =
        compute_inherit_key_states(sched_burst_inherit_type.load(Ordering::Relaxed));
    set_static_key(bindings::bore_consts_BORE_KEY_INHERIT, inherit);
    set_static_key(bindings::bore_consts_BORE_KEY_ANCESTOR, ancestor);
}

/// Applies changes to `kernel.sched_burst_protect_slice_lv` static keys.
///
/// # Safety
///
/// Always safe to call from sleepable context.
#[export]
pub unsafe extern "C" fn bore_sysctl_apply_protect_slice_lv() {
    let (cond, prefer) =
        compute_protect_slice_key_states(sched_burst_protect_slice_lv.load(Ordering::Relaxed));
    set_static_key(bindings::bore_consts_BORE_KEY_PROTECT_COND, cond);
    set_static_key(bindings::bore_consts_BORE_KEY_PROTECT_PREFER, prefer);
}

/// Applies changes to `kernel.sched_credit_cap_us` static key.
///
/// # Safety
///
/// Always safe to call from sleepable context.
#[export]
pub unsafe extern "C" fn bore_sysctl_apply_credit_cap() {
    let enable = sched_credit_cap_us.load(Ordering::Relaxed) != 0;
    set_static_key(bindings::bore_consts_BORE_KEY_CREDIT, enable);
}
