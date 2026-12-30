//! This module implements the runtime representation of a Nix
//! builtin.
//!
//! Builtins are directly backed by Rust code operating on Nix values.

use crate::errors::ErrorKind;
use crate::vm::generators::Generator;

use super::Value;

use codemap::Span;
use std::{
    fmt::{Debug, Display},
    rc::Rc,
};

/// Trait for closure types of builtins.
///
/// Builtins are expected to yield a generator which can be run by the VM to
/// produce the final value.
///
/// Implementors should use the builtins-macros to create these functions
/// instead of handling the argument-passing logic manually.
pub trait BuiltinGen: Fn(Vec<Value>) -> Generator {}
impl<F: Fn(Vec<Value>) -> Generator> BuiltinGen for F {}

/// Optional synchronous fast-path function invoked directly by the VM when all
/// strict arguments are already forced (avoiding `genawaiter` allocation).
/// Returning `None` falls back cleanly to the asynchronous generator implementation.
pub type BuiltinSyncFn = fn(&mut [Value], Span) -> Option<Result<Value, ErrorKind>>;

struct BuiltinDef {
    name: &'static str,
    documentation: Option<&'static str>,
    arg_count: usize,
    func: Rc<dyn BuiltinGen>,
    sync_func: Option<BuiltinSyncFn>,
    strict_mask: u8,
    catch_mask: u8,
}

enum BuiltinRepr {
    Def(Rc<BuiltinDef>),
    Partial1(Rc<BuiltinDef>, Value),
    Partial(Rc<BuiltinDef>, Vec<Value>),
}

impl BuiltinRepr {
    #[inline]
    fn def(&self) -> &Rc<BuiltinDef> {
        match self {
            BuiltinRepr::Def(d) | BuiltinRepr::Partial1(d, _) | BuiltinRepr::Partial(d, _) => d,
        }
    }

    #[inline]
    fn has_partials(&self) -> bool {
        !matches!(self, BuiltinRepr::Def(_))
    }
}

pub enum BuiltinResult {
    /// Builtin was not ready to be called (arguments missing) and remains
    /// partially applied.
    Partial(Builtin),

    /// Builtin was called and constructed a generator that the VM must run.
    Called(&'static str, Generator),
}

pub(crate) enum BuiltinFastResult {
    Partial(Builtin),
    Sync(Result<Value, ErrorKind>),
    Async(&'static str, Generator),
}

/// Represents a single built-in function which directly executes Rust
/// code that operates on a Nix value.
///
/// Stored as a single `Rc<BuiltinRepr>` pointer so `size_of::<Builtin>() == 8`
/// and `size_of::<Value>() == 16`, while cloning an unapplied builtin is a
/// single refcount bump with zero heap allocation.
#[repr(transparent)]
#[derive(Clone)]
pub struct Builtin(Rc<BuiltinRepr>);

#[inline]
fn try_run_sync(def: &BuiltinDef, args: &mut [Value], span: Span) -> Option<Result<Value, ErrorKind>> {
    let sync_fn = def.sync_func?;
    let strict_mask = def.strict_mask;
    let catch_mask = def.catch_mask;
    for (i, slot) in args.iter_mut().enumerate() {
        if (strict_mask & (1u8 << i)) != 0 {
            if let Value::Thunk(t) = slot {
                if let Some(forced) = t.peek_forced() {
                    *slot = forced;
                } else {
                    return None;
                }
            }
            if (catch_mask & (1u8 << i)) == 0 && slot.is_catchable() {
                return Some(Ok(std::mem::replace(slot, Value::Null)));
            }
        }
    }
    sync_fn(args, span)
}

impl Builtin {
    pub fn new<F: BuiltinGen + 'static>(
        name: &'static str,
        documentation: Option<&'static str>,
        arg_count: usize,
        func: F,
    ) -> Self {
        Self(Rc::new(BuiltinRepr::Def(Rc::new(BuiltinDef {
            name,
            documentation,
            arg_count,
            func: Rc::new(func),
            sync_func: None,
            strict_mask: 0,
            catch_mask: 0,
        }))))
    }

    /// Attach a synchronous fast-path implementation for this builtin.
    ///
    /// Bit `i` of `strict_mask` indicates that argument `i` must be forced before
    /// invoking `sync_func`; bit `i` of `catch_mask` indicates that catchable
    /// errors in argument `i` are passed through instead of short-circuiting.
    pub fn set_sync(
        self,
        strict_mask: u8,
        catch_mask: u8,
        sync_func: BuiltinSyncFn,
    ) -> Self {
        let def = self.0.def();
        let new_def = Rc::new(BuiltinDef {
            name: def.name,
            documentation: def.documentation,
            arg_count: def.arg_count,
            func: Rc::clone(&def.func),
            sync_func: Some(sync_func),
            strict_mask,
            catch_mask,
        });
        Self(Rc::new(match self.0.as_ref() {
            BuiltinRepr::Def(_) => BuiltinRepr::Def(new_def),
            BuiltinRepr::Partial1(_, v) => BuiltinRepr::Partial1(new_def, v.clone()),
            BuiltinRepr::Partial(_, vs) => BuiltinRepr::Partial(new_def, vs.clone()),
        }))
    }

    pub fn name(&self) -> &'static str {
        self.0.def().name
    }

    pub fn documentation(&self) -> Option<&'static str> {
        self.0.def().documentation
    }

    /// Apply an additional argument to the builtin.
    /// After this, [`Builtin::call`] *must* be called, otherwise it may leave
    /// the builtin in an incorrect state.
    pub fn apply_arg(&mut self, arg: Value) {
        let new_repr = match Rc::try_unwrap(std::mem::replace(
            &mut self.0,
            Rc::new(BuiltinRepr::Def(Rc::new(BuiltinDef {
                name: "",
                documentation: None,
                arg_count: 0,
                func: Rc::new(|_| unreachable!("placeholder")),
                sync_func: None,
                strict_mask: 0,
                catch_mask: 0,
            }))),
        )) {
            Ok(BuiltinRepr::Def(def)) => BuiltinRepr::Partial1(def, arg),
            Ok(BuiltinRepr::Partial1(def, a0)) => BuiltinRepr::Partial(def, vec![a0, arg]),
            Ok(BuiltinRepr::Partial(def, mut vs)) => {
                vs.push(arg);
                BuiltinRepr::Partial(def, vs)
            }
            Err(shared) => match shared.as_ref() {
                BuiltinRepr::Def(def) => BuiltinRepr::Partial1(Rc::clone(def), arg),
                BuiltinRepr::Partial1(def, a0) => {
                    BuiltinRepr::Partial(Rc::clone(def), vec![a0.clone(), arg])
                }
                BuiltinRepr::Partial(def, vs) => {
                    let mut next = Vec::with_capacity(vs.len() + 1);
                    next.extend(vs.iter().cloned());
                    next.push(arg);
                    BuiltinRepr::Partial(Rc::clone(def), next)
                }
            },
        };
        debug_assert!(
            match &new_repr {
                BuiltinRepr::Def(_) => true,
                BuiltinRepr::Partial1(d, _) => 1 <= d.arg_count,
                BuiltinRepr::Partial(d, vs) => vs.len() <= d.arg_count,
            },
            "Snix bug: pushed too many arguments to builtin"
        );
        self.0 = Rc::new(new_repr);
    }

    /// Attempt to call a builtin, which will produce a generator if it is fully
    /// applied or return the builtin if it is partially applied.
    pub fn call(self) -> BuiltinResult {
        let (def, partials) = match Rc::try_unwrap(self.0) {
            Ok(BuiltinRepr::Def(d)) => (d, Vec::new()),
            Ok(BuiltinRepr::Partial1(d, a0)) => (d, vec![a0]),
            Ok(BuiltinRepr::Partial(d, vs)) => (d, vs),
            Err(shared) => match shared.as_ref() {
                BuiltinRepr::Def(d) => (Rc::clone(d), Vec::new()),
                BuiltinRepr::Partial1(d, a0) => (Rc::clone(d), vec![a0.clone()]),
                BuiltinRepr::Partial(d, vs) => (Rc::clone(d), vs.clone()),
            },
        };
        if partials.len() == def.arg_count {
            BuiltinResult::Called(def.name, (def.func)(partials))
        } else {
            let repr = match partials.len() {
                0 => BuiltinRepr::Def(def),
                1 => BuiltinRepr::Partial1(def, partials.into_iter().next().unwrap()),
                _ => BuiltinRepr::Partial(def, partials),
            };
            BuiltinResult::Partial(Self(Rc::new(repr)))
        }
    }

    /// Fast single-step argument application + synchronous fast-path execution
    /// with zero `Vec` or `Rc` allocation for 1-arg and 2-arg sync builtins.
    pub(crate) fn call_with_arg(self, arg: Value, span: Span) -> BuiltinFastResult {
        match self.0.as_ref() {
            BuiltinRepr::Def(def) => {
                if def.arg_count == 1 {
                    let mut args = [arg];
                    if let Some(res) = try_run_sync(def, &mut args, span) {
                        return BuiltinFastResult::Sync(res);
                    }
                    let [a0] = args;
                    return BuiltinFastResult::Async(def.name, (def.func)(vec![a0]));
                }
                BuiltinFastResult::Partial(Self(Rc::new(BuiltinRepr::Partial1(
                    Rc::clone(def),
                    arg,
                ))))
            }
            BuiltinRepr::Partial1(_def, _) => {
                let (def, a0) = match Rc::try_unwrap(self.0) {
                    Ok(BuiltinRepr::Partial1(d, a0)) => (d, a0),
                    Err(shared) => match shared.as_ref() {
                        BuiltinRepr::Partial1(d, a0) => (Rc::clone(d), a0.clone()),
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                };
                if def.arg_count == 2 {
                    let mut args = [a0, arg];
                    if let Some(res) = try_run_sync(&def, &mut args, span) {
                        return BuiltinFastResult::Sync(res);
                    }
                    let [a0, a1] = args;
                    return BuiltinFastResult::Async(def.name, (def.func)(vec![a0, a1]));
                }
                BuiltinFastResult::Partial(Self(Rc::new(BuiltinRepr::Partial(
                    def,
                    vec![a0, arg],
                ))))
            }
            BuiltinRepr::Partial(_def, _) => {
                let (def, mut args) = match Rc::try_unwrap(self.0) {
                    Ok(BuiltinRepr::Partial(d, vs)) => (d, vs),
                    Err(shared) => match shared.as_ref() {
                        BuiltinRepr::Partial(d, vs) => (Rc::clone(d), vs.clone()),
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                };
                args.push(arg);
                debug_assert!(args.len() <= def.arg_count);
                if args.len() == def.arg_count {
                    if let Some(res) = try_run_sync(&def, &mut args, span) {
                        return BuiltinFastResult::Sync(res);
                    }
                    return BuiltinFastResult::Async(def.name, (def.func)(args));
                }
                BuiltinFastResult::Partial(Self(Rc::new(BuiltinRepr::Partial(def, args))))
            }
        }
    }

    /// Compare two unapplied builtins by pointer identity for nested Nix equality.
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        matches!(
            (self.0.as_ref(), other.0.as_ref()),
            (BuiltinRepr::Def(d1), BuiltinRepr::Def(d2)) if Rc::ptr_eq(&d1.func, &d2.func)
        )
    }
}

impl Debug for Builtin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "builtin[{}]", self.0.def().name)
    }
}

impl Display for Builtin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.has_partials() {
            f.write_str("<PRIMOP-APP>")
        } else {
            f.write_str("<PRIMOP>")
        }
    }
}

/// Builtins are uniquely identified by their name
impl PartialEq for Builtin {
    fn eq(&self, other: &Self) -> bool {
        self.0.def().name == other.0.def().name
    }
}
