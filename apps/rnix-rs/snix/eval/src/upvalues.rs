//! This module encapsulates some logic for upvalue handling, which is
//! relevant to both thunks (delayed computations for lazy-evaluation)
//! as well as closures (lambdas that capture variables from the
//! surrounding scope).
//!
//! The upvalues of a scope are whatever data are needed at runtime
//! in order to resolve each free variable in the scope to a value.
//! "Upvalue" is a term taken from Lua.

use std::ops::Index;
use std::rc::Rc;

use crate::{
    Value,
    opcode::UpvalueIdx,
    value::CurriedCapture,
};

thread_local! {
    static EMPTY_UPVALUES: Rc<Upvalues> = Rc::new(Upvalues::empty());
}

/// Wrapper type to assist with assembling [Upvalues].
/// The first bit is used to signify that data for a `with` scope is
/// being used, the other 63 bits define the upvalue count.
pub struct UpvalueData(u64);

impl UpvalueData {
    #[inline]
    pub fn new(count: usize, captures_with: bool) -> Self {
        debug_assert!(
            count < (i64::MAX as usize),
            "upvalue count exceeds storage size"
        );

        let raw = ((count as u64) << 1) | (if captures_with { 1 } else { 0 });
        Self(raw)
    }

    #[inline]
    pub fn from_raw(value: u64) -> Self {
        Self(value)
    }

    #[inline]
    pub fn count(&self) -> usize {
        (self.0 as usize) >> 1
    }

    #[inline]
    pub fn captures_with(&self) -> bool {
        self.0 & 0b1 == 1
    }

    #[inline]
    pub fn into_raw(self) -> u64 {
        self.0
    }
}

/// Structure for carrying upvalues of an UpvalueCarrier.  The
/// implementation of this struct encapsulates the logic for
/// capturing and accessing upvalues.
///
/// Nix's `with` cannot be used to shadow an enclosing binding --
/// like Rust's `use xyz::*` construct, but unlike Javascript's
/// `with (xyz)`.  This means that Nix has two kinds of identifiers,
/// which can be distinguished at compile time:
///
/// - Static identifiers, which are bound in some enclosing scope by
///   `let`, `name:` or `{name}:`
/// - Dynamic identifiers, which are not bound in any enclosing
///   scope
#[derive(Clone, Debug)]
enum UpvaluesRepr {
    Empty,
    One(Value),
    Many(Box<[Value]>),
    WithStack(Box<(Box<[Value]>, Box<[Value]>)>),
}

#[derive(Clone, Debug)]
pub struct Upvalues(UpvaluesRepr);

impl Upvalues {
    #[inline]
    pub fn empty() -> Self {
        Upvalues(UpvaluesRepr::Empty)
    }

    #[inline]
    pub fn one(val: Value) -> Self {
        Upvalues(UpvaluesRepr::One(val))
    }

    #[inline]
    pub fn empty_rc() -> Rc<Self> {
        EMPTY_UPVALUES.with(Rc::clone)
    }

    pub fn with_capacity(_count: usize) -> Self {
        Self::empty()
    }

    /// Construct an [Upvalues] instance from the raw static and with stacks.
    pub fn from_raw_parts(mut static_upvalues: Vec<Value>, with_stack: Vec<Value>) -> Self {
        if with_stack.is_empty() {
            match static_upvalues.len() {
                0 => Upvalues(UpvaluesRepr::Empty),
                1 => Upvalues(UpvaluesRepr::One(static_upvalues.pop().unwrap())),
                _ => Upvalues(UpvaluesRepr::Many(static_upvalues.into_boxed_slice())),
            }
        } else {
            Upvalues(UpvaluesRepr::WithStack(Box::new((
                static_upvalues.into_boxed_slice(),
                with_stack.into_boxed_slice(),
            ))))
        }
    }

    /// Get the number of static upvalues
    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            UpvaluesRepr::Empty => 0,
            UpvaluesRepr::One(_) => 1,
            UpvaluesRepr::Many(s) => s.len(),
            UpvaluesRepr::WithStack(b) => b.0.len(),
        }
    }

    /// Retrieve a single value from the `with_stack`. Returns `None`
    /// if the stack doesn't exist or the value isn't in range.
    pub fn get_from_with_stack(&self, index: usize) -> Option<Value> {
        match &self.0 {
            UpvaluesRepr::WithStack(b) => b.1.get(index).cloned(),
            _ => None,
        }
    }

    pub fn with_stack(&self) -> &[Value] {
        match &self.0 {
            UpvaluesRepr::WithStack(b) => &b.1,
            _ => &[],
        }
    }

    pub fn with_stack_len(&self) -> usize {
        match &self.0 {
            UpvaluesRepr::WithStack(b) => b.1.len(),
            _ => 0,
        }
    }

    pub fn into_static_upvalues(self) -> Vec<Value> {
        match self.0 {
            UpvaluesRepr::Empty => Vec::new(),
            UpvaluesRepr::One(v) => vec![v],
            UpvaluesRepr::Many(s) => s.into_vec(),
            UpvaluesRepr::WithStack(b) => b.0.into_vec(),
        }
    }

    /// Resolve deferred upvalues from the provided stack slice,
    /// mutating them in the internal upvalue slots.
    pub fn resolve_deferred_upvalues(&mut self, stack: &[Value]) {
        match &mut self.0 {
            UpvaluesRepr::Empty => {}
            UpvaluesRepr::One(upvalue) => {
                if let Value::DeferredUpvalue(update_from_idx) = upvalue {
                    *upvalue = stack[update_from_idx.0].clone();
                }
            }
            UpvaluesRepr::Many(slice) => {
                for upvalue in slice.iter_mut() {
                    if let Value::DeferredUpvalue(update_from_idx) = upvalue {
                        *upvalue = stack[update_from_idx.0].clone();
                    }
                }
            }
            UpvaluesRepr::WithStack(b) => {
                for upvalue in b.0.iter_mut() {
                    if let Value::DeferredUpvalue(update_from_idx) = upvalue {
                        *upvalue = stack[update_from_idx.0].clone();
                    }
                }
            }
        }
    }

    pub(crate) fn update_foldl_captures(
        &mut self,
        captures: &[CurriedCapture],
        arg: &Value,
        outer_upvalues: &Upvalues,
    ) {
        match (&mut self.0, captures) {
            (UpvaluesRepr::One(dst), [cap]) => {
                *dst = match cap {
                    CurriedCapture::Arg => arg.clone(),
                    CurriedCapture::OuterUpvalue(i) => outer_upvalues[UpvalueIdx(*i)].clone(),
                };
            }
            (UpvaluesRepr::Many(slice), caps) if slice.len() == caps.len() => {
                for (dst, cap) in slice.iter_mut().zip(caps.iter()) {
                    *dst = match cap {
                        CurriedCapture::Arg => arg.clone(),
                        CurriedCapture::OuterUpvalue(i) => outer_upvalues[UpvalueIdx(*i)].clone(),
                    };
                }
            }
            _ => unreachable!("foldl upvalues shape mismatch"),
        }
    }

    pub(crate) fn build_foldl_captures(
        captures: &[CurriedCapture],
        arg: &Value,
        outer_upvalues: &Upvalues,
    ) -> Rc<Self> {
        match captures {
            [] => Self::empty_rc(),
            [cap] => {
                let val = match cap {
                    CurriedCapture::Arg => arg.clone(),
                    CurriedCapture::OuterUpvalue(i) => outer_upvalues[UpvalueIdx(*i)].clone(),
                };
                Rc::new(Self::one(val))
            }
            caps => {
                let mut vec = Vec::with_capacity(caps.len());
                for cap in caps {
                    vec.push(match cap {
                        CurriedCapture::Arg => arg.clone(),
                        CurriedCapture::OuterUpvalue(i) => outer_upvalues[UpvalueIdx(*i)].clone(),
                    });
                }
                Rc::new(Upvalues(UpvaluesRepr::Many(vec.into_boxed_slice())))
            }
        }
    }
}

impl Index<UpvalueIdx> for Upvalues {
    type Output = Value;

    #[inline]
    fn index(&self, index: UpvalueIdx) -> &Self::Output {
        match &self.0 {
            UpvaluesRepr::Empty => panic!("upvalue index out of bounds: {}", index.0),
            UpvaluesRepr::One(v) => {
                debug_assert_eq!(index.0, 0);
                v
            }
            UpvaluesRepr::Many(s) => &s[index.0],
            UpvaluesRepr::WithStack(b) => &b.0[index.0],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::UpvalueData;
    #[test]
    fn test_upvalue() {
        assert_eq!(
            std::mem::size_of::<UpvalueData>(),
            std::mem::size_of::<usize>(),
            "The size of the UpvalueData should match the size of usize/u64."
        );
        let value = UpvalueData::new(456, false);
        assert!(!value.captures_with());
        assert_eq!(value.count(), 456);

        let value = UpvalueData::from_raw(value.into_raw());
        assert!(!value.captures_with());
        assert_eq!(value.count(), 456);

        let value = UpvalueData::new(1024, true);
        assert!(value.captures_with());
        assert_eq!(value.count(), 1024);

        let value = UpvalueData::from_raw(value.into_raw());
        assert!(value.captures_with());
        assert_eq!(value.count(), 1024);
    }

    #[test]
    fn upvalues_size() {
        assert!(
            std::mem::size_of::<super::Upvalues>() <= 24,
            "Upvalues size was {}",
            std::mem::size_of::<super::Upvalues>()
        );
    }
}
