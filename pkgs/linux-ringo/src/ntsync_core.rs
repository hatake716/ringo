// SPDX-License-Identifier: GPL-2.0
// Pure `no_std`, allocation-free, panic-free Rust state machine for the
// Ringo `/dev/ntsync` driver (Wine / Proton NT synchronization primitives).

/// Number of wait entries handled on the kernel stack without `kmalloc()`.
pub const NTSYNC_STACK_WAIT_MAX: usize = 8;

/// Maximum number of objects allowed in a single `NTSYNC_IOC_WAIT_*` call.
pub const NTSYNC_MAX_WAIT_COUNT: usize = 64;

/// Negative Linux errno constants used by the pure state machine.
pub const NTSYNC_EPERM: i32 = -1;
pub const NTSYNC_EOVERFLOW: i32 = -75;
pub const NTSYNC_EINVAL: i32 = -22;

/// Object type tags matching `enum ringo_ntsync_type` in `ringo_ntsync.h`.
pub const NTSYNC_KIND_SEM: u32 = 0;
pub const NTSYNC_KIND_MUTEX: u32 = 1;
pub const NTSYNC_KIND_EVENT: u32 = 2;

/// Pure representation of an NT synchronization primitive state.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NtsyncObjState {
    Semaphore {
        count: u32,
        max: u32,
    },
    Mutex {
        count: u32,
        owner: u32,
        ownerdead: bool,
    },
    Event {
        manual: bool,
        signaled: bool,
    },
}

impl NtsyncObjState {
    /// Returns `true` if `owner` can acquire this object immediately.
    #[inline]
    pub const fn is_signaled(&self, owner: u32) -> bool {
        match *self {
            Self::Semaphore { count, .. } => count > 0,
            Self::Mutex {
                count,
                owner: cur_owner,
                ..
            } => {
                if cur_owner != 0 && cur_owner != owner {
                    false
                } else {
                    count < u32::MAX
                }
            }
            Self::Event { signaled, .. } => signaled,
        }
    }

    /// Attempts to acquire this object for `owner`.
    ///
    /// Returns `Some(was_ownerdead)` if acquired (mutating state), or `None`
    /// if the object is not currently signaled.
    #[inline]
    pub fn try_acquire(&mut self, owner: u32) -> Option<bool> {
        match self {
            Self::Semaphore { count, .. } => {
                if *count == 0 {
                    return None;
                }
                *count -= 1;
                Some(false)
            }
            Self::Mutex {
                count,
                owner: cur_owner,
                ownerdead,
            } => {
                if *cur_owner != 0 && *cur_owner != owner {
                    return None;
                }
                if *count == u32::MAX {
                    return None;
                }
                let dead = *ownerdead;
                *ownerdead = false;
                *count += 1;
                *cur_owner = owner;
                Some(dead)
            }
            Self::Event { manual, signaled } => {
                if !*signaled {
                    return None;
                }
                if !*manual {
                    *signaled = false;
                }
                Some(false)
            }
        }
    }

    /// Releases `delta` semaphore permits, returning the previous count.
    #[inline]
    pub fn sem_release(&mut self, delta: u32) -> Result<u32, i32> {
        match self {
            Self::Semaphore { count, max } => {
                let prev = *count;
                let Some(next) = prev.checked_add(delta) else {
                    return Err(NTSYNC_EOVERFLOW);
                };
                if next > *max {
                    return Err(NTSYNC_EOVERFLOW);
                }
                *count = next;
                Ok(prev)
            }
            _ => Err(NTSYNC_EINVAL),
        }
    }

    /// Unlocks a mutex owned by `owner`, returning the previous recursion count.
    #[inline]
    pub fn mutex_unlock(&mut self, owner: u32) -> Result<u32, i32> {
        match self {
            Self::Mutex {
                count,
                owner: cur_owner,
                ..
            } => {
                if *cur_owner != owner {
                    return Err(NTSYNC_EPERM);
                }
                let prev = *count;
                *count -= 1;
                if *count == 0 {
                    *cur_owner = 0;
                }
                Ok(prev)
            }
            _ => Err(NTSYNC_EINVAL),
        }
    }

    /// Marks a mutex owned by `owner` as abandoned (`ownerdead`).
    #[inline]
    pub fn mutex_kill(&mut self, owner: u32) -> Result<(), i32> {
        match self {
            Self::Mutex {
                count,
                owner: cur_owner,
                ownerdead,
            } => {
                if *cur_owner != owner {
                    return Err(NTSYNC_EPERM);
                }
                *ownerdead = true;
                *cur_owner = 0;
                *count = 0;
                Ok(())
            }
            _ => Err(NTSYNC_EINVAL),
        }
    }

    /// Sets an event (and immediately clears it if `pulse` is `true`).
    /// Returns the previous signaled state (`0` or `1`).
    #[inline]
    pub fn event_set(&mut self, pulse: bool) -> u32 {
        match self {
            Self::Event { signaled, .. } => {
                let prev = u32::from(*signaled);
                *signaled = !pulse;
                prev
            }
            _ => 0,
        }
    }

    /// Resets an event to unsignaled, returning the previous state (`0` or `1`).
    #[inline]
    pub fn event_reset(&mut self) -> u32 {
        match self {
            Self::Event { signaled, .. } => {
                let prev = u32::from(*signaled);
                *signaled = false;
                prev
            }
            _ => 0,
        }
    }
}

/// Sorts `addrs` in strictly ascending canonical order for deadlock-free
/// multi-object locking (no global `dev->wait_all_lock` required on fast path).
///
/// Returns `false` if any duplicate address is detected (invalid `wait_all`).
#[inline]
pub fn sort_unique_addrs(addrs: &mut [usize]) -> bool {
    let n = addrs.len();
    let mut i = 1;
    while i < n {
        let key = addrs[i];
        let mut j = i;
        while j > 0 && addrs[j - 1] > key {
            addrs[j] = addrs[j - 1];
            j -= 1;
        }
        if j > 0 && addrs[j - 1] == key {
            return false;
        }
        addrs[j] = key;
        i += 1;
    }
    // Check adjacent duplicates (catches the case where key == addrs[i-1] without shifting).
    let mut k = 1;
    while k < n {
        if addrs[k - 1] == addrs[k] {
            return false;
        }
        k += 1;
    }
    true
}
