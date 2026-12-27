//! This module implements the Nix language's `import` feature, which
//! is exposed as a builtin in the Nix language.
//!
//! This is not a typical builtin, as it needs access to internal
//! compiler and VM state (such as the [`crate::SourceCode`]
//! instance, or observers).

use super::GlobalsMap;
use bstr::ByteSlice;
use genawaiter::rc::Gen;
use smol_str::SmolStr;
use std::rc::{Rc, Weak};

use crate::{
    ErrorKind, SourceCode, Value,
    builtins::coerce_value_to_path,
    generators::pin_generator,
    try_cek_to_value,
    value::{Builtin, Thunk},
    vm::generators::{self, GenCo},
};

async fn import_with_globals(
    co: GenCo,
    globals: Rc<GlobalsMap>,
    source: SourceCode,
    path_val: Value,
    use_cache: bool,
) -> Result<Value, ErrorKind> {
    // TODO(sterni): canon_path()?
    let mut path = try_cek_to_value!(coerce_value_to_path(&co, path_val).await?);

    if matches!(
        generators::request_read_file_type(&co, path.clone()).await,
        crate::FileType::Directory
    ) {
        path.push("default.nix");
    }

    if use_cache
        && let Some(cached) = generators::request_import_cache_lookup(&co, path.clone()).await
    {
        return Ok(cached);
    }

    let mut reader = generators::request_open_file(&co, path.clone()).await;
    // We read to a String instead of a Vec<u8> because rnix only supports
    // string source files.
    let mut contents = String::new();
    reader.read_to_string(&mut contents)?;

    let parsed = rnix::ast::Root::parse(&contents);
    let errors = parsed.errors();
    let file = source.add_file(path.to_string_lossy().to_string(), contents.to_owned());

    if !errors.is_empty() {
        return Err(ErrorKind::ImportParseError {
            path,
            file,
            errors: errors.to_vec(),
        });
    }

    let compile_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)
        .or_else(|| Some(path.clone()));

    let result = crate::compiler::compile(
        &parsed.tree().expr().unwrap(),
        compile_dir,
        globals,
        None,
        &source,
        &file,
        Default::default(),
    )
    .map_err(|err| ErrorKind::ImportCompilerError {
        path: path.clone(),
        errors: vec![err],
    })?;

    if !result.errors.is_empty() {
        return Err(ErrorKind::ImportCompilerError {
            path,
            errors: result.errors,
        });
    }

    for warning in result.warnings {
        generators::emit_warning(&co, warning).await;
    }

    // Compilation succeeded, we can construct a thunk from whatever it spat
    // out and return that.
    let res = Value::Thunk(Thunk::new_suspended(
        result.lambda,
        generators::request_span(&co).await,
    ));

    if use_cache {
        generators::request_import_cache_put(&co, path, res.clone()).await;
    }

    Ok(res)
}

async fn import_impl(
    co: GenCo,
    globals: Weak<GlobalsMap>,
    source: SourceCode,
    mut args: Vec<Value>,
) -> Result<Value, ErrorKind> {
    let path_val = args.pop().unwrap();
    let globals = globals
        .upgrade()
        .expect("globals dropped while still in use");
    import_with_globals(co, globals, source, path_val, true).await
}

async fn scoped_import_impl(
    co: GenCo,
    globals: Weak<GlobalsMap>,
    source: SourceCode,
    mut args: Vec<Value>,
) -> Result<Value, ErrorKind> {
    // Arguments are pushed in call order: [scope, path]
    let path_val = args.pop().unwrap();
    let scope_val = args.pop().unwrap();

    let scope_forced = generators::request_force(&co, scope_val).await;
    if scope_forced.is_catchable() {
        return Ok(scope_forced);
    }
    let scope_attrs = scope_forced.to_attrs()?;

    let base_globals = globals
        .upgrade()
        .expect("globals dropped while still in use");

    if scope_attrs.is_empty() {
        return import_with_globals(co, base_globals, source, path_val, true).await;
    }

    let mut scoped_globals = (*base_globals).clone();
    for (k, v) in scope_attrs.into_iter() {
        let key_str = k.to_str()?;
        scoped_globals.insert(SmolStr::new(key_str), v);
    }

    import_with_globals(co, Rc::new(scoped_globals), source, path_val, false).await
}

/// Constructs the `import` builtin. This builtin is special in that
/// it needs to capture the [crate::SourceCode] structure to correctly
/// track source code locations while invoking a compiler.
// TODO: need to be able to pass through a CompilationObserver, too.
// TODO: can the `SourceCode` come from the compiler?
pub(super) fn builtins_import(globals: &Weak<GlobalsMap>, source: SourceCode) -> Builtin {
    // This (very cheap, once-per-compiler-startup) clone exists
    // solely in order to keep the borrow checker happy.  It
    // resolves the tension between the requirements of
    // Rc::new_cyclic() and Builtin::new()
    let globals = globals.clone();

    Builtin::new(
        "import",
        Some("Import the given file and return the Nix value it evaluates to"),
        1,
        move |args| {
            Gen::new(|co| pin_generator(import_impl(co, globals.clone(), source.clone(), args)))
        },
    )
}

/// Constructs the `scopedImport` builtin, which evaluates an imported file with
/// additional or overridden bindings in its global lexical scope.
pub(super) fn builtins_scoped_import(globals: &Weak<GlobalsMap>, source: SourceCode) -> Builtin {
    let globals = globals.clone();

    Builtin::new(
        "scopedImport",
        Some("Import the given file with an overridden global scope"),
        2,
        move |args| {
            Gen::new(|co| {
                pin_generator(scoped_import_impl(
                    co,
                    globals.clone(),
                    source.clone(),
                    args,
                ))
            })
        },
    )
}
