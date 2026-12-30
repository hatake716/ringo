//! This module implements the runtime representation of Thunks.
//!
//! Thunks are a special kind of Nix value, similar to a 0-argument
//! closure that yields some value. Thunks are used to implement the
//! lazy evaluation behaviour of Nix:
//!
//! Whenever the compiler determines that an expression should be
//! evaluated lazily, it creates a thunk instead of compiling the
//! expression value directly. At any point in the runtime where the
//! actual value of a thunk is required, it is "forced", meaning that
//! the encompassing computation takes place and the thunk takes on
//! its new value.
//!
//! Thunks have interior mutability to be able to memoise their
//! computation. Once a thunk is evaluated, its internal
//! representation becomes the result of the expression. It is legal
//! for the runtime to replace a thunk object directly with its value
//! object, but when forcing a thunk, the runtime *must* mutate the
//! memoisable slot.

use rustc_hash::FxHashSet;
use std::{
    alloc::{Layout, alloc, dealloc, handle_alloc_error},
    cell::{Cell, UnsafeCell},
    fmt::Debug,
    marker::PhantomData,
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
    ptr::NonNull,
    rc::Rc,
};

use crate::{
    Value,
    errors::ErrorKind,
    upvalues::Upvalues,
    value::Closure,
    vm::generators::{self, GenCo},
};

use super::{Lambda, TotalDisplay};
use codemap::Span;

const SLAB_SIZE: usize = 65536;
const SLAB_ALIGN: usize = 65536;
const SLOTS_PER_SLAB: usize = SLAB_SIZE / 32;
const MAX_SPARE_SLABS: usize = 2;

pub(crate) enum ForceStep {
    Evaluated(Value),
    InfiniteRecursion(ErrorKind),
    Native(Box<dyn Fn() -> Result<Value, ErrorKind>>),
    Suspended {
        lambda: Rc<Lambda>,
        upvalues: Rc<Upvalues>,
        span: Span,
    },
    SuspendedCall {
        callee: Value,
        arg: Value,
        span: Span,
    },
    SuspendedCall2 {
        callee: Value,
        arg1: Value,
        arg2: Value,
        span: Span,
    },
    FlattenSelf,
    Nested(Thunk),
}

/// Internal representation of a suspended native thunk.
struct SuspendedNative(Box<dyn Fn() -> Result<Value, ErrorKind>>);

impl Debug for SuspendedNative {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SuspendedNative({:p})", self.0)
    }
}

/// Internal representation of the different states of a thunk.
///
/// Upvalues must be finalised before leaving the initial state
/// (Suspended or RecursiveClosure). The [`Thunk::value()`] function may
/// not be called until the thunk is in the final state (Evaluated).
#[derive(Debug)]
enum ThunkRepr {
    /// Thunk is closed over some values, suspended and awaiting
    /// execution.
    Suspended {
        lambda: Rc<Lambda>,
        upvalues: Rc<Upvalues>,
    },

    /// Lightweight suspended single-argument call `callee arg` (avoids allocating a Lambda/Chunk).
    SuspendedCall(Box<(Value, Value, Span)>),

    /// Lightweight suspended two-argument call `(callee arg1) arg2` (avoids double-wrapping).
    SuspendedCall2(Box<(Value, Value, Value, Span)>),

    /// Thunk is a suspended native computation.
    Native(SuspendedNative),

    /// Thunk currently under-evaluation; encountering a blackhole
    /// value means that infinite recursion has occurred.
    Blackhole {
        forced_at: Span,
        suspended_at: Option<Span>,
    },

    /// Fully evaluated thunk.
    Evaluated(Value),
}

const _ASSERT_THUNK_REPR_SIZE: () = assert!(std::mem::size_of::<ThunkRepr>() <= 24);

impl ThunkRepr {
    fn debug_repr(&self) -> String {
        match self {
            ThunkRepr::Evaluated(v) => format!("thunk(val|{v})"),
            ThunkRepr::Blackhole { .. } => "thunk(blackhole)".to_string(),
            ThunkRepr::Native(_) => "thunk(native)".to_string(),
            ThunkRepr::Suspended { lambda, .. } => format!("thunk({:p})", *lambda),
            ThunkRepr::SuspendedCall(_) => "thunk(call)".to_string(),
            ThunkRepr::SuspendedCall2(_) => "thunk(call2)".to_string(),
        }
    }

    /// Return the Value within a fully-evaluated ThunkRepr; panics
    /// if the thunk is not fully-evaluated.
    fn expect(self) -> Value {
        match self {
            ThunkRepr::Evaluated(value) => value,
            ThunkRepr::Blackhole { .. } => panic!("Thunk::expect() called on a black-holed thunk"),
            ThunkRepr::Suspended { .. }
            | ThunkRepr::SuspendedCall(_)
            | ThunkRepr::SuspendedCall2(_)
            | ThunkRepr::Native(_) => {
                panic!("Thunk::expect() called on a suspended thunk")
            }
        }
    }

    fn expect_ref(&self) -> &Value {
        match self {
            ThunkRepr::Evaluated(value) => value,
            ThunkRepr::Blackhole { .. } => panic!("Thunk::expect() called on a black-holed thunk"),
            ThunkRepr::Suspended { .. }
            | ThunkRepr::SuspendedCall(_)
            | ThunkRepr::SuspendedCall2(_)
            | ThunkRepr::Native(_) => {
                panic!("Thunk::expect() called on a suspended thunk")
            }
        }
    }

    #[inline]
    pub fn is_forced(&self) -> bool {
        match self {
            ThunkRepr::Evaluated(Value::Thunk(_)) => false,
            ThunkRepr::Evaluated(_) => true,
            _ => false,
        }
    }
}

#[repr(C)]
union SlotStorage {
    repr: ManuallyDrop<ThunkRepr>,
    next_free: *mut ThunkSlot,
}

#[repr(C)]
struct ThunkSlot {
    refcount: Cell<u32>,
    borrow: Cell<i32>,
    storage: UnsafeCell<SlotStorage>,
}

#[repr(C)]
struct SlabHeader {
    free_head: Cell<*mut ThunkSlot>,
    next_slab: Cell<*mut SlabHeader>,
    prev_slab: Cell<*mut SlabHeader>,
    live_count: Cell<u16>,
    bump_idx: Cell<u16>,
    in_avail: Cell<bool>,
    _pad: [u8; 3],
}

const _ASSERT_THUNK_SLOT_SIZE: () = assert!(std::mem::size_of::<ThunkSlot>() == 32);
const _ASSERT_SLAB_HEADER_SIZE: () = assert!(std::mem::size_of::<SlabHeader>() == 32);

#[inline]
fn slab_layout() -> Layout {
    // SAFETY: SLAB_SIZE and SLAB_ALIGN are valid non-zero powers of two.
    unsafe { Layout::from_size_align_unchecked(SLAB_SIZE, SLAB_ALIGN) }
}

struct ThunkArena {
    avail_head: Cell<*mut SlabHeader>,
    spare_head: Cell<*mut SlabHeader>,
    spare_count: Cell<usize>,
}

impl ThunkArena {
    const fn new() -> Self {
        Self {
            avail_head: Cell::new(std::ptr::null_mut()),
            spare_head: Cell::new(std::ptr::null_mut()),
            spare_count: Cell::new(0),
        }
    }

    #[inline]
    unsafe fn push_avail(&self, slab: *mut SlabHeader) {
        unsafe {
            if (*slab).in_avail.get() {
                return;
            }
            let head = self.avail_head.get();
            (*slab).prev_slab.set(std::ptr::null_mut());
            (*slab).next_slab.set(head);
            if !head.is_null() {
                (*head).prev_slab.set(slab);
            }
            (*slab).in_avail.set(true);
            self.avail_head.set(slab);
        }
    }

    #[inline]
    unsafe fn unlink_avail(&self, slab: *mut SlabHeader) {
        unsafe {
            if !(*slab).in_avail.get() {
                return;
            }
            let prev = (*slab).prev_slab.get();
            let next = (*slab).next_slab.get();
            if !prev.is_null() {
                (*prev).next_slab.set(next);
            } else {
                self.avail_head.set(next);
            }
            if !next.is_null() {
                (*next).prev_slab.set(prev);
            }
            (*slab).prev_slab.set(std::ptr::null_mut());
            (*slab).next_slab.set(std::ptr::null_mut());
            (*slab).in_avail.set(false);
        }
    }

    #[inline]
    fn alloc_slot(&self, repr: ThunkRepr) -> NonNull<ThunkSlot> {
        unsafe {
            let mut slab = self.avail_head.get();
            if slab.is_null() {
                let spare = self.spare_head.get();
                if !spare.is_null() {
                    self.spare_head.set((*spare).next_slab.get());
                    self.spare_count.set(self.spare_count.get() - 1);
                    (*spare).next_slab.set(std::ptr::null_mut());
                    (*spare).prev_slab.set(std::ptr::null_mut());
                    (*spare).live_count.set(0);
                    (*spare).bump_idx.set(1);
                    (*spare).free_head.set(std::ptr::null_mut());
                    (*spare).in_avail.set(false);
                    self.push_avail(spare);
                    slab = spare;
                } else {
                    let layout = slab_layout();
                    let raw = alloc(layout);
                    if raw.is_null() {
                        handle_alloc_error(layout);
                    }
                    let new_slab = raw as *mut SlabHeader;
                    new_slab.write(SlabHeader {
                        free_head: Cell::new(std::ptr::null_mut()),
                        next_slab: Cell::new(std::ptr::null_mut()),
                        prev_slab: Cell::new(std::ptr::null_mut()),
                        live_count: Cell::new(0),
                        bump_idx: Cell::new(1),
                        in_avail: Cell::new(false),
                        _pad: [0; 3],
                    });
                    self.push_avail(new_slab);
                    slab = new_slab;
                }
            }

            let free = (*slab).free_head.get();
            let slot_ptr = if !free.is_null() {
                (*slab).free_head.set((*(*free).storage.get()).next_free);
                (*slab).live_count.set((*slab).live_count.get() + 1);
                if (*slab).free_head.get().is_null()
                    && ((*slab).bump_idx.get() as usize) >= SLOTS_PER_SLAB
                {
                    self.unlink_avail(slab);
                }
                free
            } else {
                let idx = (*slab).bump_idx.get() as usize;
                debug_assert!(idx < SLOTS_PER_SLAB);
                let ptr = (slab as *mut ThunkSlot).add(idx);
                (*slab).bump_idx.set((idx + 1) as u16);
                (*slab).live_count.set((*slab).live_count.get() + 1);
                if idx + 1 >= SLOTS_PER_SLAB {
                    self.unlink_avail(slab);
                }
                ptr
            };

            slot_ptr.write(ThunkSlot {
                refcount: Cell::new(1),
                borrow: Cell::new(0),
                storage: UnsafeCell::new(SlotStorage {
                    repr: ManuallyDrop::new(repr),
                }),
            });
            NonNull::new_unchecked(slot_ptr)
        }
    }

    #[inline]
    unsafe fn on_slot_freed(&self, slab: *mut SlabHeader, new_live: u16) {
        unsafe {
            if new_live == 0 {
                self.unlink_avail(slab);
                if self.spare_count.get() < MAX_SPARE_SLABS {
                    (*slab).bump_idx.set(1);
                    (*slab).free_head.set(std::ptr::null_mut());
                    (*slab).next_slab.set(self.spare_head.get());
                    (*slab).prev_slab.set(std::ptr::null_mut());
                    self.spare_head.set(slab);
                    self.spare_count.set(self.spare_count.get() + 1);
                } else {
                    dealloc(slab as *mut u8, slab_layout());
                }
            } else {
                self.push_avail(slab);
            }
        }
    }

    fn release_spare_slabs(&self) {
        let mut cur = self.spare_head.replace(std::ptr::null_mut());
        self.spare_count.set(0);
        while !cur.is_null() {
            unsafe {
                let next = (*cur).next_slab.get();
                dealloc(cur as *mut u8, slab_layout());
                cur = next;
            }
        }
    }
}

impl Drop for ThunkArena {
    fn drop(&mut self) {
        self.release_spare_slabs();
        self.avail_head.set(std::ptr::null_mut());
    }
}

thread_local! {
    static THUNK_ARENA: ThunkArena = const { ThunkArena::new() };
}

/// Deallocate spare empty thunk slabs held by the current thread's arena.
pub fn release_eval_arenas() {
    let _ = THUNK_ARENA.try_with(ThunkArena::release_spare_slabs);
}

#[inline]
unsafe fn free_slot_only(ptr: *mut ThunkSlot) {
    let slab_addr = (ptr as usize) & !(SLAB_SIZE - 1);
    let slab = slab_addr as *mut SlabHeader;
    unsafe {
        (*(*ptr).storage.get()).next_free = (*slab).free_head.get();
        (*slab).free_head.set(ptr);
        let new_live = (*slab).live_count.get() - 1;
        (*slab).live_count.set(new_live);
        let handled = THUNK_ARENA.try_with(|arena| {
            arena.on_slot_freed(slab, new_live);
        });
        if handled.is_err() && new_live == 0 {
            dealloc(slab_addr as *mut u8, slab_layout());
        }
    }
}

/// Shared borrow guard for data stored inside a [`Thunk`].
pub struct ThunkRef<'a, T: ?Sized> {
    slot: &'a ThunkSlot,
    value: NonNull<T>,
    _marker: PhantomData<&'a T>,
}

impl<T: ?Sized> Deref for ThunkRef<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        // SAFETY: `slot.borrow > 0` guarantees shared access for the lifetime `'a`.
        unsafe { self.value.as_ref() }
    }
}

impl<T: ?Sized> Drop for ThunkRef<'_, T> {
    #[inline]
    fn drop(&mut self) {
        let b = self.slot.borrow.get();
        debug_assert!(b > 0);
        self.slot.borrow.set(b - 1);
    }
}

/// Exclusive mutable borrow guard for data stored inside a [`Thunk`].
pub struct ThunkRefMut<'a, T: ?Sized> {
    slot: &'a ThunkSlot,
    value: NonNull<T>,
    _marker: PhantomData<&'a mut T>,
}

impl<T: ?Sized> Deref for ThunkRefMut<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        // SAFETY: `slot.borrow == -1` guarantees exclusive access for `'a`.
        unsafe { self.value.as_ref() }
    }
}

impl<T: ?Sized> DerefMut for ThunkRefMut<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: `slot.borrow == -1` guarantees exclusive access for `'a`.
        unsafe { self.value.as_mut() }
    }
}

impl<T: ?Sized> Drop for ThunkRefMut<'_, T> {
    #[inline]
    fn drop(&mut self) {
        debug_assert_eq!(self.slot.borrow.get(), -1);
        self.slot.borrow.set(0);
    }
}

/// A thunk is created for any value which requires non-strict
/// evaluation due to self-reference or lazy semantics (or both).
/// Every reference cycle involving `Value`s will contain at least
/// one `Thunk`.
#[repr(transparent)]
pub struct Thunk(NonNull<ThunkSlot>);

impl Clone for Thunk {
    #[inline]
    fn clone(&self) -> Self {
        let slot = self.slot();
        let rc = slot.refcount.get();
        slot.refcount
            .set(rc.checked_add(1).expect("Thunk refcount overflow"));
        Thunk(self.0)
    }
}

impl Drop for Thunk {
    #[inline]
    fn drop(&mut self) {
        let slot = self.slot();
        let rc = slot.refcount.get();
        if rc > 1 {
            slot.refcount.set(rc - 1);
            return;
        }
        let ptr = self.0.as_ptr();
        // SAFETY: `rc == 1`, so this is the final handle. Drop the inner `ThunkRepr` BEFORE
        // decrementing `slab.live_count` so any recursive `Thunk` drops within the same slab
        // cannot free the slab underneath us.
        unsafe {
            ManuallyDrop::drop(&mut (*(*ptr).storage.get()).repr);
            free_slot_only(ptr);
        }
    }
}

impl Debug for Thunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Thunk({:p})", self.0.as_ptr())
    }
}

impl Thunk {
    #[inline]
    fn alloc_repr(repr: ThunkRepr) -> Self {
        let ptr = THUNK_ARENA.with(|arena| arena.alloc_slot(repr));
        Thunk(ptr)
    }

    #[inline]
    fn slot(&self) -> &ThunkSlot {
        // SAFETY: A live `Thunk` holds refcount >= 1 on its `ThunkSlot`.
        unsafe { self.0.as_ref() }
    }

    #[inline]
    fn borrow_repr(&self) -> ThunkRef<'_, ThunkRepr> {
        let slot = self.slot();
        let b = slot.borrow.get();
        assert!(b >= 0, "Thunk already mutably borrowed");
        slot.borrow.set(b + 1);
        let value = unsafe { NonNull::from(&*(*slot.storage.get()).repr) };
        ThunkRef {
            slot,
            value,
            _marker: PhantomData,
        }
    }

    #[inline]
    fn borrow_repr_mut(&self) -> ThunkRefMut<'_, ThunkRepr> {
        let slot = self.slot();
        assert!(slot.borrow.get() == 0, "Thunk already borrowed");
        slot.borrow.set(-1);
        let value = unsafe { NonNull::new_unchecked(&mut *(*slot.storage.get()).repr) };
        ThunkRefMut {
            slot,
            value,
            _marker: PhantomData,
        }
    }

    #[inline]
    fn take_repr_on_last_ref(self) -> ThunkRepr {
        let ptr = self.0.as_ptr();
        let slot = unsafe { &*ptr };
        debug_assert_eq!(slot.refcount.get(), 1);
        debug_assert_eq!(slot.borrow.get(), 0);
        std::mem::forget(self);
        unsafe {
            let repr = ManuallyDrop::take(&mut (*(*ptr).storage.get()).repr);
            free_slot_only(ptr);
            repr
        }
    }

    pub fn new_closure_with_upvalues(lambda: Rc<Lambda>, upvalues: Rc<Upvalues>) -> Self {
        Self::alloc_repr(ThunkRepr::Evaluated(Value::Closure(Rc::new(Closure {
            upvalues,
            lambda,
        }))))
    }

    pub fn new_suspended_with_upvalues(
        lambda: Rc<Lambda>,
        upvalues: Rc<Upvalues>,
        _span: Span,
    ) -> Self {
        Self::alloc_repr(ThunkRepr::Suspended { upvalues, lambda })
    }

    pub fn new_closure(lambda: Rc<Lambda>) -> Self {
        let upvalues = if lambda.upvalue_count == 0 {
            Upvalues::empty_rc()
        } else {
            Rc::new(Upvalues::with_capacity(lambda.upvalue_count as usize))
        };
        Self::new_closure_with_upvalues(lambda, upvalues)
    }

    pub fn new_suspended(lambda: Rc<Lambda>, span: Span) -> Self {
        let upvalues = if lambda.upvalue_count == 0 {
            Upvalues::empty_rc()
        } else {
            Rc::new(Upvalues::with_capacity(lambda.upvalue_count as usize))
        };
        Self::new_suspended_with_upvalues(lambda, upvalues, span)
    }

    pub fn new_suspended_native(native: Box<dyn Fn() -> Result<Value, ErrorKind>>) -> Self {
        Self::alloc_repr(ThunkRepr::Native(SuspendedNative(native)))
    }

    /// Helper function to create a [`Thunk`] that calls `callee arg` when forced,
    /// without allocating a full `Lambda` / `Chunk` / `Upvalues`.
    pub fn new_suspended_call(callee: Value, arg: Value, span: Span) -> Self {
        Self::alloc_repr(ThunkRepr::SuspendedCall(Box::new((callee, arg, span))))
    }

    /// Helper function to create a [`Thunk`] that calls `(callee arg1) arg2` when forced,
    /// avoiding double-wrapping two suspended call thunks in `mapAttrs` / `zipAttrsWith`.
    pub fn new_suspended_call2(callee: Value, arg1: Value, arg2: Value, span: Span) -> Self {
        Self::alloc_repr(ThunkRepr::SuspendedCall2(Box::new((
            callee, arg1, arg2, span,
        ))))
    }

    pub async fn force(myself: Thunk, co: GenCo, span: Span) -> Result<Value, ErrorKind> {
        Self::force_(myself, &co, span).await
    }

    pub async fn force_(mut myself: Thunk, co: &GenCo, span: Span) -> Result<Value, ErrorKind> {
        // This vector of "thunks which point to the thunk-being-forced", to
        // be updated along with it, is necessary in order to write this
        // function in iterative (and later, mutual-tail-call) form.
        let mut also_update: Vec<Thunk> = vec![];

        loop {
            // If the current thunk is already fully evaluated, return its evaluated
            // value. The VM will continue running the code that landed us here.
            if myself.is_forced() {
                let val = myself.unwrap_or_clone();
                for other_thunk in also_update {
                    other_thunk.set_evaluated(val.clone());
                }
                return Ok(val);
            }

            // Begin evaluation of this thunk by marking it as a blackhole, meaning
            // that any other forcing frame encountering this thunk before its
            // evaluation is completed detected an evaluation cycle.
            let inner = {
                let mut repr = myself.borrow_repr_mut();
                let suspended_at = match &*repr {
                    ThunkRepr::Suspended { lambda, .. } => lambda.chunk.first_span_opt(),
                    ThunkRepr::SuspendedCall(boxed) => Some(boxed.2),
                    ThunkRepr::SuspendedCall2(boxed) => Some(boxed.3),
                    _ => None,
                };
                std::mem::replace(
                    &mut *repr,
                    ThunkRepr::Blackhole {
                        forced_at: span,
                        suspended_at,
                    },
                )
            };

            match inner {
                // If there was already a blackhole in the thunk, this is an
                // evaluation cycle.
                ThunkRepr::Blackhole {
                    forced_at: first_force,
                    suspended_at,
                } => {
                    return Err(ErrorKind::InfiniteRecursion {
                        first_force,
                        suspended_at,
                        content_span: suspended_at,
                    });
                }

                // If there is a native function stored in the thunk, evaluate it
                // and replace this thunk's representation with the result.
                ThunkRepr::Native(native) => {
                    let value = native.0()?;
                    myself.set_evaluated(value);
                    continue;
                }

                // When encountering a suspended thunk, request that the VM enters
                // it and produces the result.
                ThunkRepr::Suspended { lambda, upvalues } => {
                    let thunk_span = lambda.chunk.first_span_opt().unwrap_or(span);
                    let value =
                        generators::request_enter_lambda(co, lambda, upvalues, thunk_span).await;
                    myself.set_evaluated(value);
                    continue;
                }

                ThunkRepr::SuspendedCall(boxed) => {
                    let (callee, arg, _call_span) = *boxed;
                    let callee = generators::request_force(co, callee).await;
                    let value = if callee.is_catchable() {
                        callee
                    } else {
                        generators::request_call_with(co, callee, [arg]).await
                    };
                    myself.set_evaluated(value);
                    continue;
                }

                ThunkRepr::SuspendedCall2(boxed) => {
                    let (callee, arg1, arg2, _call_span) = *boxed;
                    let callee = generators::request_force(co, callee).await;
                    let value = if callee.is_catchable() {
                        callee
                    } else {
                        let partial = generators::request_call_with(co, callee, [arg1]).await;
                        let partial = generators::request_force(co, partial).await;
                        if partial.is_catchable() {
                            partial
                        } else {
                            generators::request_call_with(co, partial, [arg2]).await
                        }
                    };
                    myself.set_evaluated(value);
                    continue;
                }

                // nested thunks -- try to flatten before forcing
                ThunkRepr::Evaluated(Value::Thunk(inner_thunk)) => {
                    if inner_thunk.slot().refcount.get() == 1 && inner_thunk.slot().borrow.get() == 0
                    {
                        let inner_repr = inner_thunk.take_repr_on_last_ref();
                        let old = {
                            let mut repr = myself.borrow_repr_mut();
                            std::mem::replace(&mut *repr, inner_repr)
                        };
                        drop(old);
                        continue;
                    }
                    if inner_thunk.is_forced() {
                        let val = inner_thunk.value().clone();
                        myself.set_evaluated(val);
                        continue;
                    }
                    also_update.push(myself);
                    myself = inner_thunk;
                    continue;
                }

                ThunkRepr::Evaluated(val) => {
                    return Ok(val);
                }
            }
        }
    }

    pub fn finalise(&self, stack: &[Value]) {
        self.upvalues_mut().resolve_deferred_upvalues(stack);
    }

    pub fn is_evaluated(&self) -> bool {
        matches!(*self.borrow_repr(), ThunkRepr::Evaluated(_))
    }

    pub fn is_suspended(&self) -> bool {
        matches!(
            *self.borrow_repr(),
            ThunkRepr::Suspended { .. }
                | ThunkRepr::SuspendedCall(_)
                | ThunkRepr::SuspendedCall2(_)
                | ThunkRepr::Native(_)
        )
    }

    #[inline]
    pub fn is_forced(&self) -> bool {
        self.borrow_repr().is_forced()
    }

    /// Return a cloned value if this thunk is already fully evaluated, else `None`.
    #[inline]
    pub fn peek_forced(&self) -> Option<Value> {
        let borrow = self.borrow_repr();
        if borrow.is_forced() {
            Some(borrow.expect_ref().clone())
        } else {
            None
        }
    }

    /// Unwrap or clone the evaluated value if already fully forced; otherwise return `Err(self)`.
    #[inline]
    pub fn try_unwrap_forced(self) -> Result<Value, Self> {
        let slot = self.slot();
        if slot.borrow.get() == 0 {
            let repr = unsafe { &*(*slot.storage.get()).repr };
            if repr.is_forced() {
                if slot.refcount.get() == 1 {
                    return Ok(self.take_repr_on_last_ref().expect());
                }
                return Ok(repr.expect_ref().clone());
            }
        }
        Err(self)
    }

    /// Begin forcing this thunk for the VM's zero-generator `force_thunk` loop.
    pub(crate) fn take_force_step(&self, forced_at: Span) -> ForceStep {
        let slot = self.slot();
        assert!(slot.borrow.get() == 0, "Thunk already borrowed");
        // SAFETY: `borrow == 0` grants exclusive temporary access to `repr` here; any recursive
        // drops or inner calls happen AFTER returning or releasing the slot's representation.
        let repr = unsafe { &mut *(*slot.storage.get()).repr };
        if repr.is_forced() {
            return ForceStep::Evaluated(repr.expect_ref().clone());
        }
        let suspended_at = match repr {
            ThunkRepr::Suspended { lambda, .. } => lambda.chunk.first_span_opt(),
            ThunkRepr::SuspendedCall(boxed) => Some(boxed.2),
            ThunkRepr::SuspendedCall2(boxed) => Some(boxed.3),
            _ => None,
        };
        let prev = std::mem::replace(
            repr,
            ThunkRepr::Blackhole {
                forced_at,
                suspended_at,
            },
        );
        match prev {
            ThunkRepr::Blackhole {
                forced_at: first_force,
                suspended_at,
            } => ForceStep::InfiniteRecursion(ErrorKind::InfiniteRecursion {
                first_force,
                suspended_at,
                content_span: suspended_at,
            }),
            ThunkRepr::Native(native) => ForceStep::Native(native.0),
            ThunkRepr::Suspended { lambda, upvalues } => {
                let span = lambda.chunk.first_span_opt().unwrap_or(forced_at);
                ForceStep::Suspended {
                    lambda,
                    upvalues,
                    span,
                }
            }
            ThunkRepr::SuspendedCall(boxed) => {
                let (callee, arg, span) = *boxed;
                ForceStep::SuspendedCall { callee, arg, span }
            }
            ThunkRepr::SuspendedCall2(boxed) => {
                let (callee, arg1, arg2, span) = *boxed;
                ForceStep::SuspendedCall2 {
                    callee,
                    arg1,
                    arg2,
                    span,
                }
            }
            ThunkRepr::Evaluated(Value::Thunk(inner_thunk)) => {
                if inner_thunk.slot().refcount.get() == 1 && inner_thunk.slot().borrow.get() == 0 {
                    let inner_repr = inner_thunk.take_repr_on_last_ref();
                    let old = std::mem::replace(repr, inner_repr);
                    drop(old);
                    ForceStep::FlattenSelf
                } else {
                    ForceStep::Nested(inner_thunk)
                }
            }
            ThunkRepr::Evaluated(val) => {
                let old = std::mem::replace(repr, ThunkRepr::Evaluated(val.clone()));
                drop(old);
                ForceStep::Evaluated(val)
            }
        }
    }

    /// Replace this thunk's contents with a fully evaluated `Value`.
    #[inline]
    pub(crate) fn set_evaluated(&self, value: Value) {
        let old = {
            let mut repr = self.borrow_repr_mut();
            std::mem::replace(&mut *repr, ThunkRepr::Evaluated(value))
        };
        drop(old);
    }

    /// Returns a reference to the inner evaluated value of a thunk.
    /// It is an error to call this on a thunk that has not been
    /// forced, or is not otherwise known to be fully evaluated.
    pub fn value(&self) -> ThunkRef<'_, Value> {
        let r = self.borrow_repr();
        let value = match &*r {
            ThunkRepr::Evaluated(value) => NonNull::from(value),
            ThunkRepr::Blackhole { .. } => panic!("Thunk::value called on a black-holed thunk"),
            ThunkRepr::Suspended { .. }
            | ThunkRepr::SuspendedCall(_)
            | ThunkRepr::SuspendedCall2(_)
            | ThunkRepr::Native(_) => {
                panic!("Thunk::value called on a suspended thunk")
            }
        };
        let slot = r.slot;
        std::mem::forget(r);
        ThunkRef {
            slot,
            value,
            _marker: PhantomData,
        }
    }

    /// Returns the inner evaluated value of a thunk, cloning it if
    /// the slot has more than one strong reference.
    fn unwrap_or_clone(self) -> Value {
        if self.slot().refcount.get() == 1 && self.slot().borrow.get() == 0 {
            self.take_repr_on_last_ref().expect()
        } else {
            self.borrow_repr().expect_ref().clone()
        }
    }

    pub fn upvalues(&self) -> ThunkRef<'_, Upvalues> {
        let r = self.borrow_repr();
        let value = match &*r {
            ThunkRepr::Suspended { upvalues, .. } => NonNull::from(upvalues.as_ref()),
            ThunkRepr::Evaluated(Value::Closure(c)) => NonNull::from(c.upvalues.as_ref()),
            _ => panic!("upvalues() on non-suspended thunk"),
        };
        let slot = r.slot;
        std::mem::forget(r);
        ThunkRef {
            slot,
            value,
            _marker: PhantomData,
        }
    }

    pub fn upvalues_mut(&self) -> ThunkRefMut<'_, Upvalues> {
        let mut r = self.borrow_repr_mut();
        let value = match &mut *r {
            ThunkRepr::Suspended { upvalues, .. } => NonNull::from(Rc::get_mut(upvalues).unwrap()),
            ThunkRepr::Evaluated(Value::Closure(c)) => NonNull::from(
                Rc::get_mut(&mut Rc::get_mut(c).unwrap().upvalues).expect(
                    "upvalues_mut() was called on a thunk which already had multiple references to it",
                ),
            ),
            thunk => panic!("upvalues() on non-suspended thunk: {thunk:?}"),
        };
        let slot = r.slot;
        std::mem::forget(r);
        ThunkRefMut {
            slot,
            value,
            _marker: PhantomData,
        }
    }

    /// Do not use this without first reading and understanding
    /// `snix/docs/value-pointer-equality.md`.
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        if self.0 == other.0 {
            return true;
        }
        match &*self.borrow_repr() {
            ThunkRepr::Evaluated(Value::Closure(c1)) => match &*other.borrow_repr() {
                ThunkRepr::Evaluated(Value::Closure(c2)) => Rc::ptr_eq(c1, c2),
                _ => false,
            },
            _ => false,
        }
    }

    /// Helper function to format thunks in observer output.
    pub(crate) fn debug_repr(&self) -> String {
        self.borrow_repr().debug_repr()
    }
}

impl TotalDisplay for Thunk {
    fn total_fmt(&self, f: &mut std::fmt::Formatter<'_>, set: &mut ThunkSet) -> std::fmt::Result {
        if !set.insert(self) {
            return f.write_str("«repeated»");
        }

        match &*self.borrow_repr() {
            ThunkRepr::Evaluated(v) => v.total_fmt(f, set),
            ThunkRepr::Suspended { .. }
            | ThunkRepr::SuspendedCall(_)
            | ThunkRepr::SuspendedCall2(_)
            | ThunkRepr::Native(_) => f.write_str("<CODE>"),
            other => write!(f, "internal[{}]", other.debug_repr()),
        }
    }
}

/// A wrapper type for tracking which thunks and containers have already been seen
/// in a context. This is necessary for printing and deeply forcing
/// cyclic non-diverging data structures like `rec { f = [ f ]; }`.
/// This is separate from the ThunkRepr::Blackhole mechanism, which
/// detects diverging data structures like `(rec { f = f; }).f`.
#[derive(Default)]
pub struct ThunkSet(FxHashSet<*const ()>);

impl ThunkSet {
    /// Check whether the given thunk has already been seen. Will mark the thunk
    /// as seen otherwise.
    pub fn insert(&mut self, thunk: &Thunk) -> bool {
        let ptr: *const () = thunk.0.as_ptr() as *const ();
        self.0.insert(ptr)
    }

    /// Check whether a raw pointer (e.g. an evaluated attribute set or list)
    /// has already been seen. Will mark the pointer as seen otherwise.
    pub(crate) fn insert_ptr(&mut self, ptr: *const ()) -> bool {
        self.0.insert(ptr)
    }
}

#[cfg(test)]
mod tests {
    use super::{SlabHeader, ThunkRepr, ThunkSlot};

    #[test]
    fn thunk_repr_size() {
        assert!(
            std::mem::size_of::<ThunkRepr>() <= 24,
            "ThunkRepr size was {}",
            std::mem::size_of::<ThunkRepr>()
        );
        assert_eq!(std::mem::size_of::<ThunkSlot>(), 32);
        assert_eq!(std::mem::size_of::<SlabHeader>(), 32);
    }
}
