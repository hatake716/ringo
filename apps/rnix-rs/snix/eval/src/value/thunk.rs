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
    cell::{Ref, RefCell, RefMut},
    fmt::Debug,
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

#[derive(Debug)]
struct BlackholeInfo {
    forced_at: Span,
    suspended_at: Option<Span>,
    content_span: Option<Span>,
}

/// Internal representation of the different states of a thunk.
///
/// Upvalues must be finalised before leaving the initial state
/// (Suspended or RecursiveClosure).  The [`Thunk::value()`] function may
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
    Blackhole(Box<BlackholeInfo>),

    /// Fully evaluated thunk.
    Evaluated(Value),
}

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

    pub fn is_forced(&self) -> bool {
        match self {
            ThunkRepr::Evaluated(Value::Thunk(_)) => false,
            ThunkRepr::Evaluated(_) => true,
            _ => false,
        }
    }
}

/// A thunk is created for any value which requires non-strict
/// evaluation due to self-reference or lazy semantics (or both).
/// Every reference cycle involving `Value`s will contain at least
/// one `Thunk`.
#[derive(Clone, Debug)]
pub struct Thunk(Rc<RefCell<ThunkRepr>>);

impl Thunk {
    pub fn new_closure_with_upvalues(lambda: Rc<Lambda>, upvalues: Rc<Upvalues>) -> Self {
        Thunk(Rc::new(RefCell::new(ThunkRepr::Evaluated(Value::Closure(
            Rc::new(Closure { upvalues, lambda }),
        )))))
    }

    pub fn new_suspended_with_upvalues(
        lambda: Rc<Lambda>,
        upvalues: Rc<Upvalues>,
        _span: Span,
    ) -> Self {
        Thunk(Rc::new(RefCell::new(ThunkRepr::Suspended {
            upvalues,
            lambda,
        })))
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
        Thunk(Rc::new(RefCell::new(ThunkRepr::Native(SuspendedNative(
            native,
        )))))
    }

    /// Helper function to create a [`Thunk`] that calls `callee arg` when forced,
    /// without allocating a full `Lambda` / `Chunk` / `Upvalues`.
    pub fn new_suspended_call(callee: Value, arg: Value, span: Span) -> Self {
        Thunk(Rc::new(RefCell::new(ThunkRepr::SuspendedCall(Box::new((
            callee, arg, span,
        ))))))
    }

    /// Helper function to create a [`Thunk`] that calls `(callee arg1) arg2` when forced,
    /// avoiding double-wrapping two suspended call thunks in `mapAttrs` / `zipAttrsWith`.
    pub fn new_suspended_call2(callee: Value, arg1: Value, arg2: Value, span: Span) -> Self {
        Thunk(Rc::new(RefCell::new(ThunkRepr::SuspendedCall2(Box::new((
            callee, arg1, arg2, span,
        ))))))
    }

    fn prepare_blackhole(&self, forced_at: Span) -> ThunkRepr {
        let info = match &*self.0.borrow() {
            ThunkRepr::Suspended { lambda, .. } => {
                let first = lambda.chunk.first_span_opt();
                BlackholeInfo {
                    forced_at,
                    suspended_at: first,
                    content_span: first,
                }
            }
            ThunkRepr::SuspendedCall(boxed) => BlackholeInfo {
                forced_at,
                suspended_at: Some(boxed.2),
                content_span: Some(boxed.2),
            },
            ThunkRepr::SuspendedCall2(boxed) => BlackholeInfo {
                forced_at,
                suspended_at: Some(boxed.3),
                content_span: Some(boxed.3),
            },
            _ => BlackholeInfo {
                forced_at,
                suspended_at: None,
                content_span: None,
            },
        };
        ThunkRepr::Blackhole(Box::new(info))
    }

    pub async fn force(myself: Thunk, co: GenCo, span: Span) -> Result<Value, ErrorKind> {
        Self::force_(myself, &co, span).await
    }
    pub async fn force_(mut myself: Thunk, co: &GenCo, span: Span) -> Result<Value, ErrorKind> {
        // This vector of "thunks which point to the thunk-being-forced", to
        // be updated along with it, is necessary in order to write this
        // function in iterative (and later, mutual-tail-call) form.
        let mut also_update: Vec<Rc<RefCell<ThunkRepr>>> = vec![];

        loop {
            // If the current thunk is already fully evaluated, return its evaluated
            // value. The VM will continue running the code that landed us here.
            if myself.is_forced() {
                let val = myself.unwrap_or_clone();
                for other_thunk in also_update.into_iter() {
                    other_thunk.replace(ThunkRepr::Evaluated(val.clone()));
                }
                return Ok(val);
            }

            // Begin evaluation of this thunk by marking it as a blackhole, meaning
            // that any other forcing frame encountering this thunk before its
            // evaluation is completed detected an evaluation cycle.
            let inner = myself.0.replace(myself.prepare_blackhole(span));

            match inner {
                // If there was already a blackhole in the thunk, this is an
                // evaluation cycle.
                ThunkRepr::Blackhole(info) => {
                    return Err(ErrorKind::InfiniteRecursion {
                        first_force: info.forced_at,
                        suspended_at: info.suspended_at,
                        content_span: info.content_span,
                    });
                }

                // If there is a native function stored in the thunk, evaluate it
                // and replace this thunk's representation with the result.
                ThunkRepr::Native(native) => {
                    let value = native.0()?;
                    myself.0.replace(ThunkRepr::Evaluated(value));
                    continue;
                }

                // When encountering a suspended thunk, request that the VM enters
                // it and produces the result.
                ThunkRepr::Suspended { lambda, upvalues } => {
                    let thunk_span = lambda.chunk.first_span_opt().unwrap_or(span);
                    let value =
                        generators::request_enter_lambda(co, lambda, upvalues, thunk_span).await;
                    myself.0.replace(ThunkRepr::Evaluated(value));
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
                    myself.0.replace(ThunkRepr::Evaluated(value));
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
                    myself.0.replace(ThunkRepr::Evaluated(value));
                    continue;
                }

                // nested thunks -- try to flatten before forcing
                ThunkRepr::Evaluated(Value::Thunk(inner_thunk)) => {
                    match Rc::try_unwrap(inner_thunk.0) {
                        Ok(refcell) => {
                            // we are the only reference to the inner thunk,
                            // so steal it
                            myself.0.replace(refcell.into_inner());
                            continue;
                        }
                        Err(rc) => {
                            let inner_thunk = Thunk(rc);
                            if inner_thunk.is_forced() {
                                // tail call to force the inner thunk; note that
                                // this means the outer thunk remains unforced
                                // even after calling force() on it; however the
                                // next time it is forced we will be one
                                // thunk-forcing closer to it being
                                // fully-evaluated.
                                myself
                                    .0
                                    .replace(ThunkRepr::Evaluated(inner_thunk.value().clone()));
                                continue;
                            }
                            also_update.push(myself.0.clone());
                            myself = inner_thunk;
                            continue;
                        }
                    }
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
        matches!(*self.0.borrow(), ThunkRepr::Evaluated(_))
    }

    pub fn is_suspended(&self) -> bool {
        matches!(
            *self.0.borrow(),
            ThunkRepr::Suspended { .. }
                | ThunkRepr::SuspendedCall(_)
                | ThunkRepr::SuspendedCall2(_)
                | ThunkRepr::Native(_)
        )
    }

    pub fn is_forced(&self) -> bool {
        self.0.borrow().is_forced()
    }

    /// Return a cloned value if this thunk is already fully evaluated, else `None`.
    #[inline]
    pub fn peek_forced(&self) -> Option<Value> {
        let borrow = self.0.borrow();
        if borrow.is_forced() {
            Some(borrow.expect_ref().clone())
        } else {
            None
        }
    }

    /// Unwrap or clone the evaluated value if already fully forced; otherwise return `Err(self)`.
    #[inline]
    pub fn try_unwrap_forced(self) -> Result<Value, Self> {
        if self.is_forced() {
            Ok(self.unwrap_or_clone())
        } else {
            Err(self)
        }
    }

    /// Begin forcing this thunk for the VM's zero-generator `force_thunk` loop.
    pub(crate) fn take_force_step(&self, forced_at: Span) -> ForceStep {
        {
            let borrow = self.0.borrow();
            if borrow.is_forced() {
                return ForceStep::Evaluated(borrow.expect_ref().clone());
            }
        }
        let inner = self.0.replace(self.prepare_blackhole(forced_at));
        match inner {
            ThunkRepr::Blackhole(info) => {
                ForceStep::InfiniteRecursion(ErrorKind::InfiniteRecursion {
                    first_force: info.forced_at,
                    suspended_at: info.suspended_at,
                    content_span: info.content_span,
                })
            }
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
                match Rc::try_unwrap(inner_thunk.0) {
                    Ok(refcell) => {
                        self.0.replace(refcell.into_inner());
                        ForceStep::FlattenSelf
                    }
                    Err(rc) => ForceStep::Nested(Thunk(rc)),
                }
            }
            ThunkRepr::Evaluated(val) => {
                self.0.replace(ThunkRepr::Evaluated(val.clone()));
                ForceStep::Evaluated(val)
            }
        }
    }

    /// Replace this thunk's contents with a fully evaluated `Value`.
    #[inline]
    pub(crate) fn set_evaluated(&self, value: Value) {
        self.0.replace(ThunkRepr::Evaluated(value));
    }

    /// Returns a reference to the inner evaluated value of a thunk.
    /// It is an error to call this on a thunk that has not been
    /// forced, or is not otherwise known to be fully evaluated.
    // Note: Due to the interior mutability of thunks this is
    // difficult to represent in the type system without impacting the
    // API too much.
    pub fn value(&self) -> Ref<'_, Value> {
        Ref::map(self.0.borrow(), |thunk| match thunk {
            ThunkRepr::Evaluated(value) => value,
            ThunkRepr::Blackhole { .. } => panic!("Thunk::value called on a black-holed thunk"),
            ThunkRepr::Suspended { .. }
            | ThunkRepr::SuspendedCall(_)
            | ThunkRepr::SuspendedCall2(_)
            | ThunkRepr::Native(_) => {
                panic!("Thunk::value called on a suspended thunk")
            }
        })
    }

    /// Returns the inner evaluated value of a thunk, cloning it if
    /// the Rc has more than one strong reference.  It is an error
    /// to call this on a thunk that has not been forced, or is not
    /// otherwise known to be fully evaluated.
    fn unwrap_or_clone(self) -> Value {
        match Rc::try_unwrap(self.0) {
            Ok(refcell) => refcell.into_inner().expect(),
            Err(rc) => Ref::map(rc.borrow(), |thunkrepr| thunkrepr.expect_ref()).clone(),
        }
    }

    pub fn upvalues(&self) -> Ref<'_, Upvalues> {
        Ref::map(self.0.borrow(), |thunk| match thunk {
            ThunkRepr::Suspended { upvalues, .. } => upvalues.as_ref(),
            ThunkRepr::Evaluated(Value::Closure(c)) => &c.upvalues,
            _ => panic!("upvalues() on non-suspended thunk"),
        })
    }

    pub fn upvalues_mut(&self) -> RefMut<'_, Upvalues> {
        RefMut::map(self.0.borrow_mut(), |thunk| match thunk {
            ThunkRepr::Suspended { upvalues, .. } => Rc::get_mut(upvalues).unwrap(),
            ThunkRepr::Evaluated(Value::Closure(c)) => Rc::get_mut(
                &mut Rc::get_mut(c).unwrap().upvalues,
            )
            .expect(
                "upvalues_mut() was called on a thunk which already had multiple references to it",
            ),
            thunk => panic!("upvalues() on non-suspended thunk: {thunk:?}"),
        })
    }

    /// Do not use this without first reading and understanding
    /// `snix/docs/value-pointer-equality.md`.
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        if Rc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        match &*self.0.borrow() {
            ThunkRepr::Evaluated(Value::Closure(c1)) => match &*other.0.borrow() {
                ThunkRepr::Evaluated(Value::Closure(c2)) => Rc::ptr_eq(c1, c2),
                _ => false,
            },
            _ => false,
        }
    }

    /// Helper function to format thunks in observer output.
    pub(crate) fn debug_repr(&self) -> String {
        self.0.borrow().debug_repr()
    }
}

impl TotalDisplay for Thunk {
    fn total_fmt(&self, f: &mut std::fmt::Formatter<'_>, set: &mut ThunkSet) -> std::fmt::Result {
        if !set.insert(self) {
            return f.write_str("«repeated»");
        }

        match &*self.0.borrow() {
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
///
/// The inner `HashSet` is not available on the outside, as it would be
/// potentially unsafe to interact with the pointers in the set.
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
    use super::ThunkRepr;

    #[test]
    fn thunk_repr_size() {
        assert!(
            std::mem::size_of::<ThunkRepr>() <= 24,
            "ThunkRepr size was {}",
            std::mem::size_of::<ThunkRepr>()
        );
    }
}
