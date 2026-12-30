// SPDX-License-Identifier: GPL-2.0
//! Ringo NTSYNC-RS — in-kernel pure Rust state machine, deadlock-free lock
//! ordering, and cache-line-aligned per-CPU telemetry for `/dev/ntsync`.

use core::sync::atomic::{AtomicU64, Ordering};
use kernel::bindings;
use kernel::ffi::c_int;
use kernel::prelude::*;

include!("ntsync_core.rs");

const __LOG_PREFIX: &[u8] = b"ringo_ntsync_rs\0";

const PERCPU_SLOTS: usize = 256;

#[repr(align(64))]
struct PerCpuNtsyncStats {
    wait_any_fast: AtomicU64,
    wait_any_slow: AtomicU64,
    wait_all_fast: AtomicU64,
    wait_all_slow: AtomicU64,
    bore_sleeps: AtomicU64,
    sem_releases: AtomicU64,
    mutex_unlocks: AtomicU64,
    event_sets: AtomicU64,
    spin_hits: AtomicU64,
    wait_ewma_ns: AtomicU64,
}

impl PerCpuNtsyncStats {
    const fn new() -> Self {
        Self {
            wait_any_fast: AtomicU64::new(0),
            wait_any_slow: AtomicU64::new(0),
            wait_all_fast: AtomicU64::new(0),
            wait_all_slow: AtomicU64::new(0),
            bore_sleeps: AtomicU64::new(0),
            sem_releases: AtomicU64::new(0),
            mutex_unlocks: AtomicU64::new(0),
            event_sets: AtomicU64::new(0),
            spin_hits: AtomicU64::new(0),
            wait_ewma_ns: AtomicU64::new(0),
        }
    }
}

static PERCPU_STATS: [PerCpuNtsyncStats; PERCPU_SLOTS] =
    [const { PerCpuNtsyncStats::new() }; PERCPU_SLOTS];

#[inline]
unsafe fn state_from_c(st: *const bindings::ringo_ntsync_obj_state) -> Option<NtsyncObjState> {
    if st.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `st` is valid.
    let s = unsafe { &*st };
    Some(match s.kind {
        NTSYNC_KIND_SEM => NtsyncObjState::Semaphore {
            count: s.count,
            max: s.max,
        },
        NTSYNC_KIND_MUTEX => NtsyncObjState::Mutex {
            count: s.count,
            owner: s.owner,
            ownerdead: s.ownerdead != 0,
        },
        NTSYNC_KIND_EVENT => NtsyncObjState::Event {
            manual: s.manual != 0,
            signaled: s.signaled != 0,
        },
        _ => return None,
    })
}

#[inline]
unsafe fn write_state_to_c(st: *mut bindings::ringo_ntsync_obj_state, val: NtsyncObjState) {
    // SAFETY: Caller guarantees `st` is valid and writable.
    let s = unsafe { &mut *st };
    match val {
        NtsyncObjState::Semaphore { count, max } => {
            s.kind = NTSYNC_KIND_SEM;
            s.count = count;
            s.max = max;
        }
        NtsyncObjState::Mutex {
            count,
            owner,
            ownerdead,
        } => {
            s.kind = NTSYNC_KIND_MUTEX;
            s.count = count;
            s.owner = owner;
            s.ownerdead = u8::from(ownerdead);
        }
        NtsyncObjState::Event { manual, signaled } => {
            s.kind = NTSYNC_KIND_EVENT;
            s.manual = u8::from(manual);
            s.signaled = u8::from(signaled);
        }
    }
}

/// Returns `true` if the object is currently signaled for `owner`.
///
/// # Safety
///
/// Caller must hold the object lock and pass a valid `st` pointer.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_is_signaled(
    st: *const bindings::ringo_ntsync_obj_state,
    owner: u32,
) -> bool {
    // SAFETY: `st` is valid per caller contract.
    unsafe { state_from_c(st) }.is_some_and(|s| s.is_signaled(owner))
}

/// Attempts to acquire the object for `owner`.
///
/// # Safety
///
/// Caller must hold the object lock and pass valid `st` and `ownerdead_out`.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_try_acquire(
    st: *mut bindings::ringo_ntsync_obj_state,
    owner: u32,
    ownerdead_out: *mut bool,
) -> bool {
    // SAFETY: `st` is valid per caller contract.
    let Some(mut s) = (unsafe { state_from_c(st) }) else {
        return false;
    };
    let Some(dead) = s.try_acquire(owner) else {
        return false;
    };
    // SAFETY: `st` is valid and locked per caller contract.
    unsafe { write_state_to_c(st, s) };
    if !ownerdead_out.is_null() {
        // SAFETY: `ownerdead_out` is non-null and writable per caller contract.
        unsafe { *ownerdead_out = dead };
    }
    true
}

/// Releases `delta` semaphore permits.
///
/// # Safety
///
/// Caller must hold the object lock and pass valid pointers.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_sem_release(
    st: *mut bindings::ringo_ntsync_obj_state,
    delta: u32,
    prev_out: *mut u32,
) -> c_int {
    // SAFETY: `st` is valid per caller contract.
    let Some(mut s) = (unsafe { state_from_c(st) }) else {
        return NTSYNC_EINVAL;
    };
    match s.sem_release(delta) {
        Ok(prev) => {
            // SAFETY: `st` is locked and writable per caller contract.
            unsafe { write_state_to_c(st, s) };
            if !prev_out.is_null() {
                // SAFETY: `prev_out` is non-null and writable.
                unsafe { *prev_out = prev };
            }
            0
        }
        Err(e) => e,
    }
}

/// Unlocks a mutex owned by `owner`.
///
/// # Safety
///
/// Caller must hold the object lock and pass valid pointers.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_mutex_unlock(
    st: *mut bindings::ringo_ntsync_obj_state,
    owner: u32,
    prev_out: *mut u32,
) -> c_int {
    // SAFETY: `st` is valid per caller contract.
    let Some(mut s) = (unsafe { state_from_c(st) }) else {
        return NTSYNC_EINVAL;
    };
    match s.mutex_unlock(owner) {
        Ok(prev) => {
            // SAFETY: `st` is locked and writable.
            unsafe { write_state_to_c(st, s) };
            if !prev_out.is_null() {
                // SAFETY: `prev_out` is non-null and writable.
                unsafe { *prev_out = prev };
            }
            0
        }
        Err(e) => e,
    }
}

/// Marks a mutex owned by `owner` as ownerdead.
///
/// # Safety
///
/// Caller must hold the object lock and pass a valid `st`.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_mutex_kill(
    st: *mut bindings::ringo_ntsync_obj_state,
    owner: u32,
) -> c_int {
    // SAFETY: `st` is valid per caller contract.
    let Some(mut s) = (unsafe { state_from_c(st) }) else {
        return NTSYNC_EINVAL;
    };
    match s.mutex_kill(owner) {
        Ok(()) => {
            // SAFETY: `st` is locked and writable.
            unsafe { write_state_to_c(st, s) };
            0
        }
        Err(e) => e,
    }
}

/// Sets an event (or checks previous state for pulse).
///
/// # Safety
///
/// Caller must hold the object lock and pass a valid `st`.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_event_set(
    st: *mut bindings::ringo_ntsync_obj_state,
    pulse: bool,
) -> u32 {
    // SAFETY: `st` is valid per caller contract.
    let Some(mut s) = (unsafe { state_from_c(st) }) else {
        return 0;
    };
    let prev = s.event_set(pulse);
    // SAFETY: `st` is locked and writable.
    unsafe { write_state_to_c(st, s) };
    prev
}

/// Resets an event to unsignaled.
///
/// # Safety
///
/// Caller must hold the object lock and pass a valid `st`.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_event_reset(
    st: *mut bindings::ringo_ntsync_obj_state,
) -> u32 {
    // SAFETY: `st` is valid per caller contract.
    let Some(mut s) = (unsafe { state_from_c(st) }) else {
        return 0;
    };
    let prev = s.event_reset();
    // SAFETY: `st` is locked and writable.
    unsafe { write_state_to_c(st, s) };
    prev
}

/// Sorts an array of object addresses strictly ascending for deadlock-free
/// locking. Returns `false` if duplicate pointers are found.
///
/// # Safety
///
/// `addrs` must point to at least `len` writable `usize` elements.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_sort_unique_addrs(addrs: *mut usize, len: u32) -> bool {
    if len <= 1 {
        return true;
    }
    if addrs.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `addrs` has `len` writable entries.
    let slice = unsafe { core::slice::from_raw_parts_mut(addrs, len as usize) };
    sort_unique_addrs(slice)
}

/// Computes the Ski-Rental adaptive pre-sleep spin budget in nanoseconds.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_spin_budget_ns(
    bore_score: u8,
    single_runnable: bool,
) -> u64 {
    let idx = (kernel::cpu::CpuId::current().as_u32() as usize) & (PERCPU_SLOTS - 1);
    let ewma = PERCPU_STATS[idx].wait_ewma_ns.load(Ordering::Relaxed);
    calc_adaptive_spin_ns(ewma, bore_score, NTSYNC_INTERACTIVE_BORE_MAX, single_runnable)
}

/// Records an observed wait duration into the current CPU's EWMA slot.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_record_wait_ns(wait_ns: u64) {
    let idx = (kernel::cpu::CpuId::current().as_u32() as usize) & (PERCPU_SLOTS - 1);
    let slot = &PERCPU_STATS[idx];
    let prev = slot.wait_ewma_ns.load(Ordering::Relaxed);
    slot.wait_ewma_ns
        .store(update_wait_ewma_ns(prev, wait_ns), Ordering::Relaxed);
}

/// Increments a per-CPU cache-line-aligned ntsync telemetry counter.
///
/// # Safety
///
/// Always safe to call.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_stat_inc(counter_id: u32) {
    let idx = (kernel::cpu::CpuId::current().as_u32() as usize) & (PERCPU_SLOTS - 1);
    let slot = &PERCPU_STATS[idx];
    match counter_id {
        0 => {
            slot.wait_any_fast.fetch_add(1, Ordering::Relaxed);
        }
        1 => {
            slot.wait_any_slow.fetch_add(1, Ordering::Relaxed);
        }
        2 => {
            slot.wait_all_fast.fetch_add(1, Ordering::Relaxed);
        }
        3 => {
            slot.wait_all_slow.fetch_add(1, Ordering::Relaxed);
        }
        4 => {
            slot.bore_sleeps.fetch_add(1, Ordering::Relaxed);
        }
        5 => {
            slot.sem_releases.fetch_add(1, Ordering::Relaxed);
        }
        6 => {
            slot.mutex_unlocks.fetch_add(1, Ordering::Relaxed);
        }
        7 => {
            slot.event_sets.fetch_add(1, Ordering::Relaxed);
        }
        8 => {
            slot.spin_hits.fetch_add(1, Ordering::Relaxed);
        }
        _ => {}
    }
}

/// Snapshots summed per-CPU telemetry into `out` for `/proc/ringo_ntsync`.
///
/// # Safety
///
/// `out` must be a valid writable pointer to `struct ringo_ntsync_stats`.
#[export]
pub unsafe extern "C" fn ringo_ntsync_rs_get_stats(out: *mut bindings::ringo_ntsync_stats) {
    if out.is_null() {
        return;
    }
    let mut s = bindings::ringo_ntsync_stats {
        wait_any_fast: 0,
        wait_any_slow: 0,
        wait_all_fast: 0,
        wait_all_slow: 0,
        bore_sleeps: 0,
        sem_releases: 0,
        mutex_unlocks: 0,
        event_sets: 0,
        spin_hits: 0,
    };
    for slot in &PERCPU_STATS {
        s.wait_any_fast = s
            .wait_any_fast
            .wrapping_add(slot.wait_any_fast.load(Ordering::Relaxed));
        s.wait_any_slow = s
            .wait_any_slow
            .wrapping_add(slot.wait_any_slow.load(Ordering::Relaxed));
        s.wait_all_fast = s
            .wait_all_fast
            .wrapping_add(slot.wait_all_fast.load(Ordering::Relaxed));
        s.wait_all_slow = s
            .wait_all_slow
            .wrapping_add(slot.wait_all_slow.load(Ordering::Relaxed));
        s.bore_sleeps = s
            .bore_sleeps
            .wrapping_add(slot.bore_sleeps.load(Ordering::Relaxed));
        s.sem_releases = s
            .sem_releases
            .wrapping_add(slot.sem_releases.load(Ordering::Relaxed));
        s.mutex_unlocks = s
            .mutex_unlocks
            .wrapping_add(slot.mutex_unlocks.load(Ordering::Relaxed));
        s.event_sets = s
            .event_sets
            .wrapping_add(slot.event_sets.load(Ordering::Relaxed));
        s.spin_hits = s
            .spin_hits
            .wrapping_add(slot.spin_hits.load(Ordering::Relaxed));
    }
    // SAFETY: `out` is non-null and writable per caller contract.
    unsafe { *out = s };
}
