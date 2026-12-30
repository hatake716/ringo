//! This module implements the builtins exposed in the Nix language.
//!
//! See //snix/eval/docs/builtins.md for a some context on the
//! available builtins in Nix.

use bstr::{ByteSlice, ByteVec};
use builtin_macros::builtins;
use genawaiter::rc::Gen;
use regex::Regex;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cell::RefCell;
use std::cmp::{self, Ordering};
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use crate::vm::generators::{self, GenCo};
use crate::warnings::WarningKind;
use crate::{
    self as snix_eval,
    builtins::hash::hash_nix_string,
    errors::{CatchableErrorKind, ErrorKind},
    value::{CoercionKind, NixAttrs, NixList, NixString, Thunk, Value},
};
use crate::{arithmetic_op, try_cek};

use self::versions::{VersionPart, VersionPartsIter};

mod hash;
mod to_xml;
mod versions;

// technically #[cfg(test)], but right now we need it for tests in other crates…
pub use to_xml::value_to_xml;

#[cfg(feature = "impure")]
mod impure;

#[cfg(feature = "impure")]
pub use impure::impure_builtins;

// we set SNIX_CURRENT_SYSTEM in build.rs
pub const CURRENT_PLATFORM: &str = env!("SNIX_CURRENT_SYSTEM");

/// Coerce a Nix Value to a plain path, e.g. in order to access the
/// file it points to via either `builtins.toPath` or an impure
/// builtin. This coercion can _never_ be performed in a Nix program
/// without using builtins (i.e. the trick `path: /. + path` to
/// convert from a string to a path wouldn't hit this code).
///
/// This operation doesn't import a Nix path value into the store.
pub async fn coerce_value_to_path(
    co: &GenCo,
    v: Value,
) -> Result<Result<PathBuf, CatchableErrorKind>, ErrorKind> {
    let value = generators::request_force(co, v).await;
    if let Value::Path(p) = value {
        return Ok(Ok(*p));
    }

    let vs = try_cek!(
        generators::request_string_coerce(
            co,
            value,
            CoercionKind {
                strong: false,
                import_paths: false,
            },
        )
        .await
    );

    let path = vs.to_path()?.to_owned();
    if path.is_absolute() {
        Ok(Ok(crate::value::canon_path(path)))
    } else {
        Err(ErrorKind::NotAnAbsolutePath(path))
    }
}

#[derive(Debug, Default)]
struct BuiltinState {
    regex_cache: RefCell<FxHashMap<String, Regex>>,
}

impl BuiltinState {
    fn get_regex(&self, pattern: &str) -> Result<Regex, regex::Error> {
        let mut map = self.regex_cache.borrow_mut();
        Ok(match map.entry(pattern.to_string()) {
            Entry::Occupied(occupied) => occupied.get().clone(),
            Entry::Vacant(vacant) => {
                let re = Regex::new(pattern)?;
                vacant.insert(re).clone()
            }
        })
    }
}

#[builtins(state = "Rc<BuiltinState>")]
mod pure_builtins {
    use std::ffi::OsString;

    use bstr::{B, BString, ByteSlice};
    use itertools::Itertools;
    use os_str_bytes::OsStringBytes;
    use rustc_hash::{FxHashMap, FxHashSet};

    use crate::{
        AddContext, NixContext, NixContextElement, try_cek_to_value, value::PointerEquality,
    };

    use super::*;

    macro_rules! try_value {
        ($value:expr) => {{
            let val = $value;
            if val.is_catchable() {
                return Ok(val);
            }
            val
        }};
    }

    #[builtin("abort")]
    async fn builtin_abort(co: GenCo, message: Value) -> Result<Value, ErrorKind> {
        // TODO(sterni): coerces to string
        // Although `abort` does not make use of any context,
        // we must still accept contextful strings as parameters.
        // If `to_str` was used, this would err out with an unexpected type error.
        // Therefore, we explicitly accept contextful strings and ignore their contexts.
        Err(ErrorKind::Abort(message.to_contextful_str()?.to_string()))
    }

    #[builtin("add")]
    async fn builtin_add(co: GenCo, x: Value, y: Value) -> Result<Value, ErrorKind> {
        arithmetic_op!(&x, &y, +)
    }

    #[builtin("all")]
    async fn builtin_all(co: GenCo, pred: Value, list: Value) -> Result<Value, ErrorKind> {
        for value in list.to_list()?.into_iter() {
            let pred_result = try_value!(generators::request_call1_force(&co, pred.clone(), value).await);

            if !pred_result.as_bool()? {
                return Ok(Value::Bool(false));
            }
        }

        Ok(Value::Bool(true))
    }

    #[builtin("any")]
    async fn builtin_any(co: GenCo, pred: Value, list: Value) -> Result<Value, ErrorKind> {
        for value in list.to_list()?.into_iter() {
            let pred_result = try_value!(generators::request_call1_force(&co, pred.clone(), value).await);

            if pred_result.as_bool()? {
                return Ok(Value::Bool(true));
            }
        }

        Ok(Value::Bool(false))
    }

    #[builtin("attrNames")]
    async fn builtin_attr_names(co: GenCo, set: Value) -> Result<Value, ErrorKind> {
        let xs = set.to_attrs()?;
        let mut output = Vec::with_capacity(xs.len());

        for (key, _val) in xs.iter_sorted() {
            output.push(Value::from(key.clone()));
        }

        Ok(Value::List(NixList::construct(output.len(), output)))
    }

    #[builtin("attrValues")]
    async fn builtin_attr_values(co: GenCo, set: Value) -> Result<Value, ErrorKind> {
        let xs = set.to_attrs()?;
        let mut output = Vec::with_capacity(xs.len());

        for (_key, val) in xs.iter_sorted() {
            output.push(val.clone());
        }

        Ok(Value::List(NixList::construct(output.len(), output)))
    }

    #[builtin("baseNameOf")]
    async fn builtin_base_name_of(co: GenCo, s: Value) -> Result<Value, ErrorKind> {
        let span = generators::request_span(&co).await;
        let s = s
            .coerce_to_string(
                co,
                CoercionKind {
                    strong: false,
                    import_paths: false,
                },
                span,
            )
            .await?
            .to_contextful_str()?;

        let mut bs = (**s).to_owned();
        if let Some(last_slash) = bs.rfind_char('/') {
            bs = bs[(last_slash + 1)..].into();
        }
        Ok(NixString::new_inherit_context_from(&s, bs).into())
    }

    #[builtin("bitAnd")]
    async fn builtin_bit_and(co: GenCo, x: Value, y: Value) -> Result<Value, ErrorKind> {
        Ok(Value::Integer(x.as_int()? & y.as_int()?))
    }

    #[builtin("bitOr")]
    async fn builtin_bit_or(co: GenCo, x: Value, y: Value) -> Result<Value, ErrorKind> {
        Ok(Value::Integer(x.as_int()? | y.as_int()?))
    }

    #[builtin("bitXor")]
    async fn builtin_bit_xor(co: GenCo, x: Value, y: Value) -> Result<Value, ErrorKind> {
        Ok(Value::Integer(x.as_int()? ^ y.as_int()?))
    }

    #[builtin("catAttrs")]
    async fn builtin_cat_attrs(co: GenCo, key: Value, list: Value) -> Result<Value, ErrorKind> {
        let key = key.to_str()?;
        let list = list.to_list()?;
        let mut output = vec![];

        for item in list.into_iter() {
            let set = generators::request_force(&co, item).await.to_attrs()?;

            if let Some(value) = set.select(&key) {
                output.push(value.clone());
            }
        }

        Ok(Value::List(NixList::construct(output.len(), output)))
    }

    #[builtin("ceil")]
    async fn builtin_ceil(co: GenCo, number: Value) -> Result<Value, ErrorKind> {
        match number {
            Value::Integer(i) => Ok(Value::Integer(i)),
            Value::Float(f) => {
                let c = f.ceil();
                if !c.is_finite() || c < (i64::MIN as f64) || c >= (i64::MAX as f64) {
                    return Err(ErrorKind::SnixError(std::sync::Arc::new(
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!("float {f} is out of integer range for builtins.ceil"),
                        ),
                    )));
                }
                Ok(Value::Integer(c as i64))
            }
            other => Err(ErrorKind::TypeError {
                expected: "number",
                actual: other.type_of(),
            }),
        }
    }

    #[builtin("compareVersions")]
    async fn builtin_compare_versions(co: GenCo, x: Value, y: Value) -> Result<Value, ErrorKind> {
        let s1 = x.to_str()?;
        let s1 = VersionPartsIter::new_for_cmp((&s1).into());
        let s2 = y.to_str()?;
        let s2 = VersionPartsIter::new_for_cmp((&s2).into());

        match s1.cmp(s2) {
            std::cmp::Ordering::Less => Ok(Value::Integer(-1)),
            std::cmp::Ordering::Equal => Ok(Value::Integer(0)),
            std::cmp::Ordering::Greater => Ok(Value::Integer(1)),
        }
    }

    #[builtin("concatLists")]
    async fn builtin_concat_lists(co: GenCo, lists: Value) -> Result<Value, ErrorKind> {
        let mut out = Vec::new();

        for value in lists.to_list()? {
            let list = try_value!(generators::request_force(&co, value).await).to_list()?;
            out.extend(list);
        }

        Ok(Value::List(out.into()))
    }

    #[builtin("concatMap")]
    async fn builtin_concat_map(co: GenCo, f: Value, list: Value) -> Result<Value, ErrorKind> {
        let list = list.to_list()?;
        let mut res = Vec::new();
        for val in list {
            let out = try_value!(generators::request_call1_force(&co, f.clone(), val).await);
            res.extend(out.to_list()?);
        }
        Ok(Value::List(res.into()))
    }

    #[builtin("concatStringsSep")]
    async fn builtin_concat_strings_sep(
        co: GenCo,
        separator: Value,
        list: Value,
    ) -> Result<Value, ErrorKind> {
        let mut separator = separator.to_contextful_str()?;

        let mut context: Option<Arc<NixContext>> = separator.take_context_arc();
        let list = list.to_list()?;
        let mut res = BString::default();
        for (i, val) in list.into_iter().enumerate() {
            if i != 0 {
                res.push_str(&separator);
            }
            let mut s = try_cek_to_value!(
                generators::request_string_coerce(
                    &co,
                    val,
                    CoercionKind {
                        strong: false,
                        import_paths: true,
                    },
                )
                .await
            );
            res.push_str(&s);
            NixString::extend_context_arc(&mut context, s.take_context_arc());
        }
        // FIXME: pass immediately the string res.
        Ok(NixString::new_context_from_arc(context, res).into())
    }

    #[builtin("deepSeq")]
    async fn builtin_deep_seq(
        co: GenCo,
        x: Value,
        #[lazy] y: Value,
    ) -> Result<Value, ErrorKind> {
        let x = generators::request_deep_force(&co, x).await;
        if x.is_catchable() {
            return Ok(x);
        }
        Ok(generators::request_force(&co, y).await)
    }

    #[builtin("div")]
    async fn builtin_div(co: GenCo, x: Value, y: Value) -> Result<Value, ErrorKind> {
        arithmetic_op!(&x, &y, /)
    }

    #[builtin("dirOf")]
    async fn builtin_dir_of(co: GenCo, s: Value) -> Result<Value, ErrorKind> {
        let is_path = s.is_path();
        let span = generators::request_span(&co).await;
        let str = s
            .coerce_to_string(
                co,
                CoercionKind {
                    strong: false,
                    import_paths: false,
                },
                span,
            )
            .await?
            .to_contextful_str()?;
        let result = str
            .rfind_char('/')
            .map(|last_slash| {
                let x = &str[..last_slash];
                if x.is_empty() { B("/") } else { x }
            })
            .unwrap_or(b".");
        if is_path {
            Ok(Value::Path(Box::new(PathBuf::from(
                OsString::assert_from_raw_vec(result.to_owned()),
            ))))
        } else {
            Ok(Value::from(NixString::new_inherit_context_from(
                &str, result,
            )))
        }
    }

    #[builtin("elem")]
    async fn builtin_elem(co: GenCo, x: Value, xs: Value) -> Result<Value, ErrorKind> {
        for val in xs.to_list()? {
            match try_cek_to_value!(
                generators::check_equality(&co, x.clone(), val, PointerEquality::AllowAll).await?
            ) {
                true => return Ok(true.into()),
                false => continue,
            }
        }
        Ok(false.into())
    }

    #[builtin("elemAt")]
    async fn builtin_elem_at(co: GenCo, xs: Value, i: Value) -> Result<Value, ErrorKind> {
        let xs = xs.to_list()?;
        let i = i.as_int()?;
        if i < 0 {
            Err(ErrorKind::IndexOutOfBounds { index: i })
        } else {
            match xs.get(i as usize) {
                Some(x) => Ok(x.clone()),
                None => Err(ErrorKind::IndexOutOfBounds { index: i }),
            }
        }
    }

    #[builtin("filter")]
    async fn builtin_filter(co: GenCo, pred: Value, list: Value) -> Result<Value, ErrorKind> {
        let list: NixList = list.to_list()?;
        let mut out = Vec::new();

        for value in list {
            let verdict =
                try_value!(generators::request_call1_force(&co, pred.clone(), value.clone()).await);
            if verdict.as_bool()? {
                out.push(value);
            }
        }

        Ok(Value::List(out.into()))
    }

    #[builtin("floor")]
    async fn builtin_floor(co: GenCo, number: Value) -> Result<Value, ErrorKind> {
        match number {
            Value::Integer(i) => Ok(Value::Integer(i)),
            Value::Float(f) => {
                let c = f.floor();
                if !c.is_finite() || c < (i64::MIN as f64) || c >= (i64::MAX as f64) {
                    return Err(ErrorKind::SnixError(std::sync::Arc::new(
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!("float {f} is out of integer range for builtins.floor"),
                        ),
                    )));
                }
                Ok(Value::Integer(c as i64))
            }
            other => Err(ErrorKind::TypeError {
                expected: "number",
                actual: other.type_of(),
            }),
        }
    }

    #[builtin("foldl'")]
    async fn builtin_foldl(
        co: GenCo,
        op: Value,
        #[lazy] nul: Value,
        list: Value,
    ) -> Result<Value, ErrorKind> {
        let list = list.to_list()?;
        if list.is_empty() {
            return Ok(nul);
        }
        let op = try_value!(generators::request_force(&co, op).await);
        Ok(generators::request_foldl_strict(&co, op, nul, list).await)
    }

    #[builtin("functionArgs")]
    async fn builtin_function_args(co: GenCo, f: Value) -> Result<Value, ErrorKind> {
        if matches!(f, Value::Builtin(_)) {
            return Ok(Value::attrs(NixAttrs::empty()));
        }

        let lambda = &f.as_closure()?.lambda();
        let formals = if let Some(formals) = &lambda.formals {
            formals
        } else {
            return Ok(Value::attrs(NixAttrs::empty()));
        };
        Ok(Value::attrs(NixAttrs::from_iter(
            formals.arguments.iter().map(|(k, v)| (k.clone(), (*v))),
        )))
    }

    #[builtin("fromJSON")]
    async fn builtin_from_json(co: GenCo, json: Value) -> Result<Value, ErrorKind> {
        let json_str = json.to_str()?;
        serde_json::from_slice(&json_str).map_err(|err| err.into())
    }

    #[builtin("toJSON")]
    async fn builtin_to_json(co: GenCo, val: Value) -> Result<Value, ErrorKind> {
        match val.into_contextful_json_string(&co).await {
            Err(ErrorKind::CatchableError(catchable)) => Ok(Value::Catchable(Box::new(catchable))),
            Err(err) => Err(err),
            Ok((json_str, context)) => Ok(Value::String(NixString::new_context_from(
                context, json_str,
            ))),
        }
    }

    #[builtin("fromTOML")]
    async fn builtin_from_toml(co: GenCo, toml: Value) -> Result<Value, ErrorKind> {
        fn toml_to_nix(val: toml::Value) -> Value {
            match val {
                toml::Value::String(s) => Value::from(s),
                toml::Value::Integer(i) => Value::Integer(i),
                toml::Value::Float(f) => Value::Float(f),
                toml::Value::Boolean(b) => Value::Bool(b),
                toml::Value::Datetime(dt) => Value::attrs(NixAttrs::from_iter([
                    ("_type", Value::from("timestamp")),
                    ("value", Value::from(dt.to_string())),
                ])),
                toml::Value::Array(arr) => {
                    Value::List(NixList::from(arr.into_iter().map(toml_to_nix).collect::<Vec<_>>()))
                }
                toml::Value::Table(table) => Value::attrs(NixAttrs::from_iter(
                    table.into_iter().map(|(k, v)| (k, toml_to_nix(v))),
                )),
            }
        }

        let toml_str = toml.to_str()?;
        let parsed: toml::Value = toml::from_str(toml_str.to_str()?)?;
        Ok(toml_to_nix(parsed))
    }

    #[builtin("genericClosure")]
    async fn builtin_generic_closure(co: GenCo, input: Value) -> Result<Value, ErrorKind> {
        let attrs = input.to_attrs()?;

        // The work set is maintained as a VecDeque because new items
        // are popped from the front.
        let mut work_set: VecDeque<Value> =
            generators::request_force(&co, attrs.select_required("startSet")?.clone())
                .await
                .to_list()?
                .into_iter()
                .collect();

        let operator = attrs.select_required("operator")?;

        let mut res = Vec::new();
        let mut done_keys = GenericClosureKeys::default();

        while let Some(val) = work_set.pop_front() {
            let val = generators::request_force(&co, val).await;
            let attrs = val.to_attrs()?;
            let key = attrs.select_required("key")?;

            let value_missing =
                try_cek_to_value!(done_keys.insert(&co, key.clone()).await?);

            if !value_missing {
                continue;
            }

            res.push(val.clone());

            let op_result =
                generators::request_call1_force(&co, operator.clone(), val).await;

            work_set.extend(op_result.to_list()?);
        }

        Ok(Value::List(NixList::from(res)))
    }

    #[builtin("genList")]
    async fn builtin_gen_list(
        co: GenCo,
        // Nix 2.3 doesn't propagate failures here
        #[lazy] generator: Value,
        length: Value,
    ) -> Result<Value, ErrorKind> {
        let len = length.as_int()?;
        let mut out = Vec::with_capacity(
            len.try_into()
                .map_err(|_| ErrorKind::Abort(format!("can not create list of size {len}")))?,
        );

        // the best span we can get…
        let span = generators::request_span(&co).await;

        for i in 0..len {
            let val = Value::Thunk(Thunk::new_suspended_call(generator.clone(), i.into(), span));
            out.push(val);
        }

        Ok(Value::List(out.into()))
    }

    #[builtin("getAttr")]
    async fn builtin_get_attr(co: GenCo, key: Value, set: Value) -> Result<Value, ErrorKind> {
        let k = key.to_str()?;
        let xs = set.to_attrs()?;

        match xs.select(&k) {
            Some(x) => Ok(x.clone()),
            None => Err(ErrorKind::AttributeNotFound {
                name: k.to_string(),
            }),
        }
    }

    #[builtin("groupBy")]
    async fn builtin_group_by(co: GenCo, f: Value, list: Value) -> Result<Value, ErrorKind> {
        let mut res: BTreeMap<NixString, Vec<Value>> = BTreeMap::new();
        for val in list.to_list()? {
            let key = try_value!(
                generators::request_force(
                    &co,
                    generators::request_call_with(&co, f.clone(), [val.clone()]).await,
                )
                .await
            )
            .to_str()?;

            res.entry(key).or_default().push(val);
        }
        Ok(Value::attrs(NixAttrs::from_iter(
            res.into_iter()
                .map(|(k, v)| (k, Value::List(NixList::from(v)))),
        )))
    }

    #[builtin("hasAttr")]
    async fn builtin_has_attr(co: GenCo, key: Value, set: Value) -> Result<Value, ErrorKind> {
        let k = key.to_str()?;
        let xs = set.to_attrs()?;

        Ok(Value::Bool(xs.contains(&k)))
    }

    #[builtin("hasContext")]
    #[allow(non_snake_case)]
    async fn builtin_hasContext(co: GenCo, e: Value) -> Result<Value, ErrorKind> {
        if e.is_catchable() {
            return Ok(e);
        }

        let v = e.to_contextful_str()?;
        Ok(Value::Bool(v.has_context()))
    }

    #[builtin("getContext")]
    #[allow(non_snake_case)]
    async fn builtin_getContext(co: GenCo, e: Value) -> Result<Value, ErrorKind> {
        if e.is_catchable() {
            return Ok(e);
        }

        let s = e.to_contextful_str()?;

        let groups = s
            .iter_context()
            .flat_map(|context| context.iter())
            // Do not think `group_by` works here.
            // `group_by` works on consecutive elements of the iterator.
            // Due to how `HashSet` works (ordering is not guaranteed),
            // this can become a source of non-determinism if you `group_by` naively.
            // I know I did.
            .into_grouping_map_by(|ctx_element| match ctx_element {
                NixContextElement::Plain(spath) => spath,
                NixContextElement::Single { derivation, .. } => derivation,
                NixContextElement::Derivation(drv_path) => drv_path,
            })
            .collect::<Vec<_>>();

        let elements = groups
            .into_iter()
            .map(|(key, group)| {
                let mut outputs: Vec<NixString> = Vec::new();
                let mut is_path = false;
                let mut all_outputs = false;

                for ctx_element in group {
                    match ctx_element {
                        NixContextElement::Plain(spath) => {
                            debug_assert!(spath == key, "Unexpected group containing mixed keys, expected: {key:?}, encountered {spath:?}");
                            is_path = true;
                        }

                        NixContextElement::Single { name, derivation } => {
                            debug_assert!(derivation == key, "Unexpected group containing mixed keys, expected: {key:?}, encountered {derivation:?}");
                            outputs.push(name.clone().into());
                        }

                        NixContextElement::Derivation(drv_path) => {
                            debug_assert!(drv_path == key, "Unexpected group containing mixed keys, expected: {key:?}, encountered {drv_path:?}");
                            all_outputs = true;
                        }
                    }
                }

                // FIXME(raitobezarius): is there a better way to construct an attribute set
                // conditionally?
                let mut vec_attrs: Vec<(&str, Value)> = Vec::new();

                if is_path {
                    vec_attrs.push(("path", true.into()));
                }

                if all_outputs {
                    vec_attrs.push(("allOutputs", true.into()));
                }

                if !outputs.is_empty() {
                    outputs.sort();
                    vec_attrs.push(("outputs", Value::List(outputs
                                .into_iter()
                                .map(|s| s.into())
                                .collect::<Vec<Value>>()
                                .into()
                    )));
                }

                (key.clone(), Value::attrs(NixAttrs::from_iter(vec_attrs)))
            });

        Ok(Value::attrs(NixAttrs::from_iter(elements)))
    }

    #[builtin("appendContext")]
    #[allow(non_snake_case)]
    async fn builtin_appendContext(
        co: GenCo,
        origin: Value,
        added_context: Value,
    ) -> Result<Value, ErrorKind> {
        // `appendContext` is a "grow" context function.
        // It cannot remove a context element, neither replace a piece of its contents.
        //
        // Growing context is always a safe operation, there's no loss of dependency tracking
        // information.
        //
        // This is why this operation is not prefixed by `unsafe` and is deemed *safe*.
        // Nonetheless, it is possible to craft nonsensical context elements referring
        // to inexistent derivations, output paths or output names.
        //
        // In Nix, those nonsensical context elements are partially mitigated by checking
        // that various parameters are indeed syntatically valid store paths in the context, i.e.
        // starting with the same prefix as `builtins.storeDir`, or ending with `.drv`.
        // In addition, if writing to the store is possible (evaluator not in read-only mode), Nix
        // will realize some paths and ensures they are present in the store.
        //
        // In this implementation, we do none of that, no syntax checks, no realization.
        // The next `TODO` are the checks that Nix implements.
        let mut ctx_elements: FxHashSet<NixContextElement> = FxHashSet::default();
        let span = generators::request_span(&co).await;
        let origin = origin
            .coerce_to_string(
                co,
                CoercionKind {
                    strong: true,
                    import_paths: true,
                },
                span,
            )
            .await?;
        let mut origin = origin.to_contextful_str()?;

        let added_context = added_context.to_attrs()?;
        for (context_key, context_element) in added_context.into_iter() {
            let key_str = context_key.to_str()?;
            // Invariant checks:
            // - TODO: context_key must be a syntactically valid store path.
            // - Perform a deep force `context_element`.
            let context_element = context_element.to_attrs()?;
            if let Some(path) = context_element.select("path")
                && path.as_bool()?
            {
                ctx_elements.insert(NixContextElement::Plain(key_str.to_string()));
            }
            if let Some(all_outputs) = context_element.select("allOutputs")
                && all_outputs.as_bool()?
            {
                // TODO: check if `context_key` is a derivation path.
                // This may require realization.
                ctx_elements.insert(NixContextElement::Derivation(key_str.to_string()));
            }
            if let Some(some_outputs) = context_element.select("outputs") {
                let some_outputs = some_outputs.to_list()?;
                // TODO: check if `context_key` is a derivation path.
                // This may require realization.
                for output in some_outputs.into_iter() {
                    let output = output.to_str()?;
                    ctx_elements.insert(NixContextElement::Single {
                        derivation: key_str.to_string(),
                        name: output.to_string(),
                    });
                }
            }
        }

        if !ctx_elements.is_empty() {
            let mut new_ctx = origin
                .context()
                .cloned()
                .unwrap_or_else(NixContext::new);
            new_ctx.extend(ctx_elements);
            origin = NixString::new_context_from(new_ctx, origin.as_bytes());
        }

        Ok(origin.into())
    }

    #[builtin("hashString")]
    async fn builtin_hash_string(co: GenCo, algo: Value, s: Value) -> Result<Value, ErrorKind> {
        let s = s.to_contextful_str()?;
        hash_nix_string(algo.to_str()?, std::io::Cursor::new(s.as_bytes())).map(Value::from)
    }

    #[builtin("head")]
    async fn builtin_head(co: GenCo, list: Value) -> Result<Value, ErrorKind> {
        if list.is_catchable() {
            return Ok(list);
        }

        match list.to_list()?.get(0) {
            Some(x) => Ok(x.clone()),
            None => Err(ErrorKind::IndexOutOfBounds { index: 0 }),
        }
    }

    #[builtin("intersectAttrs")]
    async fn builtin_intersect_attrs(co: GenCo, x: Value, y: Value) -> Result<Value, ErrorKind> {
        if x.is_catchable() {
            return Ok(x);
        }
        if y.is_catchable() {
            return Ok(y);
        }
        let left_set = x.to_attrs()?;
        let right_set = y.to_attrs()?;

        if left_set.is_empty() || right_set.is_empty() {
            return Ok(Value::attrs(NixAttrs::empty()));
        }

        Ok(Value::attrs(left_set.intersect(&right_set)))
    }

    #[builtin("isAttrs")]
    async fn builtin_is_attrs(co: GenCo, value: Value) -> Result<Value, ErrorKind> {
        // TODO(edef): make this beautiful
        if value.is_catchable() {
            return Ok(value);
        }

        Ok(Value::Bool(matches!(value, Value::Attrs(_))))
    }

    #[builtin("isBool")]
    async fn builtin_is_bool(co: GenCo, value: Value) -> Result<Value, ErrorKind> {
        if value.is_catchable() {
            return Ok(value);
        }

        Ok(Value::Bool(matches!(value, Value::Bool(_))))
    }

    #[builtin("isFloat")]
    async fn builtin_is_float(co: GenCo, value: Value) -> Result<Value, ErrorKind> {
        if value.is_catchable() {
            return Ok(value);
        }

        Ok(Value::Bool(matches!(value, Value::Float(_))))
    }

    #[builtin("isFunction")]
    async fn builtin_is_function(co: GenCo, value: Value) -> Result<Value, ErrorKind> {
        if value.is_catchable() {
            return Ok(value);
        }

        Ok(Value::Bool(matches!(
            value,
            Value::Closure(_) | Value::Builtin(_)
        )))
    }

    #[builtin("isInt")]
    async fn builtin_is_int(co: GenCo, value: Value) -> Result<Value, ErrorKind> {
        if value.is_catchable() {
            return Ok(value);
        }

        Ok(Value::Bool(matches!(value, Value::Integer(_))))
    }

    #[builtin("isList")]
    async fn builtin_is_list(co: GenCo, value: Value) -> Result<Value, ErrorKind> {
        if value.is_catchable() {
            return Ok(value);
        }

        Ok(Value::Bool(matches!(value, Value::List(_))))
    }

    #[builtin("isNull")]
    async fn builtin_is_null(co: GenCo, value: Value) -> Result<Value, ErrorKind> {
        if value.is_catchable() {
            return Ok(value);
        }

        Ok(Value::Bool(matches!(value, Value::Null)))
    }

    #[builtin("isPath")]
    async fn builtin_is_path(co: GenCo, value: Value) -> Result<Value, ErrorKind> {
        if value.is_catchable() {
            return Ok(value);
        }

        Ok(Value::Bool(matches!(value, Value::Path(_))))
    }

    #[builtin("isString")]
    async fn builtin_is_string(co: GenCo, value: Value) -> Result<Value, ErrorKind> {
        if value.is_catchable() {
            return Ok(value);
        }

        Ok(Value::Bool(matches!(value, Value::String(_))))
    }

    #[builtin("length")]
    async fn builtin_length(co: GenCo, list: Value) -> Result<Value, ErrorKind> {
        if list.is_catchable() {
            return Ok(list);
        }
        Ok(Value::Integer(list.to_list()?.len() as i64))
    }

    #[builtin("lessThan")]
    async fn builtin_less_than(co: GenCo, x: Value, y: Value) -> Result<Value, ErrorKind> {
        let span = generators::request_span(&co).await;
        match try_cek_to_value!(x.nix_cmp_ordering(y, co, span).await?) {
            Ordering::Less => Ok(Value::Bool(true)),
            _ => Ok(Value::Bool(false)),
        }
    }

    #[builtin("listToAttrs")]
    async fn builtin_list_to_attrs(co: GenCo, list: Value) -> Result<Value, ErrorKind> {
        let list = list.to_list()?;
        if list.is_empty() {
            return Ok(Value::attrs(NixAttrs::empty()));
        }
        if list.len() <= 16 {
            let mut entries: Vec<(NixString, Value)> = Vec::with_capacity(list.len());
            for val in list {
                let attrs = try_value!(generators::request_force(&co, val).await).to_attrs()?;
                let name = try_value!(
                    generators::request_force(&co, attrs.select_required("name")?.clone()).await
                )
                .to_str()?;
                let value = attrs.select_required("value")?.clone();
                if !entries.iter().any(|(k, _)| k == &name) {
                    entries.push((name, value));
                }
            }
            entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
            return Ok(Value::attrs(NixAttrs::from_sorted_parts(entries, None)));
        }
        let mut map =
            FxHashMap::with_capacity_and_hasher(list.len(), rustc_hash::FxBuildHasher);
        for val in list {
            let attrs = try_value!(generators::request_force(&co, val).await).to_attrs()?;
            let name = try_value!(
                generators::request_force(&co, attrs.select_required("name")?.clone()).await
            )
            .to_str()?;
            let value = attrs.select_required("value")?.clone();
            // Map entries earlier in the list take precedence over entries later in the list
            map.entry(name).or_insert(value);
        }
        Ok(Value::attrs(NixAttrs::from(map)))
    }

    #[builtin("map")]
    async fn builtin_map(co: GenCo, #[lazy] f: Value, list_val: Value) -> Result<Value, ErrorKind> {
        let list = list_val.to_list()?;
        let mut out = Vec::with_capacity(list.len());

        // the best span we can get…
        let span = generators::request_span(&co).await;

        for val in list {
            let result = Value::Thunk(Thunk::new_suspended_call(f.clone(), val, span));
            out.push(result)
        }

        Ok(Value::List(out.into()))
    }

    #[builtin("mapAttrs")]
    async fn builtin_map_attrs(
        co: GenCo,
        #[lazy] f: Value,
        attrs: Value,
    ) -> Result<Value, ErrorKind> {
        let attrs = attrs.to_attrs()?;
        if attrs.is_empty() {
            return Ok(Value::attrs(NixAttrs::empty()));
        }

        // the best span we can get…
        let span = generators::request_span(&co).await;

        let out = attrs.map_values(|key, value| {
            Value::Thunk(Thunk::new_suspended_call2(
                f.clone(),
                key.clone().into(),
                value.clone(),
                span,
            ))
        });

        Ok(Value::attrs(out))
    }

    #[builtin("match")]
    async fn builtin_match(
        state: Rc<BuiltinState>,
        co: GenCo,
        regex: Value,
        str: Value,
    ) -> Result<Value, ErrorKind> {
        let s = str;
        if s.is_catchable() {
            return Ok(s);
        }
        let s = s.to_contextful_str()?;
        let re = regex;
        if re.is_catchable() {
            return Ok(re);
        }
        let re = re.to_str()?;
        let re = re.to_str()?;
        let re = state
            .get_regex(&format!("^{re}$"))
            .map_err(|_| ErrorKind::InvalidRegex(re.to_string()))?;

        match re.captures(s.to_str()?) {
            Some(caps) => Ok(Value::List(
                caps.iter()
                    .skip(1)
                    .map(|grp| {
                        // Surprisingly, Nix does not propagate
                        // the original context here.
                        // Though, it accepts contextful strings as an argument.
                        // An example of such behaviors in nixpkgs
                        // can be observed in make-initrd.nix when it comes
                        // to compressors which are matched over their full command
                        // and then a compressor name will be extracted from that.
                        grp.map(|g| Value::from(g.as_str())).unwrap_or(Value::Null)
                    })
                    .collect::<Vec<Value>>()
                    .into(),
            )),
            None => Ok(Value::Null),
        }
    }

    #[builtin("mul")]
    async fn builtin_mul(co: GenCo, x: Value, y: Value) -> Result<Value, ErrorKind> {
        arithmetic_op!(&x, &y, *)
    }

    #[builtin("parseDrvName")]
    async fn builtin_parse_drv_name(co: GenCo, s: Value) -> Result<Value, ErrorKind> {
        if s.is_catchable() {
            return Ok(s);
        }

        // This replicates cppnix's (mis?)handling of codepoints
        // above U+007f following 0x2d ('-')
        let s = s.to_str()?;
        let slice: &[u8] = s.as_ref();
        let (name, dash_and_version) = slice.split_at(
            slice
                .windows(2)
                .enumerate()
                .find_map(|x| match x {
                    (idx, [b'-', c1]) if !c1.is_ascii_alphabetic() => Some(idx),
                    _ => None,
                })
                .unwrap_or(slice.len()),
        );
        let version = dash_and_version
            .split_first()
            .map(|x| core::str::from_utf8(x.1))
            .unwrap_or(Ok(""))?;
        Ok(Value::attrs(NixAttrs::from_iter([
            ("name", core::str::from_utf8(name)?),
            ("version", version),
        ])))
    }

    #[builtin("partition")]
    async fn builtin_partition(co: GenCo, pred: Value, list: Value) -> Result<Value, ErrorKind> {
        let mut right: Vec<Value> = Default::default();
        let mut wrong: Vec<Value> = Default::default();

        let list: NixList = list.to_list()?;
        for elem in list {
            let result = generators::request_call_with(&co, pred.clone(), [elem.clone()]).await;

            if try_value!(generators::request_force(&co, result).await).as_bool()? {
                right.push(elem);
            } else {
                wrong.push(elem);
            };
        }

        let res = [
            ("right", Value::List(NixList::from(right))),
            ("wrong", Value::List(NixList::from(wrong))),
        ];

        Ok(Value::attrs(NixAttrs::from_iter(res)))
    }

    #[builtin("removeAttrs")]
    async fn builtin_remove_attrs(
        co: GenCo,
        attrs: Value,
        keys: Value,
    ) -> Result<Value, ErrorKind> {
        let attrs = attrs.to_attrs()?;

        let mut set = FxHashSet::default();
        for key in keys.to_list()? {
            let v = try_value!(generators::request_force(&co, key).await);
            set.insert(v.to_str()?);
        }
        Ok(Value::attrs(attrs.remove_attrs(&set)))
    }

    #[builtin("replaceStrings")]
    async fn builtin_replace_strings(
        co: GenCo,
        from: Value,
        to: Value,
        s: Value,
    ) -> Result<Value, ErrorKind> {
        let from_list = from.to_list()?;
        let to_list = to.to_list()?;

        if from_list.len() != to_list.len() {
            return Err(ErrorKind::SnixError(std::sync::Arc::new(
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "'from' and 'to' arguments to 'replaceStrings' have different lengths ({} vs {})",
                        from_list.len(),
                        to_list.len()
                    ),
                ),
            )));
        }

        let mut from_strs = Vec::with_capacity(from_list.len());
        for val in &from_list {
            let forced = try_value!(generators::request_force(&co, val.clone()).await);
            from_strs.push(forced.to_contextful_str()?);
        }

        // Replacement strings in `to` are forced lazily on first match, matching C++ Nix.
        let mut to_cache: Vec<Option<NixString>> = vec![None; to_list.len()];

        let mut string = s.to_contextful_str()?;
        let mut context: Option<Arc<NixContext>> = string.take_context_arc();

        if from_strs.is_empty() {
            return Ok(Value::from(NixString::new_context_from_arc(
                context,
                string.as_bytes(),
            )));
        }

        // Fast path: when no pattern is empty, Aho-Corasick LeftmostFirst matches Nix semantics
        // (leftmost start position, earliest pattern in `from` on ties) in O(|S| + sum|from_i|).
        if !from_strs.iter().any(|p| p.is_empty()) {
            let ac = aho_corasick::AhoCorasick::builder()
                .match_kind(aho_corasick::MatchKind::LeftmostFirst)
                .build(from_strs.iter().map(|p| p.as_bytes()))
                .map_err(|e| ErrorKind::SnixError(std::sync::Arc::new(e)))?;

            let hay = string.as_bytes();
            let mut res = BString::default();
            let mut last_end = 0usize;
            for mat in ac.find_iter(hay) {
                res.push_str(&hay[last_end..mat.start()]);
                let idx = mat.pattern().as_usize();
                if to_cache[idx].is_none() {
                    let forced =
                        try_value!(generators::request_force(&co, to_list[idx].clone()).await);
                    let mut to_s = forced.to_contextful_str()?;
                    NixString::extend_context_arc(&mut context, to_s.take_context_arc());
                    to_cache[idx] = Some(to_s);
                }
                res.push_str(to_cache[idx].as_ref().unwrap());
                last_end = mat.end();
            }
            if last_end == 0 {
                return Ok(Value::from(NixString::new_context_from_arc(context, hay)));
            }
            res.push_str(&hay[last_end..]);
            return Ok(Value::from(NixString::new_context_from_arc(context, res)));
        }

        let mut res = BString::default();

        let mut i: usize = 0;
        let mut empty_string_replace = false;

        'outer: while i < string.len() {
            for (idx, from_s) in from_strs.iter().enumerate() {
                if i + from_s.len() > string.len() {
                    continue;
                }

                // We already applied a from->to with an empty from
                // transformation. Let's skip it so that we don't loop infinitely.
                if empty_string_replace && from_s.is_empty() {
                    continue;
                }

                // If we match the `from` string, lazily force `to[idx]` and replace.
                if string[i..i + from_s.len()] == **from_s {
                    if to_cache[idx].is_none() {
                        let forced =
                            try_value!(generators::request_force(&co, to_list[idx].clone()).await);
                        let mut to_s = forced.to_contextful_str()?;
                        NixString::extend_context_arc(&mut context, to_s.take_context_arc());
                        to_cache[idx] = Some(to_s);
                    }
                    let to_s = to_cache[idx].as_ref().unwrap();
                    res.push_str(to_s);
                    i += from_s.len();

                    // Remember if we applied the empty from->to
                    empty_string_replace = from_s.is_empty();

                    continue 'outer;
                }
            }

            // If we don't match any `from`, we simply add a byte
            res.push_str(&string[i..i + 1]);
            i += 1;

            // Since we didn't apply any transformation,
            // we reset the empty string replacement
            empty_string_replace = false;
        }

        // Special case when the string is empty or at the string's end
        // and one of the from is also empty
        for (idx, from_s) in from_strs.iter().enumerate() {
            if from_s.is_empty() {
                if to_cache[idx].is_none() {
                    let forced =
                        try_value!(generators::request_force(&co, to_list[idx].clone()).await);
                    let mut to_s = forced.to_contextful_str()?;
                    NixString::extend_context_arc(&mut context, to_s.take_context_arc());
                    to_cache[idx] = Some(to_s);
                }
                let to_s = to_cache[idx].as_ref().unwrap();
                res.push_str(to_s);
                break;
            }
        }

        Ok(Value::from(NixString::new_context_from_arc(context, res)))
    }

    #[builtin("seq")]
    async fn builtin_seq(
        co: GenCo,
        _x: Value,
        #[lazy] y: Value,
    ) -> Result<Value, ErrorKind> {
        // `_x` is already forced by the builtin macro wrapper before `y` is forced here.
        Ok(generators::request_force(&co, y).await)
    }

    #[builtin("split")]
    async fn builtin_split(
        state: Rc<BuiltinState>,
        co: GenCo,
        regex: Value,
        str: Value,
    ) -> Result<Value, ErrorKind> {
        if str.is_catchable() {
            return Ok(str);
        }

        if regex.is_catchable() {
            return Ok(regex);
        }

        let s = str.to_contextful_str()?;
        let text = s.to_str()?;
        let re = regex.to_str()?;
        let re = re.to_str()?;
        let re = state
            .get_regex(re)
            .map_err(|_| ErrorKind::InvalidRegex(re.to_string()))?;
        let mut capture_locations = re.capture_locations();
        let num_captures = capture_locations.len();
        let mut ret = Vec::new();
        let mut pos = 0;

        while let Some(thematch) = re.captures_read_at(&mut capture_locations, text, pos) {
            // push the unmatched characters preceding the match
            ret.push(Value::from(NixString::new_inherit_context_from(
                &s,
                &text[pos..thematch.start()],
            )));

            // Push a list with one element for each capture
            // group in the regex, containing the characters
            // matched by that capture group, or null if no match.
            // We skip capture 0; it represents the whole match.
            let v: Vec<Value> = (1..num_captures)
                .map(|i| capture_locations.get(i))
                .map(|o| {
                    o.map(|(start, end)| {
                        // Here, a surprising thing happens: we silently discard the original
                        // context. This is as intended, Nix does the same.
                        Value::from(&text[start..end])
                    })
                    .unwrap_or(Value::Null)
                })
                .collect();
            ret.push(Value::List(NixList::from(v)));
            if pos == text.len() {
                break;
            }
            pos = thematch.end();
        }

        // push the unmatched characters following the last match
        // Here, a surprising thing happens: we silently discard the original
        // context. This is as intended, Nix does the same.
        ret.push(Value::from(&text[pos..]));

        Ok(Value::List(NixList::from(ret)))
    }

    #[builtin("sort")]
    async fn builtin_sort(co: GenCo, comparator: Value, list: Value) -> Result<Value, ErrorKind> {
        let list = list.to_list()?;
        let len = list.len();
        if len <= 1 {
            return Ok(Value::List(list));
        }
        let mut data = list.into_inner();

        // Bottom-up natural-run stable merge sort: detects both non-decreasing and strictly
        // descending runs (reversing strictly descending runs in-place preserves stability
        // because equal elements return `false` and end the descending run).
        let mut runs: Vec<usize> = Vec::with_capacity((len / 4).max(4));
        runs.push(0);
        let mut i = 1usize;
        while i < len {
            let run_start = i - 1;
            let right_less = try_value!(
                generators::request_call2_force(
                    &co,
                    comparator.clone(),
                    data[i].clone(),
                    data[i - 1].clone(),
                )
                .await
            )
            .as_bool()
            .context("evaluating comparator in `builtins.sort`")?;
            if right_less {
                i += 1;
                while i < len {
                    let dec = try_value!(
                        generators::request_call2_force(
                            &co,
                            comparator.clone(),
                            data[i].clone(),
                            data[i - 1].clone(),
                        )
                        .await
                    )
                    .as_bool()
                    .context("evaluating comparator in `builtins.sort`")?;
                    if !dec {
                        break;
                    }
                    i += 1;
                }
                data[run_start..i].reverse();
            } else {
                i += 1;
                while i < len {
                    let dec = try_value!(
                        generators::request_call2_force(
                            &co,
                            comparator.clone(),
                            data[i].clone(),
                            data[i - 1].clone(),
                        )
                        .await
                    )
                    .as_bool()
                    .context("evaluating comparator in `builtins.sort`")?;
                    if dec {
                        break;
                    }
                    i += 1;
                }
            }
            runs.push(i);
            i += 1;
        }
        if *runs.last().unwrap() != len {
            runs.push(len);
        }

        if runs.len() > 2 {
            let mut scratch: Vec<Value> = Vec::with_capacity(len);
            let mut next_runs: Vec<usize> = Vec::with_capacity(runs.len() / 2 + 2);
            while runs.len() > 2 {
                scratch.clear();
                next_runs.clear();
                next_runs.push(0);
                let num_runs = runs.len() - 1;
                let mut r = 0usize;
                while r + 1 < num_runs {
                    let lo = runs[r];
                    let mid = runs[r + 1];
                    let hi = runs[r + 2];
                    let mut li = lo;
                    let mut ri = mid;
                    while li < mid && ri < hi {
                        let right_less = try_value!(
                            generators::request_call2_force(
                                &co,
                                comparator.clone(),
                                data[ri].clone(),
                                data[li].clone(),
                            )
                            .await
                        )
                        .as_bool()
                        .context("evaluating comparator in `builtins.sort`")?;
                        if right_less {
                            scratch.push(data[ri].clone());
                            ri += 1;
                        } else {
                            scratch.push(data[li].clone());
                            li += 1;
                        }
                    }
                    if li < mid {
                        scratch.extend(data[li..mid].iter().cloned());
                    }
                    if ri < hi {
                        scratch.extend(data[ri..hi].iter().cloned());
                    }
                    next_runs.push(hi);
                    r += 2;
                }
                if r < num_runs {
                    let lo = runs[r];
                    let hi = runs[r + 1];
                    scratch.extend(data[lo..hi].iter().cloned());
                    next_runs.push(hi);
                }
                std::mem::swap(&mut data, &mut scratch);
                std::mem::swap(&mut runs, &mut next_runs);
            }
        }

        Ok(Value::List(data.into()))
    }

    #[builtin("splitVersion")]
    async fn builtin_split_version(co: GenCo, s: Value) -> Result<Value, ErrorKind> {
        if s.is_catchable() {
            return Ok(s);
        }
        let s = s.to_str()?;
        let s = VersionPartsIter::new((&s).into());

        let parts = s
            .map(|s| {
                Value::from(match s {
                    VersionPart::Number(n) => n,
                    VersionPart::Word(w) => w,
                })
            })
            .collect::<Vec<Value>>();
        Ok(Value::List(NixList::construct(parts.len(), parts)))
    }

    #[builtin("stringLength")]
    async fn builtin_string_length(co: GenCo, #[lazy] s: Value) -> Result<Value, ErrorKind> {
        // also forces the value
        let span = generators::request_span(&co).await;
        let s = s
            .coerce_to_string(
                co,
                CoercionKind {
                    strong: false,
                    import_paths: true,
                },
                span,
            )
            .await?;

        if s.is_catchable() {
            return Ok(s);
        }

        Ok(Value::Integer(s.to_contextful_str()?.len() as i64))
    }

    #[builtin("sub")]
    async fn builtin_sub(co: GenCo, x: Value, y: Value) -> Result<Value, ErrorKind> {
        arithmetic_op!(&x, &y, -)
    }

    #[builtin("substring")]
    async fn builtin_substring(
        co: GenCo,
        start: Value,
        len: Value,
        s: Value,
    ) -> Result<Value, ErrorKind> {
        let beg = start.as_int()?;
        let len = len.as_int()?;
        let span = generators::request_span(&co).await;
        let x = s
            .coerce_to_string(
                co,
                CoercionKind {
                    strong: false,
                    import_paths: true,
                },
                span,
            )
            .await?;
        if x.is_catchable() {
            return Ok(x);
        }
        let x = x.to_contextful_str()?;

        if beg < 0 {
            return Err(ErrorKind::IndexOutOfBounds { index: beg });
        }
        let beg = beg as usize;

        // Nix doesn't assert that the length argument is
        // non-negative when the starting index is GTE the
        // string's length.
        use bstr::BString;
        if beg >= x.len() {
            return Ok(Value::from(NixString::new_inherit_context_from(
                &x,
                BString::default(),
            )));
        }

        let end = if len < 0 {
            x.len()
        } else {
            cmp::min(beg + (len as usize), x.len())
        };

        Ok(Value::from(NixString::new_inherit_context_from(
            &x,
            &x[beg..end],
        )))
    }

    #[builtin("tail")]
    async fn builtin_tail(co: GenCo, list: Value) -> Result<Value, ErrorKind> {
        if list.is_catchable() {
            return Ok(list);
        }

        let xs = list.to_list()?;

        if xs.is_empty() {
            Err(ErrorKind::TailEmptyList)
        } else {
            let output = xs.into_iter().skip(1).collect::<Vec<_>>();
            Ok(Value::List(NixList::construct(output.len(), output)))
        }
    }

    #[builtin("throw")]
    async fn builtin_throw(co: GenCo, message: Value) -> Result<Value, ErrorKind> {
        // If it's already some error, let's propagate it immediately.
        if message.is_catchable() {
            return Ok(message);
        }

        // TODO(sterni): coerce to string
        // We do not care about the context here explicitly.
        Ok(Value::from(CatchableErrorKind::Throw(message.to_str()?)))
    }

    #[builtin("toString")]
    async fn builtin_to_string(co: GenCo, #[lazy] x: Value) -> Result<Value, ErrorKind> {
        // TODO(edef): please fix me w.r.t. to catchability.
        // coerce_to_string forces for us
        // FIXME: should `coerce_to_string` preserve context?
        // it does for now.
        let span = generators::request_span(&co).await;
        x.coerce_to_string(
            co,
            CoercionKind {
                strong: true,
                import_paths: false,
            },
            span,
        )
        .await
    }

    #[builtin("toXML")]
    async fn builtin_to_xml(co: GenCo, value: Value) -> Result<Value, ErrorKind> {
        let value = generators::request_deep_force(&co, value).await;
        if value.is_catchable() {
            return Ok(value);
        }

        let mut buf: Vec<u8> = vec![];
        let context = to_xml::value_to_xml(&mut buf, &value)?;

        Ok(NixString::new_context_from(context, buf).into())
    }

    #[builtin("trace")]
    async fn builtin_trace(
        co: GenCo,
        message: Value,
        #[lazy] value: Value,
    ) -> Result<Value, ErrorKind> {
        // TODO(grfn): `trace` should be pluggable and capturable, probably via a method on
        // the VM
        eprintln!("trace: {} :: {}", message, message.type_of());
        Ok(value)
    }

    #[builtin("toPath")]
    async fn builtin_to_path(co: GenCo, s: Value) -> Result<Value, ErrorKind> {
        if s.is_catchable() {
            return Ok(s);
        }

        let path = try_cek_to_value!(coerce_value_to_path(&co, s).await?);
        let path: Value = crate::value::canon_path(path).into();
        let span = generators::request_span(&co).await;
        path.coerce_to_string(
            co,
            CoercionKind {
                strong: false,
                import_paths: false,
            },
            span,
        )
        .await
    }

    #[builtin("tryEval")]
    async fn builtin_try_eval(co: GenCo, #[lazy] e: Value) -> Result<Value, ErrorKind> {
        let res = match generators::request_try_force(&co, e).await {
            Value::Catchable(_) => [("value", false.into()), ("success", false.into())],
            value => [("value", value), ("success", true.into())],
        };

        Ok(Value::attrs(NixAttrs::from_iter(res)))
    }

    #[builtin("typeOf")]
    async fn builtin_type_of(co: GenCo, x: Value) -> Result<Value, ErrorKind> {
        if x.is_catchable() {
            return Ok(x);
        }

        Ok(Value::from(x.type_of()))
    }

    #[builtin("zipAttrsWith")]
    async fn builtin_zip_attrs_with(
        co: GenCo,
        #[lazy] f: Value,
        list: Value,
    ) -> Result<Value, ErrorKind> {
        let mut merged: FxHashMap<NixString, Vec<Value>> = FxHashMap::default();

        // For each key, merge values of the same key into one single attrset
        for set in list.to_list()? {
            let set = generators::request_force(&co, set).await;
            let set = set.to_attrs()?;
            for (key, val) in set {
                match merged.entry(key) {
                    Entry::Occupied(mut occupied) => occupied.get_mut().push(val),
                    Entry::Vacant(vacant) => {
                        vacant.insert(vec![val]);
                    }
                }
            }
        }

        let span = generators::request_span(&co).await;

        // apply the function to each element
        let mut out: Vec<(NixString, Value)> = Vec::with_capacity(merged.len());
        for (key, vals) in merged {
            let val = Value::Thunk(Thunk::new_suspended_call2(
                f.clone(),
                key.clone().into(),
                Value::List(NixList::construct(vals.len(), vals)),
                span,
            ));
            out.push((key, val));
        }
        out.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));

        Ok(Value::attrs(NixAttrs::from_sorted_parts(out, None)))
    }

    #[builtin("convertHash")]
    async fn builtin_convert_hash(co: GenCo, args: Value) -> Result<Value, ErrorKind> {
        let attrs = args.to_attrs()?;
        let hash_val =
            generators::request_force(&co, attrs.select_required("hash")?.clone()).await;
        if hash_val.is_catchable() {
            return Ok(hash_val);
        }
        let hash_str = hash_val.to_str()?;

        let fmt_val =
            generators::request_force(&co, attrs.select_required("toHashFormat")?.clone()).await;
        if fmt_val.is_catchable() {
            return Ok(fmt_val);
        }
        let fmt_str = fmt_val.to_str()?;

        let algo_str = match attrs.select("hashAlgo") {
            Some(v) => {
                let forced = generators::request_force(&co, v.clone()).await;
                if forced.is_catchable() {
                    return Ok(forced);
                }
                if matches!(forced, Value::Null) {
                    None
                } else {
                    Some(forced.to_str()?)
                }
            }
            None => None,
        };

        let converted = crate::builtins::hash::convert_hash(
            hash_str.to_str()?,
            algo_str.as_ref().map(|s| s.to_str()).transpose()?,
            fmt_str.to_str()?,
        )?;
        Ok(Value::from(converted))
    }

    #[builtin("warn")]
    async fn builtin_warn(
        co: GenCo,
        message: Value,
        #[lazy] value: Value,
    ) -> Result<Value, ErrorKind> {
        let msg = message.to_contextful_str()?;
        let msg_str = msg.to_str_lossy().into_owned();
        generators::emit_warning_kind(&co, WarningKind::EvalWarn(msg_str)).await;
        Ok(value)
    }

    #[builtin("traceVerbose")]
    async fn builtin_trace_verbose(
        _co: GenCo,
        #[lazy] _message: Value,
        #[lazy] value: Value,
    ) -> Result<Value, ErrorKind> {
        Ok(value)
    }

    #[builtin("break")]
    async fn builtin_break(_co: GenCo, #[lazy] value: Value) -> Result<Value, ErrorKind> {
        Ok(value)
    }

    #[builtin("findFile")]
    async fn builtin_find_file(
        co: GenCo,
        nix_path: Value,
        name: Value,
    ) -> Result<Value, ErrorKind> {
        let list = nix_path.to_list()?;
        let name_str = name.to_str()?;
        let lookup = std::path::Path::new(name_str.to_str()?);

        let mut entries = Vec::with_capacity(list.len());
        for elem in list {
            let forced = generators::request_force(&co, elem).await;
            if forced.is_catchable() {
                return Ok(forced);
            }
            let attrs = forced.to_attrs()?;
            let prefix_val =
                generators::request_force(&co, attrs.select_required("prefix")?.clone()).await;
            if prefix_val.is_catchable() {
                return Ok(prefix_val);
            }
            let path_val =
                generators::request_force(&co, attrs.select_required("path")?.clone()).await;
            if path_val.is_catchable() {
                return Ok(path_val);
            }
            let prefix = prefix_val.to_str()?.to_str()?.to_owned();
            let path = path_val.to_str()?.to_str()?.to_owned();
            entries.push((prefix, path));
        }

        let search_path = crate::nix_search_path::NixSearchPath::from_entries(entries);
        for candidate in search_path.candidate_paths(lookup)? {
            let exists = generators::request_path_exists(&co, candidate.clone()).await;
            if matches!(exists, Value::Bool(true)) {
                return Ok(Value::Path(Box::new(candidate)));
            }
        }

        Ok(Value::Catchable(Box::new(
            CatchableErrorKind::NixPathResolution(
                format!(
                    "path '{}' was not found in the Nix search path",
                    lookup.display()
                )
                .into_boxed_str(),
            ),
        )))
    }
}

/// Key set for `builtins.genericClosure` using O(1) hash sets for strings, paths, and
/// integer-only keys (falling back seamlessly when floats appear so `1 == 1.0` holds), plus
/// chunked sorted blocks for arbitrary comparable Nix values.
#[derive(Default)]
struct GenericClosureKeys {
    strings: FxHashSet<NixString>,
    paths: FxHashSet<Box<Path>>,
    ints: Option<FxHashSet<i64>>,
    other: Vec<Vec<Value>>,
}

impl GenericClosureKeys {
    const BLOCK_MAX: usize = 64;

    async fn insert(
        &mut self,
        co: &GenCo,
        key: Value,
    ) -> Result<Result<bool, CatchableErrorKind>, ErrorKind> {
        let key = generators::request_force(co, key).await;
        match key {
            Value::Catchable(c) => Ok(Err(*c)),
            Value::String(s) => Ok(Ok(self.strings.insert(s))),
            Value::Path(p) => Ok(Ok(self.paths.insert((*p).into_boxed_path()))),
            Value::Integer(n) if self.ints.is_some() || !self.has_float_mode() => {
                let set = self.ints.get_or_insert_with(FxHashSet::default);
                Ok(Ok(set.insert(n)))
            }
            other_key => {
                let span = generators::request_span(co).await;
                // Migrate previously inserted ints into `other` so mixed comparisons (`1 == 1.0`,
                // type errors) match Nix semantics identically.
                if let Some(ints) = self.ints.take() {
                    let mut migrated: Vec<i64> = ints.into_iter().collect();
                    migrated.sort_unstable();
                    for chunk in migrated.chunks(Self::BLOCK_MAX) {
                        self.other
                            .push(chunk.iter().map(|&v| Value::Integer(v)).collect());
                    }
                }
                self.insert_other(co, span, other_key).await
            }
        }
    }

    fn has_float_mode(&self) -> bool {
        !self.other.is_empty()
    }

    async fn insert_other(
        &mut self,
        co: &GenCo,
        span: codemap::Span,
        key: Value,
    ) -> Result<Result<bool, CatchableErrorKind>, ErrorKind> {
        if self.other.is_empty() {
            self.other.push(vec![key]);
            return Ok(Ok(true));
        }

        // Binary-search which sorted block could contain `key`.
        let mut blo = 0usize;
        let mut bhi = self.other.len();
        while blo < bhi {
            let mid = blo + (bhi - blo) / 2;
            let last = self.other[mid].last().unwrap().clone();
            let cmp = try_cek!(key.clone().nix_cmp_ordering_ref(last, co, span).await?);
            match cmp {
                Ordering::Equal => return Ok(Ok(false)),
                Ordering::Less => bhi = mid,
                Ordering::Greater => blo = mid + 1,
            }
        }
        let bidx = blo.min(self.other.len() - 1);
        let block = &mut self.other[bidx];
        let mut low = 0usize;
        let mut high = block.len();
        while low < high {
            let mid = low + (high - low) / 2;
            let cmp = try_cek!(
                key.clone()
                    .nix_cmp_ordering_ref(block[mid].clone(), co, span)
                    .await?
            );
            match cmp {
                Ordering::Equal => return Ok(Ok(false)),
                Ordering::Less => high = mid,
                Ordering::Greater => low = mid + 1,
            }
        }
        block.insert(low, key);
        if block.len() > Self::BLOCK_MAX * 2 {
            let right = block.split_off(Self::BLOCK_MAX);
            self.other.insert(bidx + 1, right);
        }
        Ok(Ok(true))
    }
}

fn attach_sync_builtins(builtins: &mut [(&'static str, Value)]) {
    fn sync_is_null(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(Value::Bool(matches!(args[0], Value::Null))))
    }
    fn sync_is_bool(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(Value::Bool(matches!(args[0], Value::Bool(_)))))
    }
    fn sync_is_int(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(Value::Bool(matches!(args[0], Value::Integer(_)))))
    }
    fn sync_is_float(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(Value::Bool(matches!(args[0], Value::Float(_)))))
    }
    fn sync_is_string(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(Value::Bool(matches!(args[0], Value::String(_)))))
    }
    fn sync_is_path(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(Value::Bool(matches!(args[0], Value::Path(_)))))
    }
    fn sync_is_list(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(Value::Bool(matches!(args[0], Value::List(_)))))
    }
    fn sync_is_attrs(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(Value::Bool(matches!(args[0], Value::Attrs(_)))))
    }
    fn sync_is_function(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(Value::Bool(matches!(
            args[0],
            Value::Closure(_) | Value::Builtin(_)
        ))))
    }
    fn sync_type_of(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(Value::from(args[0].type_of())))
    }
    fn sync_length(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(args[0].to_list().map(|l| Value::Integer(l.len() as i64)))
    }
    fn sync_head(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let xs = match args[0].to_list() {
            Ok(xs) => xs,
            Err(e) => return Some(Err(e)),
        };
        Some(
            xs.get(0)
                .cloned()
                .ok_or(ErrorKind::IndexOutOfBounds { index: 0 }),
        )
    }
    fn sync_tail(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let xs = match args[0].to_list() {
            Ok(xs) => xs,
            Err(e) => return Some(Err(e)),
        };
        if xs.is_empty() {
            Some(Err(ErrorKind::TailEmptyList))
        } else {
            let output: Vec<Value> = xs.into_iter().skip(1).collect();
            Some(Ok(Value::List(NixList::construct(output.len(), output))))
        }
    }
    fn sync_elem_at(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let xs = match args[0].to_list() {
            Ok(xs) => xs,
            Err(e) => return Some(Err(e)),
        };
        let i = match args[1].as_int() {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        if i < 0 {
            Some(Err(ErrorKind::IndexOutOfBounds { index: i }))
        } else {
            Some(
                xs.get(i as usize)
                    .cloned()
                    .ok_or(ErrorKind::IndexOutOfBounds { index: i }),
            )
        }
    }
    fn sync_has_attr(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let k = match args[0].to_str() {
            Ok(k) => k,
            Err(e) => return Some(Err(e)),
        };
        let xs = match args[1].to_attrs() {
            Ok(xs) => xs,
            Err(e) => return Some(Err(e)),
        };
        Some(Ok(Value::Bool(xs.contains(&k))))
    }
    fn sync_get_attr(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let k = match args[0].to_str() {
            Ok(k) => k,
            Err(e) => return Some(Err(e)),
        };
        let xs = match args[1].to_attrs() {
            Ok(xs) => xs,
            Err(e) => return Some(Err(e)),
        };
        Some(xs.select(&k).cloned().ok_or_else(|| ErrorKind::AttributeNotFound {
            name: k.to_string(),
        }))
    }
    fn sync_attr_names(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let xs = match args[0].to_attrs() {
            Ok(xs) => xs,
            Err(e) => return Some(Err(e)),
        };
        let mut output = Vec::with_capacity(xs.len());
        for (k, _) in xs.iter_sorted() {
            output.push(Value::from(k.clone()));
        }
        Some(Ok(Value::List(NixList::construct(output.len(), output))))
    }
    fn sync_attr_values(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let xs = match args[0].to_attrs() {
            Ok(xs) => xs,
            Err(e) => return Some(Err(e)),
        };
        let mut output = Vec::with_capacity(xs.len());
        for (_, v) in xs.iter_sorted() {
            output.push(v.clone());
        }
        Some(Ok(Value::List(NixList::construct(output.len(), output))))
    }
    fn sync_map(args: &mut [Value], span: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let list = match args[1].to_list() {
            Ok(l) => l,
            Err(e) => return Some(Err(e)),
        };
        let f = &args[0];
        let mut out = Vec::with_capacity(list.len());
        for val in list {
            out.push(Value::Thunk(Thunk::new_suspended_call(
                f.clone(),
                val,
                span,
            )));
        }
        Some(Ok(Value::List(out.into())))
    }
    fn sync_map_attrs(args: &mut [Value], span: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let attrs = match args[1].to_attrs() {
            Ok(a) => a,
            Err(e) => return Some(Err(e)),
        };
        if attrs.is_empty() {
            return Some(Ok(Value::attrs(NixAttrs::empty())));
        }
        let f = &args[0];
        let out = attrs.map_values(|k, v| {
            Value::Thunk(Thunk::new_suspended_call2(
                f.clone(),
                k.clone().into(),
                v.clone(),
                span,
            ))
        });
        Some(Ok(Value::attrs(out)))
    }
    fn sync_gen_list(args: &mut [Value], span: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let len = match args[1].as_int() {
            Ok(l) => l,
            Err(e) => return Some(Err(e)),
        };
        let cap: usize = match len.try_into() {
            Ok(c) => c,
            Err(_) => {
                return Some(Err(ErrorKind::Abort(format!(
                    "can not create list of size {len}"
                ))));
            }
        };
        let f = &args[0];
        let mut out = Vec::with_capacity(cap);
        for i in 0..len {
            out.push(Value::Thunk(Thunk::new_suspended_call(
                f.clone(),
                i.into(),
                span,
            )));
        }
        Some(Ok(Value::List(out.into())))
    }
    fn sync_function_args(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        if matches!(args[0], Value::Builtin(_)) {
            return Some(Ok(Value::attrs(NixAttrs::empty())));
        }
        let lambda = match args[0].as_closure() {
            Ok(c) => c.lambda(),
            Err(e) => return Some(Err(e)),
        };
        let Some(formals) = &lambda.formals else {
            return Some(Ok(Value::attrs(NixAttrs::empty())));
        };
        Some(Ok(Value::attrs(NixAttrs::from_iter(
            formals.arguments.iter().map(|(k, v)| (k.clone(), *v)),
        ))))
    }
    fn sync_intersect_attrs(
        args: &mut [Value],
        _: codemap::Span,
    ) -> Option<Result<Value, ErrorKind>> {
        if matches!(args[0], Value::Attrs(_)) && matches!(args[1], Value::Attrs(_)) {
            let x = match args[0].to_attrs() {
                Ok(a) => a,
                Err(e) => return Some(Err(e)),
            };
            let y = match args[1].to_attrs() {
                Ok(a) => a,
                Err(e) => return Some(Err(e)),
            };
            return Some(Ok(Value::attrs(x.intersect(&y))));
        }
        Some(Err(ErrorKind::TypeError {
            expected: "set",
            actual: if matches!(args[0], Value::Attrs(_)) {
                args[1].type_of()
            } else {
                args[0].type_of()
            },
        }))
    }
    fn sync_add(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(arithmetic_op!(&args[0], &args[1], +))
    }
    fn sync_sub(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(arithmetic_op!(&args[0], &args[1], -))
    }
    fn sync_mul(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(arithmetic_op!(&args[0], &args[1], *))
    }
    fn sync_div(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(arithmetic_op!(&args[0], &args[1], /))
    }
    fn sync_bit_and(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let a = match args[0].as_int() {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        let b = match args[1].as_int() {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        Some(Ok(Value::Integer(a & b)))
    }
    fn sync_bit_or(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let a = match args[0].as_int() {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        let b = match args[1].as_int() {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        Some(Ok(Value::Integer(a | b)))
    }
    fn sync_bit_xor(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let a = match args[0].as_int() {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        let b = match args[1].as_int() {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        Some(Ok(Value::Integer(a ^ b)))
    }
    fn sync_seq(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(std::mem::replace(&mut args[1], Value::Null)))
    }
    fn sync_trace_verbose(
        args: &mut [Value],
        _: codemap::Span,
    ) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(std::mem::replace(&mut args[1], Value::Null)))
    }
    fn sync_break(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(std::mem::replace(&mut args[0], Value::Null)))
    }
    fn sync_string_length(
        args: &mut [Value],
        _: codemap::Span,
    ) -> Option<Result<Value, ErrorKind>> {
        let Value::String(ref s) = args[0] else {
            return None;
        };
        Some(Ok(Value::Integer(s.len() as i64)))
    }
    fn sync_substring(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let beg = match args[0].as_int() {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        let len = match args[1].as_int() {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        let Value::String(ref x) = args[2] else {
            return None;
        };
        if beg < 0 {
            return Some(Err(ErrorKind::IndexOutOfBounds { index: beg }));
        }
        let beg = beg as usize;
        use bstr::BString;
        if beg >= x.len() {
            return Some(Ok(Value::from(NixString::new_inherit_context_from(
                x,
                BString::default(),
            ))));
        }
        let end = if len < 0 {
            x.len()
        } else {
            cmp::min(beg + (len as usize), x.len())
        };
        Some(Ok(Value::from(NixString::new_inherit_context_from(
            x,
            &x[beg..end],
        ))))
    }
    fn sync_dir_of(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        use bstr::{B, ByteSlice};
        use os_str_bytes::OsStringBytes;
        match &args[0] {
            Value::String(s) => {
                let result = s
                    .rfind_char('/')
                    .map(|last_slash| {
                        let x = &s[..last_slash];
                        if x.is_empty() { B("/") } else { x }
                    })
                    .unwrap_or(b".");
                Some(Ok(Value::from(NixString::new_inherit_context_from(
                    s, result,
                ))))
            }
            Value::Path(p) => {
                let bs = p.as_os_str().as_encoded_bytes();
                let result = bstr::BStr::new(bs)
                    .rfind_char('/')
                    .map(|last_slash| {
                        let x = &bs[..last_slash];
                        if x.is_empty() { B("/") } else { x }
                    })
                    .unwrap_or(b".");
                Some(Ok(Value::Path(Box::new(PathBuf::from(
                    std::ffi::OsString::assert_from_raw_vec(result.to_owned()),
                )))))
            }
            _ => None,
        }
    }
    fn sync_base_name_of(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        use bstr::ByteSlice;
        match &args[0] {
            Value::String(s) => {
                let out = match s.rfind_char('/') {
                    Some(last_slash) => &s[(last_slash + 1)..],
                    None => s.as_bytes(),
                };
                Some(Ok(NixString::new_inherit_context_from(s, out).into()))
            }
            Value::Path(p) => {
                let bs = p.as_os_str().as_encoded_bytes();
                let out = match bstr::BStr::new(bs).rfind_char('/') {
                    Some(last_slash) => &bs[(last_slash + 1)..],
                    None => bs,
                };
                Some(Ok(NixString::from(out).into()))
            }
            _ => None,
        }
    }
    fn sync_concat_lists(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let lists = match args[0].to_list() {
            Ok(l) => l,
            Err(e) => return Some(Err(e)),
        };
        let mut total = 0usize;
        let mut forced_lists: Vec<NixList> = Vec::with_capacity(lists.len());
        for val in lists.iter() {
            let l = match val {
                Value::List(l) => l.clone(),
                Value::Thunk(t) => match t.peek_forced() {
                    Some(Value::List(l)) => l,
                    _ => return None,
                },
                _ => return None,
            };
            total += l.len();
            forced_lists.push(l);
        }
        let mut out = Vec::with_capacity(total);
        for l in forced_lists {
            out.extend(l);
        }
        Some(Ok(Value::List(out.into())))
    }
    fn sync_remove_attrs(args: &mut [Value], _: codemap::Span) -> Option<Result<Value, ErrorKind>> {
        let attrs = match args[0].to_attrs() {
            Ok(a) => a,
            Err(e) => return Some(Err(e)),
        };
        let keys = match args[1].to_list() {
            Ok(l) => l,
            Err(e) => return Some(Err(e)),
        };
        let mut set = FxHashSet::with_capacity_and_hasher(keys.len(), rustc_hash::FxBuildHasher);
        for val in keys.iter() {
            match val {
                Value::String(s) if !s.has_context() => {
                    set.insert(s.clone());
                }
                Value::Thunk(t) => match t.peek_forced() {
                    Some(Value::String(s)) if !s.has_context() => {
                        set.insert(s);
                    }
                    _ => return None,
                },
                _ => return None,
            }
        }
        Some(Ok(Value::attrs(attrs.remove_attrs(&set))))
    }
    fn sync_concat_strings_sep(
        args: &mut [Value],
        _: codemap::Span,
    ) -> Option<Result<Value, ErrorKind>> {
        let mut separator = match args[0].to_contextful_str() {
            Ok(s) => s,
            Err(e) => return Some(Err(e)),
        };
        let list = match args[1].to_list() {
            Ok(l) => l,
            Err(e) => return Some(Err(e)),
        };
        let mut strs: Vec<NixString> = Vec::with_capacity(list.len());
        let mut total_bytes = 0usize;
        for val in list.iter() {
            let s = match val {
                Value::String(s) => s.clone(),
                Value::Thunk(t) => match t.peek_forced() {
                    Some(Value::String(s)) => s,
                    _ => return None,
                },
                _ => return None,
            };
            total_bytes += s.len();
            strs.push(s);
        }
        if !strs.is_empty() {
            total_bytes += separator.len() * (strs.len() - 1);
        }
        use crate::NixContext;
        use bstr::{BString, ByteVec};
        let mut context: Option<Arc<NixContext>> = separator.take_context_arc();
        let mut res = BString::from(Vec::with_capacity(total_bytes));
        for (i, mut s) in strs.into_iter().enumerate() {
            if i != 0 {
                res.push_str(&separator);
            }
            res.push_str(&s);
            NixString::extend_context_arc(&mut context, s.take_context_arc());
        }
        Some(Ok(NixString::new_context_from_arc(context, res).into()))
    }
    fn sync_list_to_attrs(
        args: &mut [Value],
        _: codemap::Span,
    ) -> Option<Result<Value, ErrorKind>> {
        let list = match args[0].to_list() {
            Ok(l) => l,
            Err(e) => return Some(Err(e)),
        };
        if list.is_empty() {
            return Some(Ok(Value::attrs(NixAttrs::empty())));
        }
        let mut pairs: Vec<(NixString, Value)> = Vec::with_capacity(list.len());
        for val in list.iter() {
            let attrs = match val {
                Value::Attrs(a) => a.clone(),
                Value::Thunk(t) => match t.peek_forced() {
                    Some(Value::Attrs(a)) => a,
                    _ => return None,
                },
                _ => return None,
            };
            let name_val = attrs.select("name")?;
            let value_val = attrs.select("value")?;
            let name = match name_val {
                Value::String(s) if !s.has_context() => s.clone(),
                Value::Thunk(t) => match t.peek_forced() {
                    Some(Value::String(s)) if !s.has_context() => s,
                    _ => return None,
                },
                _ => return None,
            };
            pairs.push((name, value_val.clone()));
        }
        if pairs.len() <= 16 {
            let mut entries: Vec<(NixString, Value)> = Vec::with_capacity(pairs.len());
            for (name, value) in pairs {
                if !entries.iter().any(|(k, _)| k == &name) {
                    entries.push((name, value));
                }
            }
            entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
            return Some(Ok(Value::attrs(NixAttrs::from_sorted_parts(entries, None))));
        }
        let mut map =
            FxHashMap::with_capacity_and_hasher(pairs.len(), rustc_hash::FxBuildHasher);
        for (name, value) in pairs {
            map.entry(name).or_insert(value);
        }
        Some(Ok(Value::attrs(NixAttrs::from(map))))
    }

    for (name, val) in builtins.iter_mut() {
        let spec: Option<(u8, u8, crate::value::BuiltinSyncFn)> = match *name {
            "isNull" => Some((0b01, 0, sync_is_null)),
            "isBool" => Some((0b01, 0, sync_is_bool)),
            "isInt" => Some((0b01, 0, sync_is_int)),
            "isFloat" => Some((0b01, 0, sync_is_float)),
            "isString" => Some((0b01, 0, sync_is_string)),
            "isPath" => Some((0b01, 0, sync_is_path)),
            "isList" => Some((0b01, 0, sync_is_list)),
            "isAttrs" => Some((0b01, 0, sync_is_attrs)),
            "isFunction" => Some((0b01, 0, sync_is_function)),
            "typeOf" => Some((0b01, 0, sync_type_of)),
            "length" => Some((0b01, 0, sync_length)),
            "head" => Some((0b01, 0, sync_head)),
            "tail" => Some((0b01, 0, sync_tail)),
            "elemAt" => Some((0b11, 0, sync_elem_at)),
            "hasAttr" => Some((0b11, 0, sync_has_attr)),
            "getAttr" => Some((0b11, 0, sync_get_attr)),
            "attrNames" => Some((0b01, 0, sync_attr_names)),
            "attrValues" => Some((0b01, 0, sync_attr_values)),
            "map" => Some((0b10, 0, sync_map)),
            "mapAttrs" => Some((0b10, 0, sync_map_attrs)),
            "genList" => Some((0b10, 0, sync_gen_list)),
            "functionArgs" => Some((0b01, 0, sync_function_args)),
            "intersectAttrs" => Some((0b11, 0, sync_intersect_attrs)),
            "add" => Some((0b11, 0, sync_add)),
            "sub" => Some((0b11, 0, sync_sub)),
            "mul" => Some((0b11, 0, sync_mul)),
            "div" => Some((0b11, 0, sync_div)),
            "bitAnd" => Some((0b11, 0, sync_bit_and)),
            "bitOr" => Some((0b11, 0, sync_bit_or)),
            "bitXor" => Some((0b11, 0, sync_bit_xor)),
            "seq" => Some((0b01, 0, sync_seq)),
            "traceVerbose" => Some((0b00, 0b11, sync_trace_verbose)),
            "break" => Some((0b00, 0b01, sync_break)),
            "stringLength" => Some((0b01, 0, sync_string_length)),
            "substring" => Some((0b111, 0, sync_substring)),
            "dirOf" => Some((0b01, 0, sync_dir_of)),
            "baseNameOf" => Some((0b01, 0, sync_base_name_of)),
            "concatLists" => Some((0b01, 0, sync_concat_lists)),
            "removeAttrs" => Some((0b11, 0, sync_remove_attrs)),
            "concatStringsSep" => Some((0b11, 0, sync_concat_strings_sep)),
            "listToAttrs" => Some((0b01, 0, sync_list_to_attrs)),
            _ => None,
        };
        if let (Some((strict_mask, catch_mask, f)), Value::Builtin(b)) = (spec, val) {
            let updated = std::mem::replace(
                b,
                crate::value::Builtin::new("", None, 0, |_| {
                    unreachable!("placeholder builtin swapped immediately")
                }),
            )
            .set_sync(strict_mask, catch_mask, f);
            *b = updated;
        }
    }
}

/// The set of standard pure builtins in Nix, mostly concerned with
/// data structure manipulation (string, attrs, list, etc. functions).
pub fn pure_builtins() -> Vec<(&'static str, Value)> {
    let mut result = pure_builtins::builtins(Rc::new(BuiltinState::default()));
    attach_sync_builtins(&mut result);

    // Pure-value builtins
    result.push(("nixVersion", Value::from("2.28.0-rnix")));
    result.push(("langVersion", Value::Integer(6)));
    result.push(("null", Value::Null));
    result.push(("true", Value::Bool(true)));
    result.push(("false", Value::Bool(false)));

    result.push((
        "currentSystem",
        crate::systems::llvm_triple_to_nix_double(CURRENT_PLATFORM).into(),
    ));

    result
}

#[builtins]
mod placeholder_builtins {
    use crate::NixContext;

    use super::*;

    #[builtin("unsafeDiscardStringContext")]
    async fn builtin_unsafe_discard_string_context(
        co: GenCo,
        s: Value,
    ) -> Result<Value, ErrorKind> {
        let span = generators::request_span(&co).await;
        let mut v = s
            .coerce_to_string(
                co,
                // It's weak because
                // lists, integers, floats and null are not
                // accepted as parameters.
                CoercionKind {
                    strong: false,
                    import_paths: true,
                },
                span,
            )
            .await?
            .to_contextful_str()?;
        v.clear_context();
        Ok(Value::from(v))
    }

    #[builtin("unsafeDiscardOutputDependency")]
    async fn builtin_unsafe_discard_output_dependency(
        co: GenCo,
        s: Value,
    ) -> Result<Value, ErrorKind> {
        let span = generators::request_span(&co).await;
        let mut v = s
            .coerce_to_string(
                co,
                // It's weak because
                // lists, integers, floats and null are not
                // accepted as parameters.
                CoercionKind {
                    strong: false,
                    import_paths: true,
                },
                span,
            )
            .await?
            .to_contextful_str()?;

        // If there's any context, we will swap any Derivation by a Plain path one.
        if let Some(c) = v.take_context() {
            let mut context = NixContext::new();
            context.extend(c.into_iter().map(|elem| match elem {
                crate::NixContextElement::Derivation(drv_path) => {
                    crate::NixContextElement::Plain(drv_path.to_string())
                }
                elem => elem.clone(),
            }));

            return Ok(Value::String(NixString::new_context_from(context, v)));
        }
        Ok(Value::from(v))
    }

    #[builtin("addDrvOutputDependencies")]
    async fn builtin_add_drv_output_dependencies(
        co: GenCo,
        s: Value,
    ) -> Result<Value, ErrorKind> {
        let span = generators::request_span(&co).await;
        let mut v = s
            .coerce_to_string(
                co,
                CoercionKind {
                    strong: false,
                    import_paths: true,
                },
                span,
            )
            .await?
            .to_contextful_str()?;

        let Some(c) = v.take_context() else {
            return Err(ErrorKind::SnixError(std::sync::Arc::new(
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "addDrvOutputDependencies requires a string with a single plain derivation context",
                ),
            )));
        };

        let elems: Vec<_> = c.into_iter().collect();
        if elems.len() != 1 {
            return Err(ErrorKind::SnixError(std::sync::Arc::new(
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "addDrvOutputDependencies can only act on a string with a single context element",
                ),
            )));
        }

        let new_elem = match &elems[0] {
            crate::NixContextElement::Plain(p) if p.ends_with(".drv") => {
                crate::NixContextElement::Derivation(p.clone())
            }
            crate::NixContextElement::Derivation(p) => {
                crate::NixContextElement::Derivation(p.clone())
            }
            _ => {
                return Err(ErrorKind::SnixError(std::sync::Arc::new(
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "addDrvOutputDependencies requires a context pointing to a .drv path",
                    ),
                )));
            }
        };

        let mut context = NixContext::new();
        context = context.append(new_elem);
        Ok(Value::String(NixString::new_context_from(context, v)))
    }

    #[builtin("outputOf")]
    async fn builtin_output_of(
        co: GenCo,
        drv_ref: Value,
        output_name: Value,
    ) -> Result<Value, ErrorKind> {
        let drv_str = drv_ref.to_contextful_str()?;
        let out_str = output_name.to_str()?;
        let out_name = out_str.to_str()?;
        let drv_path = drv_str.to_str()?.to_owned();
        let placeholder = format!(
            "/{}",
            crate::builtins::hash::convert_hash(
                &crate::builtins::hash::hash_nix_string(
                    b"sha256",
                    format!("nix-output:{out_name}").as_bytes(),
                )?,
                Some("sha256"),
                "nix32",
            )?
        );
        let context = NixContext::new().append(crate::NixContextElement::Single {
            name: out_name.to_owned(),
            derivation: drv_path,
        });
        Ok(Value::String(NixString::new_context_from(
            context,
            placeholder,
        )))
    }

    #[builtin("addErrorContext")]
    async fn builtin_add_error_context(
        _co: GenCo,
        #[lazy] _context: Value,
        #[lazy] val: Value,
    ) -> Result<Value, ErrorKind> {
        Ok(val)
    }

    #[builtin("unsafeGetAttrPos")]
    async fn builtin_unsafe_get_attr_pos(
        co: GenCo,
        name: Value,
        attrset: Value,
    ) -> Result<Value, ErrorKind> {
        let attrs = attrset.to_attrs()?;
        let span = attrs.get_attr_pos(&name.to_str()?);

        let Some(span) = span else {
            return Ok(Value::Null);
        };

        Ok(generators::request_span_pos(&co, span).await)
    }
}

pub fn placeholders() -> Vec<(&'static str, Value)> {
    fn sync_add_error_context(
        args: &mut [Value],
        _: codemap::Span,
    ) -> Option<Result<Value, ErrorKind>> {
        Some(Ok(std::mem::replace(&mut args[1], Value::Null)))
    }
    let mut list = placeholder_builtins::builtins();
    for (name, val) in list.iter_mut() {
        if *name == "addErrorContext"
            && let Value::Builtin(b) = val
        {
            let updated = std::mem::replace(
                b,
                crate::value::Builtin::new("", None, 0, |_| {
                    unreachable!("placeholder builtin swapped immediately")
                }),
            )
            .set_sync(0b00, 0b11, sync_add_error_context);
            *b = updated;
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use crate::{CatchableErrorKind, ErrorKind, Evaluation, NixString};

    #[test]
    fn seq_and_deep_seq_force_first_argument_before_second() {
        let res_seq = Evaluation::builder_pure()
            .build()
            .evaluate(r#"builtins.seq (builtins.throw "first") (builtins.throw "second")"#, None);
        assert_eq!(res_seq.errors.len(), 1);
        assert!(matches!(
            &res_seq.errors[0].kind,
            ErrorKind::CatchableError(CatchableErrorKind::Throw(s)) if s == &NixString::from("first")
        ), "unexpected seq error: {:?}", res_seq.errors);

        let res_deep = Evaluation::builder_pure()
            .build()
            .evaluate(
                r#"builtins.deepSeq { a = builtins.throw "first"; } (builtins.throw "second")"#,
                None,
            );
        assert_eq!(res_deep.errors.len(), 1);
        assert!(matches!(
            &res_deep.errors[0].kind,
            ErrorKind::CatchableError(CatchableErrorKind::Throw(s)) if s == &NixString::from("first")
        ), "unexpected deepSeq error: {:?}", res_deep.errors);

        let res_trace = Evaluation::builder_pure()
            .build()
            .evaluate(r#"builtins.trace (builtins.throw "first") (builtins.throw "second")"#, None);
        assert_eq!(res_trace.errors.len(), 1);
        assert!(matches!(
            &res_trace.errors[0].kind,
            ErrorKind::CatchableError(CatchableErrorKind::Throw(s)) if s == &NixString::from("first")
        ), "unexpected trace error: {:?}", res_trace.errors);
    }
}
