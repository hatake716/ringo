//! This module implements the abstract/virtual machine that runs Snix
//! bytecode.
//!
//! The operation of the VM is facilitated by the [`Frame`] type,
//! which controls the current execution state of the VM and is
//! processed within the VM's operating loop.
//!
//! A [`VM`] is used by instantiating it with an initial [`Frame`],
//! then triggering its execution and waiting for the VM to return or
//! yield an error.

pub mod generators;
mod macros;

use bstr::{BString, ByteSlice, ByteVec};
use codemap::Span;
use rustc_hash::FxHashMap;
use serde_json::json;
use std::{
    cmp::Ordering,
    ffi::OsStr,
    path::{Path, PathBuf},
    rc::Rc,
};

use crate::{
    NixString, SourceCode, arithmetic_op,
    chunk::Chunk,
    cmp_op,
    compiler::GlobalsMap,
    errors::{CatchableErrorKind, Error, ErrorKind, EvalResult},
    io::EvalIO,
    lifted_pop,
    nix_search_path::NixSearchPath,
    observer::{OptionalRuntimeObserver, RuntimeObserver},
    opcode::{CodeIdx, Op, Position, UpvalueIdx},
    upvalues::{UpvalueData, Upvalues},
    value::{
        Builtin, BuiltinFastResult, Closure, CoercionKind, Lambda, NixAttrs, NixContext, NixList,
        PointerEquality, Thunk, Value, canon_path,
    },
    vm::generators::GenCo,
    warnings::{EvalWarning, WarningKind},
};

use generators::{Generator, GeneratorState, call_functor};

use self::generators::{VMRequest, VMResponse};

/// Internal helper trait for taking a span from a variety of types, to make use
/// of `WithSpan` (defined below) more ergonomic at call sites.
trait GetSpan {
    fn get_span(self) -> Span;
}

impl<IO> GetSpan for &VM<'_, IO> {
    fn get_span(self) -> Span {
        self.reasonable_span
    }
}

impl GetSpan for &BytecodeFrame {
    fn get_span(self) -> Span {
        self.current_span()
    }
}

impl GetSpan for &Span {
    fn get_span(self) -> Span {
        *self
    }
}

impl GetSpan for Span {
    fn get_span(self) -> Span {
        self
    }
}

/// Internal helper trait for ergonomically converting from a `Result<T,
/// ErrorKind>` to a `Result<T, Error>` using the current span of a bytecode frame,
/// and chaining the VM's frame stack around it for printing a cause chain.
trait WithSpan<T, S: GetSpan, IO> {
    fn with_span(self, top_span: S, vm: &VM<IO>) -> Result<T, Error>;
}

impl<T, S: GetSpan, IO> WithSpan<T, S, IO> for Result<T, ErrorKind> {
    fn with_span(self, top_span: S, vm: &VM<IO>) -> Result<T, Error> {
        match self {
            Ok(something) => Ok(something),
            Err(kind) => {
                let mut error = Error::new(kind, top_span.get_span(), vm.source.clone());

                // Wrap the top-level error in chaining errors for each element
                // of the frame stack.
                for frame in vm.frames.iter().rev() {
                    match frame {
                        Frame::BytecodeFrame { span, .. } => {
                            error = Error::new(
                                ErrorKind::BytecodeError(Box::new(error)),
                                *span,
                                vm.source.clone(),
                            );
                        }
                        Frame::Generator { name, span, .. } => {
                            error = Error::new(
                                ErrorKind::NativeError {
                                    err: Box::new(error),
                                    gen_type: name,
                                },
                                *span,
                                vm.source.clone(),
                            );
                        }
                        Frame::ThunkUpdate { .. }
                        | Frame::CallArg { .. }
                        | Frame::ForceResult(_)
                        | Frame::Foldl { .. } => {}
                    }
                }

                Err(error)
            }
        }
    }
}

struct BytecodeFrame {
    /// The lambda currently being executed.
    lambda: Rc<Lambda>,

    /// Optional captured upvalues of this frame (if a thunk or
    /// closure if being evaluated).
    upvalues: Rc<Upvalues>,

    /// Instruction pointer to the instruction currently being
    /// executed.
    ip: CodeIdx,

    /// Stack offset, i.e. the frames "view" into the VM's full stack.
    stack_offset: usize,

    /// Base index into `VM::with_stack` belonging to this frame.
    with_stack_base: usize,
}

impl BytecodeFrame {
    /// Retrieve an upvalue from this frame at the given index.
    fn upvalue(&self, idx: UpvalueIdx) -> &Value {
        &self.upvalues[idx]
    }

    /// Borrow the chunk of this frame's lambda.
    fn chunk(&self) -> &Chunk {
        &self.lambda.chunk
    }

    /// Increment this frame's instruction pointer and return the operation that
    /// the pointer moved past.
    fn inc_ip(&mut self) -> Op {
        debug_assert!(
            self.ip.0 < self.chunk().code.len(),
            "out of bounds code at IP {} in {:p}",
            self.ip.0,
            self.lambda
        );

        let op = self.chunk().code[self.ip.0];
        self.ip += 1;
        op.into()
    }

    /// Read a varint-encoded operand and return it. The frame pointer is
    /// incremented internally.
    fn read_uvarint(&mut self) -> u64 {
        let (arg, size) = self.chunk().read_uvarint(self.ip.0);
        self.ip += size;
        arg
    }

    /// Read a fixed-size u16 and increment the frame pointer.
    fn read_u16(&mut self) -> u16 {
        let arg = self.chunk().read_u16(self.ip.0);
        self.ip += 2;
        arg
    }

    /// Construct an error result from the given ErrorKind and the source span
    /// of the current instruction.
    pub fn error<T, IO>(&self, vm: &VM<IO>, kind: ErrorKind) -> Result<T, Error> {
        Err(kind).with_span(self, vm)
    }

    /// Returns the current span. This is potentially expensive and should only
    /// be used when actually constructing an error or warning.
    pub fn current_span(&self) -> Span {
        self.chunk().get_span(self.ip - 1)
    }
}

/// A frame represents an execution state of the VM. The VM has a stack of
/// frames representing the nesting of execution inside of the VM, and operates
/// on the frame at the top.
///
/// When a frame has been fully executed, it is removed from the VM's frame
/// stack and expected to leave a result [`Value`] on the top of the stack.
enum Frame {
    /// BytecodeFrame represents the execution of Snix bytecode within a thunk,
    /// function or closure.
    BytecodeFrame {
        /// The bytecode frame itself, separated out into another type to pass it
        /// around easily.
        bytecode_frame: BytecodeFrame,

        /// Span from which the bytecode frame was launched.
        span: Span,
    },

    /// Generator represents a frame that can yield further
    /// instructions to the VM while its execution is being driven.
    ///
    /// A generator is essentially an asynchronous function that can
    /// be suspended while waiting for the VM to do something (e.g.
    /// thunk forcing), and resume at the same point.
    Generator {
        /// human-readable description of the generator,
        name: &'static str,

        /// Span from which the generator was launched.
        span: Span,

        state: GeneratorState,

        /// Generator itself, which can be resumed with `.resume()`.
        generator: Box<Generator>,
    },

    /// Updates `thunk` (and any flattened outer `also_update` thunks) with the
    /// result left on top of `VM::stack` by the child frame.
    ThunkUpdate {
        thunk: Thunk,
        also_update: Option<Box<Vec<Thunk>>>,
        span: Span,
    },

    /// Receives a forced/evaluated callable on top of `VM::stack`, pushes `arg`,
    /// and invokes it (used by `SuspendedCall`, `SuspendedCall2`, `Call1Force`, `Call2Force`).
    CallArg {
        arg: Value,
        span: Span,
    },

    /// Ensures the value left on top of `VM::stack` is forced before returning
    /// to the caller frame (used by `Call1Force` and `Call2Force`).
    ForceResult(Span),

    /// Drives `builtins.foldl'` without allocating a generator round-trip per element.
    Foldl {
        op: Value,
        list: NixList,
        idx: usize,
        span: Span,
    },
}

impl Frame {
    pub fn span(&self) -> Span {
        match self {
            Frame::BytecodeFrame { span, .. }
            | Frame::Generator { span, .. }
            | Frame::ThunkUpdate { span, .. }
            | Frame::CallArg { span, .. }
            | Frame::ForceResult(span)
            | Frame::Foldl { span, .. } => *span,
        }
    }
}

#[derive(Default)]
/// The `ImportCache` holds the `Value` resulting from `import`ing a certain
/// file, so that the same file doesn't need to be re-evaluated multiple times.
/// Currently the real path of the imported file (determined using
/// [`std::fs::canonicalize()`], not to be confused with our
/// [`crate::value::canon_path()`]) is used to identify the file,
/// just like C++ Nix does.
///
/// Errors while determining the real path are currently just ignored, since we
/// pass around some fake paths like `/__corepkgs__/fetchurl.nix`.
///
/// In the future, we could use something more sophisticated, like file hashes.
/// However, a consideration is that the eval cache is observable via impurities
/// like pointer equality and `builtins.trace`.
struct ImportCache {
    entries: FxHashMap<PathBuf, Value>,
    canon_cache: std::cell::RefCell<FxHashMap<PathBuf, PathBuf>>,
}

impl ImportCache {
    fn canonicalize_cached(&self, path: &Path) -> PathBuf {
        if let Some(cached) = self.canon_cache.borrow().get(path) {
            return cached.clone();
        }
        let resolved = match std::fs::canonicalize(path) {
            Ok(p) => p,
            Err(_) => path.to_owned(),
        };
        self.canon_cache
            .borrow_mut()
            .insert(path.to_owned(), resolved.clone());
        resolved
    }

    fn get(&self, path: impl AsRef<Path>) -> Option<&Value> {
        let key = self.canonicalize_cached(path.as_ref());
        self.entries.get(&key)
    }

    fn insert(&mut self, path: PathBuf, value: Value) -> Option<Value> {
        let key = self.canonicalize_cached(path.as_path());
        self.entries.insert(key, value)
    }
}

/// Path import cache, mapping absolute file paths to paths in the store.
#[derive(Default)]
struct PathImportCache(FxHashMap<PathBuf, PathBuf>);
impl PathImportCache {
    fn get(&self, path: impl AsRef<Path>) -> Option<PathBuf> {
        self.0.get(path.as_ref()).cloned()
    }

    fn insert(&mut self, path: PathBuf, imported_path: PathBuf) -> Option<PathBuf> {
        self.0.insert(path, imported_path)
    }
}

struct VM<'o, IO> {
    /// VM's frame stack, representing the execution contexts the VM is working
    /// through. Elements are usually pushed when functions are called, or
    /// thunks are being forced.
    frames: Vec<Frame>,

    /// The VM's top-level value stack. Within this stack, each code-executing
    /// frame holds a "view" of the stack representing the slice of the
    /// top-level stack that is relevant to its operation. This is done to avoid
    /// allocating a new `Vec` for each frame's stack.
    pub(crate) stack: Vec<Value>,

    /// Stack indices (absolute indexes into `stack`) of attribute
    /// sets from which variables should be dynamically resolved
    /// (`with`).
    with_stack: Vec<usize>,

    /// Runtime warnings collected during evaluation.
    warnings: Vec<EvalWarning>,

    /// Import cache, mapping absolute file paths to the value that
    /// they compile to. Note that this reuses thunks, too!
    // TODO: should probably be based on a file hash
    pub import_cache: ImportCache,

    /// Path import cache, mapping absolute file paths to paths in the store.
    // TODO: should probably be based on a file hash
    path_import_cache: PathImportCache,

    /// Data structure holding all source code evaluated in this VM,
    /// used for pretty error reporting.
    source: SourceCode,

    /// Parsed Nix search path, which is used to resolve `<...>`
    /// references.
    nix_search_path: NixSearchPath,

    /// Implementation of I/O operations used for impure builtins and
    /// features like `import`.
    io_handle: IO,

    /// Runtime observer which can print traces of runtime operations.
    observer: OptionalRuntimeObserver<'o>,

    /// Strong reference to the globals, guaranteeing that they are
    /// kept alive for the duration of evaluation.
    ///
    /// This is important because recursive builtins (specifically
    /// `import`) hold a weak reference to the builtins, while the
    /// original strong reference is held by the compiler which does
    /// not exist anymore at runtime.
    #[allow(dead_code)]
    globals: Rc<GlobalsMap>,

    /// A reasonably applicable span that can be used for errors in each
    /// execution situation.
    ///
    /// The VM should update this whenever control flow changes take place (i.e.
    /// entering or exiting a frame to yield control somewhere).
    reasonable_span: Span,

    /// This field is responsible for handling `builtins.tryEval`. When that
    /// builtin is encountered, it sends a special message to the VM which
    /// pushes the frame index that requested to be informed of catchable
    /// errors in this field.
    ///
    /// The frame stack is then laid out like this:
    ///
    /// ```notrust
    /// ┌──┬──────────────────────────┐
    /// │ 0│ `Result`-producing frame │
    /// ├──┼──────────────────────────┤
    /// │-1│ `builtins.tryEval` frame │
    /// ├──┼──────────────────────────┤
    /// │..│ ... other frames ...     │
    /// └──┴──────────────────────────┘
    /// ```
    ///
    /// Control is yielded to the outer VM loop, which evaluates the next frame
    /// and returns the result itself to the `builtins.tryEval` frame.
    try_eval_frames: Vec<usize>,
}

impl<'o, IO> VM<'o, IO>
where
    IO: AsRef<dyn EvalIO> + 'static,
{
    pub fn new(
        nix_search_path: NixSearchPath,
        io_handle: IO,
        observer: OptionalRuntimeObserver<'o>,
        source: SourceCode,
        globals: Rc<GlobalsMap>,
        reasonable_span: Span,
    ) -> Self {
        Self {
            nix_search_path,
            io_handle,
            observer,
            globals,
            reasonable_span,
            source,
            frames: vec![],
            stack: vec![],
            with_stack: vec![],
            warnings: vec![],
            import_cache: Default::default(),
            path_import_cache: Default::default(),
            try_eval_frames: vec![],
        }
    }

    /// Push a bytecode frame onto the frame stack.
    fn push_bytecode_frame(&mut self, span: Span, bytecode_frame: BytecodeFrame) {
        self.frames.push(Frame::BytecodeFrame {
            span,
            bytecode_frame,
        })
    }

    /// Run the VM's primary (outer) execution loop, continuing execution based
    /// on the current frame at the top of the frame stack.
    fn execute(mut self) -> EvalResult<RuntimeResult> {
        while let Some(frame) = self.frames.pop() {
            self.reasonable_span = frame.span();
            let frame_id = self.frames.len();

            match frame {
                Frame::BytecodeFrame {
                    bytecode_frame,
                    span,
                } => {
                    self.observer
                        .observe_enter_bytecode_frame(0, &bytecode_frame.lambda, frame_id);

                    match self.execute_bytecode(span, bytecode_frame) {
                        Ok(true) => {
                            self.observer
                                .observe_exit_bytecode_frame(frame_id, &self.stack);
                        }
                        Ok(false) => {
                            self.observer
                                .observe_suspend_bytecode_frame(frame_id, &self.stack);
                        }
                        Err(err) => return Err(err),
                    };
                }

                // Handle generator frames, which can request thunk forcing
                // during their execution.
                Frame::Generator {
                    name,
                    span,
                    state,
                    generator,
                } => {
                    self.observer
                        .observe_enter_generator(frame_id, name, &self.stack);

                    match self.run_generator(name, span, frame_id, state, generator, None) {
                        Ok(true) => {
                            self.observer
                                .observe_exit_generator(frame_id, name, &self.stack)
                        }
                        Ok(false) => {
                            self.observer
                                .observe_suspend_generator(frame_id, name, &self.stack)
                        }

                        Err(err) => return Err(err),
                    };
                }

                Frame::ThunkUpdate {
                    thunk,
                    also_update,
                    span,
                } => {
                    let val = self.stack_pop();
                    if let Value::Thunk(next) = val {
                        let mut also = also_update.unwrap_or_default();
                        also.push(thunk);
                        self.force_thunk_with_also(next, Some(also), span)?;
                    } else {
                        thunk.set_evaluated(val.clone());
                        if let Some(also) = also_update {
                            for other in *also {
                                other.set_evaluated(val.clone());
                            }
                        }
                        self.stack.push(val);
                    }
                }

                Frame::CallArg { arg, span } => {
                    let callee = self.stack_pop();
                    if let Value::Thunk(t) = callee {
                        match t.try_unwrap_forced() {
                            Ok(forced) => {
                                if forced.is_catchable() {
                                    self.stack.push(forced);
                                } else {
                                    self.stack.push(arg);
                                    self.call_value(span, None, forced)?;
                                }
                            }
                            Err(unforced) => {
                                self.frames.push(Frame::CallArg { arg, span });
                                self.force_thunk(unforced, span)?;
                            }
                        }
                    } else if callee.is_catchable() {
                        self.stack.push(callee);
                    } else {
                        self.stack.push(arg);
                        self.call_value(span, None, callee)?;
                    }
                }

                Frame::ForceResult(span) => {
                    let val = self.stack_pop();
                    if let Value::Thunk(t) = val {
                        match t.try_unwrap_forced() {
                            Ok(forced) => self.stack.push(forced),
                            Err(unforced) => self.force_thunk(unforced, span)?,
                        }
                    } else {
                        self.stack.push(val);
                    }
                }

                Frame::Foldl {
                    op,
                    list,
                    mut idx,
                    span,
                } => {
                    let mut acc = self.stack_pop();
                    if idx > 0 {
                        if let Value::Thunk(t) = acc {
                            match t.try_unwrap_forced() {
                                Ok(forced) => acc = forced,
                                Err(unforced) => {
                                    self.frames.push(Frame::Foldl {
                                        op,
                                        list,
                                        idx,
                                        span,
                                    });
                                    self.force_thunk(unforced, span)?;
                                    continue;
                                }
                            }
                        }
                        if acc.is_catchable() {
                            self.stack.push(acc);
                            continue;
                        }
                    }
                    if idx >= list.len() {
                        self.stack.push(acc);
                        continue;
                    }
                    if self.observer.0.is_none()
                        && let Value::Closure(ref outer_c) = op
                        && let Some(ref ci) = outer_c.lambda.curried_inner
                    {
                        let mut upvals = if ci.captures.is_empty() {
                            Upvalues::empty_rc()
                        } else {
                            Upvalues::build_foldl_captures(&ci.captures, &acc, &outer_c.upvalues)
                        };
                        let mut first_iter = true;
                        loop {
                            if !first_iter {
                                if let Value::Thunk(t) = acc {
                                    match t.try_unwrap_forced() {
                                        Ok(forced) => acc = forced,
                                        Err(unforced) => {
                                            self.frames.push(Frame::Foldl {
                                                op,
                                                list,
                                                idx,
                                                span,
                                            });
                                            self.force_thunk(unforced, span)?;
                                            break;
                                        }
                                    }
                                }
                                if acc.is_catchable() || idx >= list.len() {
                                    self.stack.push(acc);
                                    break;
                                }
                                if !ci.captures.is_empty() {
                                    if let Some(uv_mut) = Rc::get_mut(&mut upvals) {
                                        uv_mut.update_foldl_captures(
                                            &ci.captures,
                                            &acc,
                                            &outer_c.upvalues,
                                        );
                                    } else {
                                        upvals = Upvalues::build_foldl_captures(
                                            &ci.captures,
                                            &acc,
                                            &outer_c.upvalues,
                                        );
                                    }
                                }
                            }
                            first_iter = false;
                            let elem = list[idx].clone();
                            idx += 1;
                            self.stack.push(elem);
                            let base_frames = self.frames.len();
                            let bf = BytecodeFrame {
                                lambda: Rc::clone(&ci.inner),
                                upvalues: Rc::clone(&upvals),
                                ip: CodeIdx(0),
                                stack_offset: self.stack.len() - 1,
                                with_stack_base: self.with_stack.len(),
                            };
                            let _completed = self.execute_bytecode(span, bf)?;
                            if self.frames.len() == base_frames {
                                acc = self.stack_pop();
                            } else {
                                self.frames.insert(
                                    base_frames,
                                    Frame::Foldl {
                                        op,
                                        list,
                                        idx,
                                        span,
                                    },
                                );
                                break;
                            }
                        }
                        continue;
                    }
                    let elem = list[idx].clone();
                    idx += 1;
                    let op_call = op.clone();
                    self.frames.push(Frame::Foldl {
                        op,
                        list,
                        idx,
                        span,
                    });
                    self.frames.push(Frame::CallArg { arg: elem, span });
                    self.stack.push(acc);
                    self.call_value(span, None, op_call)?;
                }
            }
        }

        // Once no more frames are present, return the stack's top value as the
        // result.
        let value = self
            .stack
            .pop()
            .expect("Snix bug: runtime stack empty after execution");
        Ok(RuntimeResult {
            value,
            warnings: self.warnings,
        })
    }

    /// Run the VM's inner execution loop, processing Snix bytecode from a
    /// chunk. This function returns if:
    ///
    /// 1. The code has run to the end, and has left a value on the top of the
    ///    stack. In this case, the frame is not returned to the frame stack.
    ///
    /// 2. The code encounters a generator, in which case the frame in its
    ///    current state is pushed back on the stack, and the generator is left
    ///    on top of it for the outer loop to execute.
    ///
    /// 3. An error is encountered.
    ///
    /// This function *must* ensure that it leaves the frame stack in the
    /// correct order, especially when re-enqueuing a frame to execute.
    ///
    /// The return value indicates whether the bytecode has been executed to
    /// completion, or whether it has been suspended in favour of a generator.
    fn execute_bytecode(&mut self, span: Span, mut frame: BytecodeFrame) -> EvalResult<bool> {
        loop {
            let op = frame.inc_ip();
            self.observer.observe_execute_op(frame.ip, &op, &self.stack);

            match op {
                Op::ThunkSuspended | Op::ThunkClosure => {
                    let idx = frame.read_uvarint() as usize;

                    let blueprint = match &frame.chunk().constants[idx] {
                        Value::Blueprint(lambda) => lambda.clone(),
                        _ => panic!("compiler bug: non-blueprint in blueprint slot"),
                    };

                    let upvalues = self.populate_upvalues(&mut frame)?;
                    debug_assert!(
                        upvalues.len() == blueprint.upvalue_count as usize,
                        "TODO: new upvalue count not correct",
                    );

                    let thunk = if op == Op::ThunkClosure {
                        debug_assert!(
                            ((upvalues.len() > 0) || (upvalues.with_stack_len() > 0)),
                            "OpThunkClosure should not be called for plain lambdas",
                        );
                        Thunk::new_closure_with_upvalues(blueprint, Rc::new(upvalues))
                    } else {
                        Thunk::new_suspended_with_upvalues(
                            blueprint,
                            Rc::new(upvalues),
                            frame.current_span(),
                        )
                    };

                    self.stack.push(Value::Thunk(thunk));
                }

                Op::Force => {
                    if let Some(Value::Thunk(_)) = self.stack.last() {
                        let thunk = match self.stack_pop() {
                            Value::Thunk(t) => t,
                            _ => unreachable!(),
                        };
                        match thunk.try_unwrap_forced() {
                            Ok(val) => {
                                self.stack.push(val);
                            }
                            Err(unforced) => {
                                let gen_span = frame.current_span();
                                self.push_bytecode_frame(span, frame);
                                self.force_thunk(unforced, gen_span)?;
                                return Ok(false);
                            }
                        }
                    }
                }

                Op::GetUpvalue => {
                    let idx = UpvalueIdx(frame.read_uvarint() as usize);
                    let value = frame.upvalue(idx).clone();
                    self.stack.push(value);
                }

                // Discard the current frame.
                Op::Return => {
                    // TODO(amjoseph): I think this should assert `==` rather
                    // than `<=` but it fails with the stricter condition.
                    debug_assert!(self.stack.len() - 1 <= frame.stack_offset);
                    return Ok(true);
                }

                Op::Constant => {
                    let idx = frame.read_uvarint() as usize;

                    debug_assert!(
                        idx < frame.chunk().constants.len(),
                        "out of bounds constant at IP {} in {:p}",
                        frame.ip.0,
                        frame.lambda
                    );

                    let c = frame.chunk().constants[idx].clone();
                    self.stack.push(c);
                }

                Op::Call => {
                    let callable = self.stack_pop();
                    if let Value::Builtin(builtin) = callable {
                        let call_span = frame.current_span();
                        self.observer.observe_enter_builtin(builtin.name());
                        let arg = self.stack_pop();
                        match builtin.call_with_arg(arg, call_span) {
                            BuiltinFastResult::Partial(partial) => {
                                self.stack.push(Value::Builtin(partial));
                                continue;
                            }
                            BuiltinFastResult::Sync(res) => {
                                let val = res.with_span(call_span, self).map_err(|err| {
                                    // Preserve bytecode frame context when a sync builtin fails.
                                    Error::new(
                                        ErrorKind::BytecodeError(Box::new(err)),
                                        span,
                                        self.source.clone(),
                                    )
                                })?;
                                self.stack.push(val);
                                continue;
                            }
                            BuiltinFastResult::Async(gen_name, generator) => {
                                if frame.chunk().code.get(frame.ip.0).copied()
                                    != Some(Op::Return as u8)
                                {
                                    self.push_bytecode_frame(span, frame);
                                }
                                self.frames.push(Frame::Generator {
                                    generator: Box::new(generator),
                                    span: call_span,
                                    name: gen_name,
                                    state: GeneratorState::Running,
                                });
                                return Ok(true);
                            }
                        }
                    }
                    self.call_value(frame.current_span(), Some((span, frame)), callable)?;

                    // exit this loop and let the outer loop enter the new call
                    return Ok(true);
                }

                // Remove the given number of elements from the stack,
                // but retain the top value.
                Op::CloseScope => {
                    let count = frame.read_uvarint() as usize;
                    let target_idx = self.stack.len() - 1 - count;
                    self.stack[target_idx] = self.stack_pop();
                    self.stack.truncate(target_idx + 1);
                }

                Op::Closure => {
                    let idx = frame.read_uvarint() as usize;
                    let blueprint = match &frame.chunk().constants[idx] {
                        Value::Blueprint(lambda) => lambda.clone(),
                        _ => panic!("compiler bug: non-blueprint in blueprint slot"),
                    };

                    let upvalues = self.populate_upvalues(&mut frame)?;
                    let upvalue_count = upvalues.len();
                    debug_assert!(
                        upvalue_count == blueprint.upvalue_count as usize,
                        "TODO: new upvalue count not correct in closure",
                    );

                    debug_assert!(
                        (upvalue_count > 0 || upvalues.with_stack_len() > 0),
                        "OpClosure should not be called for plain lambdas"
                    );

                    self.stack
                        .push(Value::Closure(Rc::new(Closure::new_with_upvalues(
                            Rc::new(upvalues),
                            blueprint,
                        ))));
                }

                Op::AttrsSelect => lifted_pop! {
                    self(key, attrs) => {
                        let key = key.to_str().with_span(&frame, self)?;
                        let attrs = attrs.to_attrs().with_span(&frame, self)?;

                        match attrs.select(&key) {
                            Some(value) => self.stack.push(value.clone()),

                            None => {
                                return frame.error(
                                    self,
                                    ErrorKind::AttributeNotFound {
                                        name: key.to_str_lossy().into_owned()
                                    },
                                );
                            }
                        }
                    }
                },

                Op::JumpIfFalse => {
                    let offset = frame.read_u16() as usize;
                    debug_assert!(offset != 0);
                    if !self.stack_peek(0).as_bool().with_span(&frame, self)? {
                        frame.ip += offset;
                    }
                }

                Op::JumpIfCatchable => {
                    let offset = frame.read_u16() as usize;
                    debug_assert!(offset != 0);
                    if self.stack_peek(0).is_catchable() {
                        frame.ip += offset;
                    }
                }

                Op::JumpIfNoFinaliseRequest => {
                    let offset = frame.read_u16() as usize;
                    debug_assert!(offset != 0);
                    match self.stack_peek(0) {
                        Value::FinaliseRequest(finalise) => {
                            if !finalise {
                                frame.ip += offset;
                            }
                        }
                        val => panic!(
                            "Snix bug: OpJumIfNoFinaliseRequest: expected FinaliseRequest, but got {}",
                            val.type_of()
                        ),
                    }
                }

                Op::Pop => {
                    self.stack.pop();
                }

                Op::AttrsTrySelect => {
                    let key = self.stack_pop().to_str().with_span(&frame, self)?;
                    let value = match self.stack_pop() {
                        Value::Attrs(attrs) => match attrs.select(&key) {
                            Some(value) => value.clone(),
                            None => Value::AttrNotFound,
                        },

                        _ => Value::AttrNotFound,
                    };

                    self.stack.push(value);
                }

                Op::GetLocal => {
                    let local_idx = frame.read_uvarint() as usize;
                    let idx = frame.stack_offset + local_idx;
                    self.stack.push(self.stack[idx].clone());
                }

                Op::JumpIfNotFound => {
                    let offset = frame.read_u16() as usize;
                    debug_assert!(offset != 0);
                    if matches!(self.stack_peek(0), Value::AttrNotFound) {
                        self.stack_pop();
                        frame.ip += offset;
                    }
                }

                Op::Jump => {
                    let offset = frame.read_u16() as usize;
                    debug_assert!(offset != 0);
                    frame.ip += offset;
                }

                Op::Equal => lifted_pop! {
                    self(b, a) => {
                        let fast_eq = match (&a, &b) {
                            (Value::Null, Value::Null) => Some(true),
                            (Value::Bool(b1), Value::Bool(b2)) => Some(b1 == b2),
                            (Value::Integer(i1), Value::Integer(i2)) => Some(i1 == i2),
                            (Value::Float(f1), Value::Float(f2)) => Some(f1 == f2),
                            (Value::Integer(i), Value::Float(f)) => Some(*i as f64 == *f),
                            (Value::Float(f), Value::Integer(i)) => Some(*i as f64 == *f),
                            (Value::String(s1), Value::String(s2)) => Some(s1 == s2),
                            (Value::Path(p1), Value::Path(p2)) => Some(p1 == p2),
                            (Value::Thunk(_), _)
                            | (_, Value::Thunk(_))
                            | (Value::List(_), Value::List(_))
                            | (Value::Attrs(_), Value::Attrs(_)) => None,
                            // At top-level (`PointerEquality::ForbidAll`), closures/builtins and mismatched
                            // non-numeric leaf types are always `false`.
                            _ => Some(false),
                        };
                        if let Some(eq) = fast_eq {
                            self.stack.push(Value::Bool(eq));
                            continue;
                        }

                        let gen_span = frame.current_span();
                        self.push_bytecode_frame(span, frame);
                        self.enqueue_generator("nix_eq", gen_span, |co| {
                            a.nix_eq_owned_genco(b, co, PointerEquality::ForbidAll, gen_span)
                        });
                        return Ok(false);
                    }
                },

                // These assertion operations error out if the stack
                // top is not of the expected type. This is necessary
                // to implement some specific behaviours of Nix
                // exactly.
                Op::AssertBool => {
                    let val = self.stack_peek(0);
                    // TODO(edef): propagate this into is_bool, since bottom values *are* values of any type
                    if !val.is_catchable() && !val.is_bool() {
                        return frame.error(
                            self,
                            ErrorKind::TypeError {
                                expected: "bool",
                                actual: val.type_of(),
                            },
                        );
                    }
                }

                Op::AssertAttrs => {
                    let val = self.stack_peek(0);
                    // TODO(edef): propagate this into is_attrs, since bottom values *are* values of any type
                    if !val.is_catchable() && !val.is_attrs() {
                        return frame.error(
                            self,
                            ErrorKind::TypeError {
                                expected: "set",
                                actual: val.type_of(),
                            },
                        );
                    }
                }

                Op::Attrs => {
                    let count = frame.read_uvarint() as usize;
                    let pos_start = frame.read_uvarint() as usize;
                    let pos_len = frame.read_uvarint() as usize;
                    self.run_attrset(count, pos_start, pos_len, &frame)?
                }

                Op::AttrsUpdate => lifted_pop! {
                    self(rhs, lhs) => {
                        let rhs = rhs.to_attrs().with_span(&frame, self)?;
                        let lhs = lhs.to_attrs().with_span(&frame, self)?;
                        self.stack.push(Value::attrs(lhs.update(rhs)))
                    }
                },

                Op::Invert => lifted_pop! {
                    self(v) => {
                        let v = v.as_bool().with_span(&frame, self)?;
                        self.stack.push(Value::Bool(!v));
                    }
                },

                Op::List => {
                    let count = frame.read_uvarint() as usize;
                    if count == 0 {
                        self.stack.push(Value::List(NixList::empty()));
                    } else {
                        let start = self.stack.len() - count;
                        let list =
                            NixList::construct(count, self.stack.drain(start..).collect());
                        self.stack.push(Value::List(list));
                    }
                }

                Op::JumpIfTrue => {
                    let offset = frame.read_u16() as usize;
                    debug_assert!(offset != 0);
                    if self.stack_peek(0).as_bool().with_span(&frame, self)? {
                        frame.ip += offset;
                    }
                }

                Op::HasAttr => lifted_pop! {
                    self(key, attrs) => {
                        let key = key.to_str().with_span(&frame, self)?;
                        let result = match attrs {
                            Value::Attrs(attrs) => attrs.contains(&key),

                            // Nix allows use of `?` on non-set types, but
                            // always returns false in those cases.
                            _ => false,
                        };

                        self.stack.push(Value::Bool(result));
                    }
                },

                Op::Concat => lifted_pop! {
                    self(rhs, lhs) => {
                        let rhs = rhs.to_list().with_span(&frame, self)?.into_inner();
                        let mut lhs = lhs.to_list().with_span(&frame, self)?.into_inner();
                        lhs.extend(rhs.into_iter());
                        if lhs.capacity() > lhs.len().saturating_mul(2) && lhs.capacity() > 16 {
                            lhs.shrink_to_fit();
                        }
                        self.stack.push(Value::List(lhs.into()))
                    }
                },

                Op::ResolveWith => {
                    let ident = self.stack_pop().to_str().with_span(&frame, self)?;

                    // Re-enqueue this frame.
                    let op_span = frame.current_span();
                    let with_stack_base = frame.with_stack_base;
                    self.push_bytecode_frame(span, frame);

                    // Construct a generator frame doing the lookup in constant
                    // stack space.
                    let with_stack_len = self.with_stack.len();
                    let closed_with_stack_len = self
                        .last_bytecode_frame()
                        .map(|frame| frame.upvalues.with_stack_len())
                        .unwrap_or(0);

                    self.enqueue_generator("resolve_with", op_span, |co| {
                        resolve_with(
                            co,
                            ident.into(),
                            with_stack_base,
                            with_stack_len,
                            closed_with_stack_len,
                        )
                    });

                    return Ok(false);
                }

                Op::Finalise => {
                    let idx = frame.read_uvarint() as usize;
                    match &self.stack[frame.stack_offset + idx] {
                        Value::Closure(_) => panic!("attempted to finalise a closure"),
                        Value::Thunk(thunk) => thunk.finalise(&self.stack[frame.stack_offset..]),
                        _ => panic!("attempted to finalise a non-thunk"),
                    }
                }

                Op::CoerceToString => {
                    let kind: CoercionKind = frame.chunk().code[frame.ip.0].into();
                    frame.ip.0 += 1;

                    let value = self.stack_pop();
                    match value {
                        Value::String(_) => {
                            self.stack.push(value);
                            continue;
                        }
                        Value::Path(ref p) if !kind.import_paths => {
                            let s = NixString::from(p.as_os_str().as_encoded_bytes());
                            self.stack.push(Value::String(s));
                            continue;
                        }
                        Value::Null | Value::Bool(false) if kind.strong => {
                            self.stack.push(Value::String(NixString::from("")));
                            continue;
                        }
                        Value::Bool(true) if kind.strong => {
                            self.stack.push(Value::String(NixString::from("1")));
                            continue;
                        }
                        Value::Integer(i) if kind.strong => {
                            self.stack.push(Value::String(NixString::from(i.to_string())));
                            continue;
                        }
                        Value::Float(f) if kind.strong => {
                            self.stack.push(Value::String(NixString::from(format!("{f:.6}"))));
                            continue;
                        }
                        _ => {}
                    }
                    let gen_span = frame.current_span();
                    self.push_bytecode_frame(span, frame);

                    self.enqueue_generator("coerce_to_string", gen_span, |co| {
                        value.coerce_to_string(co, kind, gen_span)
                    });

                    return Ok(false);
                }

                Op::Interpolate => self.run_interpolate(frame.read_uvarint(), &frame)?,

                Op::ValidateClosedFormals => {
                    let formals = frame.lambda.formals.as_ref().expect(
                        "OpValidateClosedFormals called within the frame of a lambda without formals",
                    );

                    let peeked = self.stack_peek(0);
                    if peeked.is_catchable() {
                        continue;
                    }

                    let args = peeked.to_attrs().with_span(&frame, self)?;
                    for arg in args.keys() {
                        if !formals.contains(arg) {
                            return frame.error(
                                self,
                                ErrorKind::UnexpectedArgumentFormals {
                                    arg: arg.clone(),
                                    formals_span: formals.span,
                                },
                            );
                        }
                    }
                }

                Op::Add => lifted_pop! {
                    self(b, a) => {
                        match (&a, &b) {
                            (Value::Integer(i1), Value::Integer(i2)) => {
                                self.stack.push(Value::Integer(i1 + i2));
                                continue;
                            }
                            (Value::Float(f1), Value::Float(f2)) => {
                                self.stack.push(Value::Float(f1 + f2));
                                continue;
                            }
                            (Value::Integer(i1), Value::Float(f2)) => {
                                self.stack.push(Value::Float(*i1 as f64 + f2));
                                continue;
                            }
                            (Value::Float(f1), Value::Integer(i2)) => {
                                self.stack.push(Value::Float(f1 + *i2 as f64));
                                continue;
                            }
                            (Value::String(s1), Value::String(s2)) => {
                                self.stack.push(Value::String(s1.concat(s2)));
                                continue;
                            }
                            _ => {}
                        }
                        let gen_span = frame.current_span();
                        self.push_bytecode_frame(span, frame);

                        // OpAdd can add not just numbers, but also string-like
                        // things, which requires more VM logic. This operation is
                        // evaluated in a generator frame.
                        self.enqueue_generator("add_values", gen_span, |co| add_values(co, a, b));
                        return Ok(false);
                    }
                },

                Op::Sub => lifted_pop! {
                    self(b, a) => {
                        let result = arithmetic_op!(&a, &b, -).with_span(&frame, self)?;
                        self.stack.push(result);
                    }
                },

                Op::Mul => lifted_pop! {
                    self(b, a) => {
                        let result = arithmetic_op!(&a, &b, *).with_span(&frame, self)?;
                        self.stack.push(result);
                    }
                },

                Op::Div => lifted_pop! {
                    self(b, a) => {
                        match b {
                            Value::Integer(0) => return frame.error(self, ErrorKind::DivisionByZero),
                            Value::Float(0.0_f64) => {
                                return frame.error(self, ErrorKind::DivisionByZero)
                            }
                            _ => {}
                        };

                        let result = arithmetic_op!(&a, &b, /).with_span(&frame, self)?;
                        self.stack.push(result);
                    }
                },

                Op::Negate => match self.stack_pop() {
                    Value::Integer(i) => self.stack.push(Value::Integer(-i)),
                    Value::Float(f) => self.stack.push(Value::Float(-f)),
                    Value::Catchable(cex) => self.stack.push(Value::Catchable(cex)),
                    v => {
                        return frame.error(
                            self,
                            ErrorKind::TypeError {
                                expected: "number (either int or float)",
                                actual: v.type_of(),
                            },
                        );
                    }
                },

                Op::Less => cmp_op!(self, frame, span, <),
                Op::LessOrEq => cmp_op!(self, frame, span, <=),
                Op::More => cmp_op!(self, frame, span, >),
                Op::MoreOrEq => cmp_op!(self, frame, span, >=),

                Op::FindFile => match self.stack_pop() {
                    Value::UnresolvedPath(path) => {
                        let resolved = self
                            .nix_search_path
                            .resolve(&self.io_handle, *path)
                            .with_span(&frame, self)?;
                        self.stack.push(resolved.into());
                    }

                    _ => panic!("Snix bug: OpFindFile called on non-UnresolvedPath"),
                },

                Op::ResolveHomePath => match self.stack_pop() {
                    Value::UnresolvedPath(path) => {
                        // FUTUREWORK: this only works on Linux and Darwin. Other platforms?
                        let home_dir = self
                            .io_handle
                            .as_ref()
                            .get_env(OsStr::new("HOME"))
                            .filter(|h| !h.is_empty())
                            .map(PathBuf::from);

                        match home_dir {
                            None => {
                                return frame.error(
                                    self,
                                    ErrorKind::RelativePathResolution(
                                        "failed to determine home directory".into(),
                                    ),
                                );
                            }
                            Some(mut buf) => {
                                buf.push(*path);
                                self.stack.push(buf.into());
                            }
                        };
                    }

                    _ => {
                        panic!("Snix bug: OpResolveHomePath called on non-UnresolvedPath")
                    }
                },

                Op::InterpolatePath => self.run_interpolate_path(frame.read_uvarint(), &frame)?,

                Op::PushWith => self
                    .with_stack
                    .push(frame.stack_offset + frame.read_uvarint() as usize),

                Op::PopWith => {
                    self.with_stack.pop();
                }

                Op::AssertFail => {
                    self.stack
                        .push(Value::from(CatchableErrorKind::AssertionFailed));
                }

                Op::GetLocalForce => {
                    let local_idx = frame.read_uvarint() as usize;
                    let idx = frame.stack_offset + local_idx;
                    match &self.stack[idx] {
                        Value::Thunk(t) => {
                            if let Some(forced) = t.peek_forced() {
                                self.stack.push(forced);
                            } else {
                                let unforced = t.clone();
                                let gen_span = frame.current_span();
                                self.push_bytecode_frame(span, frame);
                                self.force_thunk(unforced, gen_span)?;
                                return Ok(false);
                            }
                        }
                        other => self.stack.push(other.clone()),
                    }
                }

                Op::GetUpvalueForce => {
                    let idx = UpvalueIdx(frame.read_uvarint() as usize);
                    match frame.upvalue(idx) {
                        Value::Thunk(t) => {
                            if let Some(forced) = t.peek_forced() {
                                self.stack.push(forced);
                            } else {
                                let unforced = t.clone();
                                let gen_span = frame.current_span();
                                self.push_bytecode_frame(span, frame);
                                self.force_thunk(unforced, gen_span)?;
                                return Ok(false);
                            }
                        }
                        other => self.stack.push(other.clone()),
                    }
                }

                Op::AttrsSelectConst => {
                    let cache_idx = frame.read_uvarint() as usize;
                    let attrs = self.stack_pop();
                    if attrs.is_catchable() {
                        self.stack.push(attrs);
                        continue;
                    }
                    let attrs = attrs.to_attrs().with_span(&frame, self)?;
                    let cache = &frame.chunk().attr_select_caches[cache_idx];
                    let key = match &frame.chunk().constants[cache.key_const_idx as usize] {
                        Value::String(s) => s,
                        _ => unreachable!(),
                    };
                    match attrs.select_cached(key, cache.key_hash, &cache.hint_idx) {
                        Some(value) => self.stack.push(value.clone()),
                        None => {
                            return frame.error(
                                self,
                                ErrorKind::AttributeNotFound {
                                    name: key.to_str_lossy().into_owned(),
                                },
                            );
                        }
                    }
                }

                Op::AttrsTrySelectConst => {
                    let cache_idx = frame.read_uvarint() as usize;
                    let value = match self.stack_pop() {
                        Value::Attrs(attrs) => {
                            let cache = &frame.chunk().attr_select_caches[cache_idx];
                            let key = match &frame.chunk().constants[cache.key_const_idx as usize] {
                                Value::String(s) => s,
                                _ => unreachable!(),
                            };
                            match attrs.select_cached(key, cache.key_hash, &cache.hint_idx) {
                                Some(value) => value.clone(),
                                None => Value::AttrNotFound,
                            }
                        }
                        _ => Value::AttrNotFound,
                    };
                    self.stack.push(value);
                }

                Op::GetLocalSelectConst => {
                    let local_idx = frame.read_uvarint() as usize;
                    let cache_idx = frame.read_uvarint() as usize;
                    let target = &self.stack[frame.stack_offset + local_idx];
                    if target.is_catchable() {
                        self.stack.push(target.clone());
                        continue;
                    }
                    let cache = &frame.chunk().attr_select_caches[cache_idx];
                    let key = match &frame.chunk().constants[cache.key_const_idx as usize] {
                        Value::String(s) => s,
                        _ => unreachable!(),
                    };
                    let selected = match target {
                        Value::Attrs(attrs) => {
                            attrs.select_cached(key, cache.key_hash, &cache.hint_idx).cloned()
                        }
                        other => {
                            let attrs = other.to_attrs().with_span(&frame, self)?;
                            attrs.select_cached(key, cache.key_hash, &cache.hint_idx).cloned()
                        }
                    };
                    match selected {
                        Some(value) => self.stack.push(value),
                        None => {
                            return frame.error(
                                self,
                                ErrorKind::AttributeNotFound {
                                    name: key.to_str_lossy().into_owned(),
                                },
                            );
                        }
                    }
                }

                Op::GetLocalTrySelectConst => {
                    let local_idx = frame.read_uvarint() as usize;
                    let cache_idx = frame.read_uvarint() as usize;
                    let value = match &self.stack[frame.stack_offset + local_idx] {
                        Value::Attrs(attrs) => {
                            let cache = &frame.chunk().attr_select_caches[cache_idx];
                            let key = match &frame.chunk().constants[cache.key_const_idx as usize] {
                                Value::String(s) => s,
                                _ => unreachable!(),
                            };
                            match attrs.select_cached(key, cache.key_hash, &cache.hint_idx) {
                                Some(value) => value.clone(),
                                None => Value::AttrNotFound,
                            }
                        }
                        _ => Value::AttrNotFound,
                    };
                    self.stack.push(value);
                }

                // Encountering an invalid opcode is a critical error in the
                // VM/compiler.
                Op::Invalid => {
                    panic!("Snix bug: attempted to execute invalid opcode")
                }
            }
        }
    }
}

/// Implementation of helper functions for the runtime logic above.
impl<IO> VM<'_, IO>
where
    IO: AsRef<dyn EvalIO> + 'static,
{
    pub(crate) fn stack_pop(&mut self) -> Value {
        self.stack.pop().expect("runtime stack empty")
    }

    fn stack_peek(&self, offset: usize) -> &Value {
        &self.stack[self.stack.len() - 1 - offset]
    }

    fn run_attrset(
        &mut self,
        count: usize,
        pos_start: usize,
        pos_len: usize,
        frame: &BytecodeFrame,
    ) -> EvalResult<()> {
        if count == 0 {
            self.stack.push(Value::attrs(NixAttrs::empty()));
            return Ok(());
        }
        let spans = if pos_len == 0 {
            &[]
        } else {
            &frame.chunk().attrsets_pos_spans[pos_start..pos_start + pos_len]
        };
        let start = self.stack.len() - count * 2;
        let attrs = NixAttrs::construct_from_drain(count, self.stack.drain(start..), spans)
            .with_span(frame, self)?
            .map(Value::attrs)
            .into();

        self.stack.push(attrs);
        Ok(())
    }

    /// Access the last bytecode frame present in the frame stack.
    fn last_bytecode_frame(&self) -> Option<&BytecodeFrame> {
        for frame in self.frames.iter().rev() {
            if let Frame::BytecodeFrame { bytecode_frame, .. } = frame {
                return Some(bytecode_frame);
            }
        }

        None
    }

    /// Push an already constructed warning.
    pub fn push_warning(&mut self, warning: EvalWarning) {
        self.warnings.push(warning);
    }

    /// Emit a warning with the given WarningKind and the source span
    /// of the current instruction.
    pub fn emit_warning(&mut self, kind: WarningKind) {
        self.push_warning(EvalWarning {
            kind,
            span: self.get_span(),
        });
    }

    /// Interpolate string fragments by popping the specified number of
    /// fragments of the stack, evaluating them to strings, and pushing
    /// the concatenated result string back on the stack.
    fn run_interpolate(&mut self, count: u64, frame: &BytecodeFrame) -> EvalResult<()> {
        let mut out = BString::default();
        // Interpolation propagates the context and union them.
        let mut context: Option<std::sync::Arc<NixContext>> = None;

        for i in 0..count {
            let val = self.stack_pop();
            if val.is_catchable() {
                for _ in (i + 1)..count {
                    self.stack.pop();
                }
                self.stack.push(val);
                return Ok(());
            }
            let mut nix_string = val.to_contextful_str().with_span(frame, self)?;
            out.push_str(nix_string.as_bstr());
            NixString::extend_context_arc(&mut context, nix_string.take_context_arc());
        }

        self.stack
            .push(Value::String(NixString::new_context_from_arc(context, out)));
        Ok(())
    }

    /// Interpolate path fragments by popping the specified number of
    /// fragments off the stack, evaluating them into a single path,
    /// and pushing a Path value back on the stack.
    fn run_interpolate_path(&mut self, count: u64, frame: &BytecodeFrame) -> EvalResult<()> {
        // Similar pattern to run_interpolate for strings but simpler
        let mut path_str = String::new();

        for i in 0..count {
            let val = self.stack_pop();
            if val.is_catchable() {
                // If we encounter an error, discard remaining parts and propagate the error
                for _ in (i + 1)..count {
                    self.stack.pop();
                }
                self.stack.push(val);
                return Ok(());
            }

            // For path interpolation, we only accept string and path values
            match val {
                Value::String(s) => {
                    path_str.push_str(&s.as_bytes().to_str_lossy());
                }
                Value::Path(p) => {
                    path_str.push_str(&p.to_string_lossy());
                }
                _ => {
                    return frame.error(
                        self,
                        ErrorKind::TypeError {
                            expected: "string or path",
                            actual: val.type_of(),
                        },
                    );
                }
            }
        }

        // Create a canonical path from the concatenated string
        let path = canon_path(PathBuf::from(path_str));
        self.stack.push(Value::Path(Box::new(path)));

        Ok(())
    }

    /// Apply an argument from the stack to a builtin, and attempt to call it.
    ///
    /// All calls are tail-calls in Snix, as every function application is a
    /// separate thunk and OpCall is thus the last result in the thunk.
    ///
    /// Due to this, once control flow exits this function, the generator will
    /// automatically be run by the VM.
    /// Force a thunk directly via lightweight VM frames (`ThunkUpdate`/`CallArg`)
    /// without allocating a `genawaiter` coroutine.
    pub(super) fn force_thunk(&mut self, thunk: Thunk, span: Span) -> EvalResult<()> {
        self.force_thunk_with_also(thunk, None, span)
    }

    pub(super) fn force_thunk_with_also(
        &mut self,
        mut thunk: Thunk,
        mut also_update: Option<Box<Vec<Thunk>>>,
        span: Span,
    ) -> EvalResult<()> {
        use crate::value::ForceStep;
        loop {
            match thunk.take_force_step(span) {
                ForceStep::Evaluated(val) => {
                    if let Some(also) = also_update {
                        for other in *also {
                            other.set_evaluated(val.clone());
                        }
                    }
                    self.stack.push(val);
                    return Ok(());
                }
                ForceStep::InfiniteRecursion(err) => {
                    return Err(err).with_span(span, self);
                }
                ForceStep::Native(native) => {
                    let val = native().with_span(span, self)?;
                    thunk.set_evaluated(val);
                    continue;
                }
                ForceStep::FlattenSelf => {
                    continue;
                }
                ForceStep::Nested(inner) => {
                    also_update.get_or_insert_with(Default::default).push(thunk);
                    thunk = inner;
                    continue;
                }
                ForceStep::Suspended {
                    lambda,
                    upvalues,
                    span: thunk_span,
                } => {
                    self.frames.push(Frame::ThunkUpdate {
                        thunk,
                        also_update,
                        span: thunk_span,
                    });
                    self.frames.push(Frame::BytecodeFrame {
                        span: thunk_span,
                        bytecode_frame: BytecodeFrame {
                            lambda,
                            upvalues,
                            ip: CodeIdx(0),
                            stack_offset: self.stack.len(),
                            with_stack_base: self.with_stack.len(),
                        },
                    });
                    return Ok(());
                }
                ForceStep::SuspendedCall {
                    callee,
                    arg,
                    span: call_span,
                } => {
                    self.frames.push(Frame::ThunkUpdate {
                        thunk,
                        also_update,
                        span: call_span,
                    });
                    if let Value::Thunk(ct) = callee {
                        match ct.try_unwrap_forced() {
                            Ok(forced) => {
                                if forced.is_catchable() {
                                    self.stack.push(forced);
                                    return Ok(());
                                }
                                self.stack.push(arg);
                                return self.call_value(call_span, None, forced);
                            }
                            Err(unforced) => {
                                self.frames.push(Frame::CallArg {
                                    arg,
                                    span: call_span,
                                });
                                thunk = unforced;
                                also_update = None;
                                continue;
                            }
                        }
                    } else if callee.is_catchable() {
                        self.stack.push(callee);
                        return Ok(());
                    } else {
                        self.stack.push(arg);
                        return self.call_value(call_span, None, callee);
                    }
                }
                ForceStep::SuspendedCall2 {
                    callee,
                    arg1,
                    arg2,
                    span: call_span,
                } => {
                    self.frames.push(Frame::ThunkUpdate {
                        thunk,
                        also_update,
                        span: call_span,
                    });
                    self.frames.push(Frame::CallArg {
                        arg: arg2,
                        span: call_span,
                    });
                    if let Value::Thunk(ct) = callee {
                        match ct.try_unwrap_forced() {
                            Ok(forced) => {
                                if forced.is_catchable() {
                                    self.stack.push(forced);
                                    return Ok(());
                                }
                                self.stack.push(arg1);
                                return self.call_value(call_span, None, forced);
                            }
                            Err(unforced) => {
                                self.frames.push(Frame::CallArg {
                                    arg: arg1,
                                    span: call_span,
                                });
                                thunk = unforced;
                                also_update = None;
                                continue;
                            }
                        }
                    } else if callee.is_catchable() {
                        self.stack.push(callee);
                        return Ok(());
                    } else {
                        self.stack.push(arg1);
                        return self.call_value(call_span, None, callee);
                    }
                }
            }
        }
    }

    fn call_builtin(&mut self, span: Span, builtin: Builtin) -> EvalResult<()> {
        let builtin_name = builtin.name();
        self.observer.observe_enter_builtin(builtin_name);

        let arg = self.stack_pop();

        match builtin.call_with_arg(arg, span) {
            BuiltinFastResult::Partial(partial) => self.stack.push(Value::Builtin(partial)),
            BuiltinFastResult::Sync(res) => {
                let val = res.with_span(span, self)?;
                self.stack.push(val);
            }
            BuiltinFastResult::Async(name, generator) => self.frames.push(Frame::Generator {
                generator: Box::new(generator),
                span,
                name,
                state: GeneratorState::Running,
            }),
        }

        Ok(())
    }

    fn call_value(
        &mut self,
        span: Span,
        parent: Option<(Span, BytecodeFrame)>,
        callable: Value,
    ) -> EvalResult<()> {
        match callable {
            Value::Builtin(builtin) => {
                if let Some((parent_span, parent_frame)) = parent
                    && parent_frame.chunk().code.get(parent_frame.ip.0).copied()
                        != Some(Op::Return as u8)
                {
                    self.push_bytecode_frame(parent_span, parent_frame);
                }
                self.call_builtin(span, builtin)
            }
            Value::Thunk(thunk) => self.call_value(span, parent, thunk.value().clone()),

            Value::Closure(closure) => {
                let lambda = closure.lambda();
                self.observer.observe_tail_call(self.frames.len(), &lambda);

                // The stack offset is always `stack.len() - arg_count`, and
                // since this branch handles native Nix functions (which always
                // take only a single argument and are curried), the offset is
                // `stack_len - 1`.
                let stack_offset = self.stack.len() - 1;

                // Reenqueue the parent frame, which should only have
                // `OpReturn` left. Not throwing it away leads to more
                // useful error traces.
                if let Some((parent_span, parent_frame)) = parent {
                    self.push_bytecode_frame(parent_span, parent_frame);
                }

                self.push_bytecode_frame(
                    span,
                    BytecodeFrame {
                        lambda,
                        upvalues: closure.upvalues(),
                        ip: CodeIdx(0),
                        stack_offset,
                        with_stack_base: self.with_stack.len(),
                    },
                );

                Ok(())
            }

            // Attribute sets with a __functor attribute are callable.
            val @ Value::Attrs(_) => {
                if let Some((parent_span, parent_frame)) = parent {
                    self.push_bytecode_frame(parent_span, parent_frame);
                }

                self.enqueue_generator("__functor call", span, |co| call_functor(co, val));
                Ok(())
            }

            val @ Value::Catchable(_) => {
                if let Some((parent_span, parent_frame)) = parent
                    && parent_frame.chunk().code.get(parent_frame.ip.0).copied()
                        != Some(Op::Return as u8)
                {
                    self.push_bytecode_frame(parent_span, parent_frame);
                }
                // the argument that we tried to apply a catchable to
                self.stack.pop();
                // applying a `throw` to anything is still a `throw`, so we just
                // push it back on the stack.
                self.stack.push(val);
                Ok(())
            }

            v => Err(ErrorKind::NotCallable(v.type_of())).with_span(span, self),
        }
    }

    /// Populate the upvalue fields of a thunk or closure under construction.
    ///
    /// See the closely tied function `emit_upvalue_data` in the compiler
    /// implementation for details on the argument processing.
    fn populate_upvalues(&self, frame: &mut BytecodeFrame) -> EvalResult<Upvalues> {
        let data = UpvalueData::from_raw(frame.read_uvarint());
        let count = data.count();
        let capture_with = data.captures_with();

        if !capture_with && count == 0 {
            return Ok(Upvalues::empty());
        }

        if !capture_with && count == 1 {
            let pos = Position(frame.read_uvarint());
            let val = if let Some(stack_idx) = pos.runtime_stack_index() {
                let idx = frame.stack_offset + stack_idx.0;
                match self.stack.get(idx) {
                    Some(val) => val.clone(),
                    None => {
                        return frame.error(
                            self,
                            ErrorKind::SnixBug {
                                msg: "upvalue to be captured was missing on stack",
                                metadata: Some(Rc::new(json!({
                                    "ip": format!("{:#x}", frame.ip.0 - 1),
                                    "stack_idx(relative)": stack_idx.0,
                                    "stack_idx(absolute)": idx,
                                }))),
                            },
                        );
                    }
                }
            } else if let Some(idx) = pos.runtime_deferred_local() {
                Value::DeferredUpvalue(idx)
            } else if let Some(idx) = pos.runtime_upvalue_index() {
                frame.upvalue(idx).clone()
            } else {
                panic!("Snix bug: invalid capture position emitted")
            };
            return Ok(Upvalues::one(val));
        }

        let mut static_upvalues = Vec::with_capacity(count);

        let with_stack = if capture_with {
            // Start the captured with_stack off of the
            // current bytecode frame's captured with_stack, ...
            let mut captured_with_stack = frame.upvalues.with_stack().to_vec();
            let local_with = &self.with_stack[frame.with_stack_base..];
            // and extend it to a size that fits this frame's with_stack
            captured_with_stack.reserve_exact(local_with.len());

            for idx in local_with {
                captured_with_stack.push(self.stack[*idx].clone());
            }

            captured_with_stack
        } else {
            vec![]
        };

        for _ in 0..count {
            let pos = Position(frame.read_uvarint());

            if let Some(stack_idx) = pos.runtime_stack_index() {
                let idx = frame.stack_offset + stack_idx.0;

                let val = match self.stack.get(idx) {
                    Some(val) => val.clone(),
                    None => {
                        // TODO: maybe panic here?
                        return frame.error(
                            self,
                            ErrorKind::SnixBug {
                                msg: "upvalue to be captured was missing on stack",
                                metadata: Some(Rc::new(json!({
                                    "ip": format!("{:#x}", frame.ip.0 - 1),
                                    "stack_idx(relative)": stack_idx.0,
                                    "stack_idx(absolute)": idx,
                                }))),
                            },
                        );
                    }
                };

                static_upvalues.push(val);
            } else if let Some(idx) = pos.runtime_deferred_local() {
                static_upvalues.push(Value::DeferredUpvalue(idx));
            } else if let Some(idx) = pos.runtime_upvalue_index() {
                static_upvalues.push(frame.upvalue(idx).clone());
            } else {
                panic!("Snix bug: invalid capture position emitted")
            }
        }

        Ok(Upvalues::from_raw_parts(static_upvalues, with_stack))
    }
}

// TODO(amjoseph): de-asyncify this
/// Resolve a dynamically bound identifier (through `with`) by looking
/// for matching values in the with-stacks carried at runtime.
async fn resolve_with(
    co: GenCo,
    ident: BString,
    vm_with_base: usize,
    vm_with_len: usize,
    upvalue_with_len: usize,
) -> Result<Value, ErrorKind> {
    /// Fetch and force a value on the with-stack from the VM.
    async fn fetch_forced_with(co: &GenCo, idx: usize) -> Value {
        match co.yield_(VMRequest::WithValue(idx)).await {
            VMResponse::Value(value) => value,
            msg => panic!("Snix bug: VM responded with incorrect generator message: {msg}"),
        }
    }

    /// Fetch and force a value on the *captured* with-stack from the VM.
    async fn fetch_captured_with(co: &GenCo, idx: usize) -> Value {
        match co.yield_(VMRequest::CapturedWithValue(idx)).await {
            VMResponse::Value(value) => value,
            msg => panic!("Snix bug: VM responded with incorrect generator message: {msg}"),
        }
    }

    for with_stack_idx in (vm_with_base..vm_with_len).rev() {
        // TODO(tazjin): is this branch still live with the current with-thunking?
        let with = fetch_forced_with(&co, with_stack_idx).await;

        if with.is_catchable() {
            return Ok(with);
        }

        match with.to_attrs()?.select(&ident) {
            None => continue,
            Some(val) => return Ok(val.clone()),
        }
    }

    for upvalue_with_idx in (0..upvalue_with_len).rev() {
        let with = fetch_captured_with(&co, upvalue_with_idx).await;

        if with.is_catchable() {
            return Ok(with);
        }

        match with.to_attrs()?.select(&ident) {
            None => continue,
            Some(val) => return Ok(val.clone()),
        }
    }

    Err(ErrorKind::UnknownDynamicVariable(ident.to_string()))
}

// TODO(amjoseph): de-asyncify this
async fn add_values(co: GenCo, a: Value, b: Value) -> Result<Value, ErrorKind> {
    // What we try to do is solely determined by the type of the first value!
    let result = match (a, b) {
        (Value::Path(p), v) => {
            let mut path = p.into_os_string();
            match generators::request_string_coerce(
                &co,
                v,
                CoercionKind {
                    strong: false,

                    // Concatenating a Path with something else results in a
                    // Path, so we don't need to import any paths (paths
                    // imported by Nix always exist as a string, unless
                    // converted by the user). In C++ Nix they even may not
                    // contain any string context, the resulting error of such a
                    // case can not be replicated by us.
                    import_paths: false,
                    // FIXME(raitobezarius): per https://b.tvl.fyi/issues/364, this is a usecase
                    // for having a `reject_context: true` option here. This didn't occur yet in
                    // nixpkgs during my evaluations, therefore, I skipped it.
                },
            )
            .await
            {
                Ok(vs) => {
                    path.push(vs.to_os_str()?);
                    crate::value::canon_path(PathBuf::from(path)).into()
                }
                Err(c) => Value::Catchable(Box::new(c)),
            }
        }
        (Value::String(s1), Value::String(s2)) => Value::String(s1.concat(&s2)),
        (Value::String(s1), v) => generators::request_string_coerce(
            &co,
            v,
            CoercionKind {
                strong: false,
                // Behaves the same as string interpolation
                import_paths: true,
            },
        )
        .await
        .map(|s2| Value::String(s1.concat(&s2)))
        .into(),
        (a @ Value::Integer(_), b) | (a @ Value::Float(_), b) => arithmetic_op!(&a, &b, +)?,
        (a, b) => {
            let r1 = generators::request_string_coerce(
                &co,
                a,
                CoercionKind {
                    strong: false,
                    import_paths: false,
                },
            )
            .await;
            let r2 = generators::request_string_coerce(
                &co,
                b,
                CoercionKind {
                    strong: false,
                    import_paths: false,
                },
            )
            .await;
            match (r1, r2) {
                (Ok(s1), Ok(s2)) => Value::String(s1.concat(&s2)),
                (Err(c), _) => return Ok(Value::from(c)),
                (_, Err(c)) => return Ok(Value::from(c)),
            }
        }
    };

    Ok(result)
}

/// The result of a VM's runtime evaluation.
pub struct RuntimeResult {
    pub value: Value,
    pub warnings: Vec<EvalWarning>,
}

// TODO(amjoseph): de-asyncify this
/// Generator that retrieves the final value from the stack, and deep-forces it
/// before returning.
async fn final_deep_force(co: GenCo) -> Result<Value, ErrorKind> {
    let value = generators::request_stack_pop(&co).await;
    Ok(generators::request_deep_force(&co, value).await)
}

/// Specification for how to handle top-level values returned by evaluation
#[derive(Debug, Clone, Copy, Default)]
pub enum EvalMode {
    /// The default. Values are returned from evaluations as-is, without any extra forcing or
    /// special handling.
    #[default]
    Lazy,

    /// Strictly and deeply evaluate top-level values returned by evaluation.
    Strict,
}

pub fn run_lambda<IO>(
    nix_search_path: NixSearchPath,
    io_handle: IO,
    observer: Option<&mut dyn RuntimeObserver>,
    source: SourceCode,
    globals: Rc<GlobalsMap>,
    lambda: Rc<Lambda>,
    mode: EvalMode,
) -> EvalResult<RuntimeResult>
where
    IO: AsRef<dyn EvalIO> + 'static,
{
    // Retain the top-level span of the expression in this lambda, as
    // synthetic "calls" in deep_force will otherwise not have a span
    // to fall back to.
    //
    // We exploit the fact that the compiler emits a final instruction
    // with the span of the entire file for top-level expressions.
    let root_span = lambda.chunk.get_span(CodeIdx(lambda.chunk.code.len() - 1));

    let mut vm = VM::new(
        nix_search_path,
        io_handle,
        OptionalRuntimeObserver(observer),
        source,
        globals,
        root_span,
    );

    // When evaluating strictly, synthesise a frame that will instruct
    // the VM to deep-force the final value before returning it.
    match mode {
        EvalMode::Lazy => {}
        EvalMode::Strict => vm.enqueue_generator("final_deep_force", root_span, final_deep_force),
    }

    vm.frames.push(Frame::BytecodeFrame {
        span: root_span,
        bytecode_frame: BytecodeFrame {
            lambda,
            upvalues: Upvalues::empty_rc(),
            ip: CodeIdx(0),
            stack_offset: 0,
            with_stack_base: 0,
        },
    });

    vm.execute()
}
