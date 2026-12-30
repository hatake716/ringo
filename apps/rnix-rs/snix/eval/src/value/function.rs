//! This module implements the runtime representation of functions.
use std::{borrow::Borrow, hash::Hash, rc::Rc};

use bstr::BStr;
use codemap::Span;
use smol_str::SmolStr;

use crate::{chunk::Chunk, upvalues::Upvalues};

use super::NixString;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Formals {
    /// Sorted `(argument_name, has_default)` pairs.
    pub(crate) arguments: Box<[(NixString, bool)]>,

    /// Do the formals of this function accept extra arguments
    pub(crate) ellipsis: bool,

    /// The span of the formals themselves, to use to emit errors
    pub(crate) span: Span,

    /// Optionally tracks a name for all function arguments (args@ style).
    /// Used by toXML.
    pub(crate) name: Option<String>,
}

impl Formals {
    /// Returns true if the given arg is a valid argument to these formals.
    ///
    /// This is true if it is either listed in the list of arguments, or the formals have an
    /// ellipsis
    #[inline]
    pub(crate) fn contains<Q>(&self, arg: &Q) -> bool
    where
        Q: ?Sized + Hash + Borrow<BStr> + Eq,
    {
        if self.ellipsis {
            return true;
        }
        let key: &BStr = arg.borrow();
        if self.arguments.len() <= 12 {
            self.arguments.iter().any(|(k, _)| k.as_bstr() == key)
        } else {
            self.arguments
                .binary_search_by(|(k, _)| k.as_bstr().cmp(key))
                .is_ok()
        }
    }
}

#[derive(Debug)]
pub(crate) enum CurriedCapture {
    Arg,
    OuterUpvalue(usize),
}

#[derive(Debug)]
pub(crate) struct CurriedInner {
    pub(crate) inner: Rc<Lambda>,
    pub(crate) captures: Box<[CurriedCapture]>,
}

/// The opcodes for a thunk or closure, plus the number of
/// non-executable opcodes which are allowed after an OpThunkClosure or
/// OpThunkSuspended referencing it.  At runtime `Lambda` is usually wrapped
/// in `Rc` to avoid copying the `Chunk` it holds (which can be
/// quite large).
///
/// In order to correctly reproduce cppnix's "pointer equality"
/// semantics it is important that we never clone a Lambda --
/// use `Rc<Lambda>::clone()` instead.  This struct deliberately
/// does not `derive(Clone)` in order to prevent this from being
/// done accidentally.
///
#[derive(/* do not add Clone here */ Debug, Default)]
pub struct Lambda {
    pub(crate) chunk: Chunk,

    /// Name of the function (equivalent to the name of the
    /// identifier (e.g. a value in a let-expression or an attribute
    /// set entry) it is located in).
    pub(crate) name: Option<SmolStr>,

    /// Number of upvalues which the code in this Lambda closes
    /// over, and which need to be initialised at
    /// runtime.
    pub(crate) upvalue_count: u32,
    pub(crate) formals: Option<Box<Formals>>,

    /// Parameter name for simple functions (e.g., `name: ...`).
    /// Used by builtins.toXML to generate proper parameter names.
    pub(crate) param_name: SmolStr,

    /// Pre-decoded metadata when this lambda is a pure curried 2-argument function `a: b: ...`.
    pub(crate) curried_inner: Option<Box<CurriedInner>>,
}

impl Lambda {
    pub fn chunk(&mut self) -> &mut Chunk {
        &mut self.chunk
    }
}

///
/// In order to correctly reproduce cppnix's "pointer equality"
/// semantics it is important that we never clone a Lambda --
/// use `Rc<Lambda>::clone()` instead.  This struct deliberately
/// does not `derive(Clone)` in order to prevent this from being
/// done accidentally.
///
#[derive(/* do not add Clone here */ Debug)]
pub struct Closure {
    pub lambda: Rc<Lambda>,
    pub upvalues: Rc<Upvalues>,
}

impl Closure {
    pub fn new(lambda: Rc<Lambda>) -> Self {
        let upvalues = if lambda.upvalue_count == 0 {
            Upvalues::empty_rc()
        } else {
            Rc::new(Upvalues::with_capacity(lambda.upvalue_count as usize))
        };
        Self::new_with_upvalues(upvalues, lambda)
    }

    pub fn new_with_upvalues(upvalues: Rc<Upvalues>, lambda: Rc<Lambda>) -> Self {
        Closure { upvalues, lambda }
    }

    pub fn chunk(&self) -> &Chunk {
        &self.lambda.chunk
    }

    pub fn lambda(&self) -> Rc<Lambda> {
        self.lambda.clone()
    }

    pub fn upvalues(&self) -> Rc<Upvalues> {
        self.upvalues.clone()
    }
}
