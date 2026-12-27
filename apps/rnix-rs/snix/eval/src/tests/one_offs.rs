use crate::*;
use pretty_assertions::assert_matches;

#[test]
fn test_source_builtin() {
    // Test an evaluation with a source-only builtin. The test ensures
    // that the artificially constructed thunking is correct.

    let eval = Evaluation::builder_pure()
        .add_src_builtin("testSourceBuiltin", "42")
        .build();

    let result = eval.evaluate("builtins.testSourceBuiltin", None);
    assert!(
        result.errors.is_empty(),
        "evaluation failed: {:?}",
        result.errors
    );

    let value = result.value.unwrap();
    assert_matches!(value, Value::Integer(i) if i == 42);
}

#[test]
fn skip_broken_bytecode() {
    let result = Evaluation::builder_pure()
        .build()
        .evaluate(/* code = */ "x", None);

    assert_eq!(result.errors.len(), 1);
    assert_matches!(result.errors[0].kind, ErrorKind::UnknownStaticVariable);
}

/// Checks that deep forcing happens in lexicographic key order
/// See https://cl.snix.dev/c/snix/+/30309/comment/a7c9c6d5_bacf7332/ for
/// details.
#[test]
fn key_order_deep_force() {
    let result = Evaluation::builder_pure().build().evaluate(
        /* code = */
        r#"builtins.toXML {
          c = throw "ccc";
          a = throw "aaa";
          b = throw "bbb";
          d = throw "dd";
        }"#,
        None,
    );
    assert_eq!(result.errors.len(), 1);

    assert_matches!(
        &result.errors[0].kind,
        ErrorKind::CatchableError(CatchableErrorKind::Throw(s)) if s == &NixString::from("aaa")
    );
}

#[test]
fn virtual_eval_io_directory_and_relative_import() {
    use std::collections::HashMap;
    use std::io;
    use std::path::{Path, PathBuf};

    struct VirtualIO(HashMap<PathBuf, &'static str>);

    impl EvalIO for VirtualIO {
        fn path_exists(&self, path: &Path) -> io::Result<bool> {
            Ok(self.file_type(path).is_ok())
        }

        fn open(&self, path: &Path) -> io::Result<Box<dyn io::Read>> {
            let content = self.0.get(path).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("missing: {}", path.display()))
            })?;
            Ok(Box::new(io::Cursor::new(*content)))
        }

        fn file_type(&self, path: &Path) -> io::Result<FileType> {
            if self.0.contains_key(path) {
                return Ok(FileType::Regular);
            }
            if self.0.keys().any(|k| k.starts_with(path) && k != path) {
                return Ok(FileType::Directory);
            }
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("not found: {}", path.display()),
            ))
        }

        fn read_dir(&self, _path: &Path) -> io::Result<Vec<(bytes::Bytes, FileType)>> {
            Ok(vec![])
        }

        fn import_path(&self, path: &Path) -> io::Result<PathBuf> {
            Ok(path.to_path_buf())
        }

        fn get_env(&self, _key: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
            None
        }
    }

    let mut files = HashMap::new();
    files.insert(
        PathBuf::from("/virtual/pkg/default.nix"),
        "{ helper = import ./lib/helper.nix; }",
    );
    files.insert(PathBuf::from("/virtual/pkg/lib/helper.nix"), "40 + 2");

    let eval = Evaluation::builder(Box::new(VirtualIO(files)) as Box<dyn EvalIO>)
        .enable_import()
        .build();
    let res = eval.evaluate("(import /virtual/pkg).helper", None);
    assert!(res.errors.is_empty(), "errors: {:?}", res.errors);
    assert_matches!(res.value, Some(Value::Integer(42)));
}

#[cfg(feature = "impure")]
#[test]
fn string_path_parent_dot_canonicalized_in_io_builtins() {
    use std::io;
    use std::path::{Path, PathBuf};

    struct CanonVirtualIO;

    impl EvalIO for CanonVirtualIO {
        fn path_exists(&self, path: &Path) -> io::Result<bool> {
            Ok(path == Path::new("/virtual/pkg") || path == Path::new("/virtual/pkg/Cargo.toml"))
        }

        fn open(&self, path: &Path) -> io::Result<Box<dyn io::Read>> {
            if path == Path::new("/virtual/pkg/Cargo.toml") {
                return Ok(Box::new(io::Cursor::new("demo")));
            }
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("unexpected non-canonical or missing path: {}", path.display()),
            ))
        }

        fn file_type(&self, path: &Path) -> io::Result<FileType> {
            if path == Path::new("/virtual/pkg/Cargo.toml") {
                Ok(FileType::Regular)
            } else if path == Path::new("/virtual/pkg") {
                Ok(FileType::Directory)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("unexpected non-canonical or missing path: {}", path.display()),
                ))
            }
        }

        fn read_dir(&self, path: &Path) -> io::Result<Vec<(bytes::Bytes, FileType)>> {
            if path == Path::new("/virtual/pkg") {
                return Ok(vec![(
                    bytes::Bytes::from_static(b"Cargo.toml"),
                    FileType::Regular,
                )]);
            }
            Err(io::Error::other(format!(
                "Not a directory (non-canonical path): {}",
                path.display()
            )))
        }

        fn import_path(&self, path: &Path) -> io::Result<PathBuf> {
            Ok(path.to_path_buf())
        }

        fn get_env(&self, _key: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
            None
        }
    }

    let eval = Evaluation::builder(Box::new(CanonVirtualIO) as Box<dyn EvalIO>)
        .enable_import()
        .add_builtins(crate::builtins::impure_builtins())
        .build();
    let res = eval.evaluate(
        r#"
        let p = "/virtual/pkg/Cargo.toml"; in
        (builtins.readDir (p + "/../."))."Cargo.toml"
        + "|" + (if builtins.pathExists (p + "/../.") then "1" else "0")
        + "|" + builtins.readFileType (p + "/../Cargo.toml")
        + "|" + builtins.readFile (p + "/../Cargo.toml")
        "#,
        None,
    );
    assert!(res.errors.is_empty(), "errors: {:?}", res.errors);
    assert_matches!(res.value, Some(Value::String(ref s)) if *s == "regular|1|regular|demo");
}

#[test]
fn unsafe_get_attr_pos_preserved_across_update_remove_intersect() {
    use std::path::PathBuf;
    use bstr::ByteSlice as _;

    let code = r#"
let
  lhs = { a = 1; };
  rhs = { b = 2; };
  over = { a = 9; };
  remSource = { a = 1; b = 2; };
  overRemoved = builtins.removeAttrs { a = 9; b = 2; } ["a"];
  interRhs = { b = 20; c = 30; };
  pUpdLhs = builtins.unsafeGetAttrPos "a" (lhs // rhs);
  pUpdRhs = builtins.unsafeGetAttrPos "a" (lhs // over);
  pUpdNoSpan = builtins.unsafeGetAttrPos "a" (lhs // builtins.listToAttrs [{ name = "a"; value = 2; }]);
  pRem = builtins.unsafeGetAttrPos "a" (builtins.removeAttrs remSource ["b"]);
  pCombo = builtins.unsafeGetAttrPos "a" (lhs // overRemoved);
  pInter = builtins.unsafeGetAttrPos "b" (builtins.intersectAttrs { b = 10; } interRhs);
in
  builtins.toJSON {
    inherit pUpdLhs pUpdRhs pUpdNoSpan pRem pCombo pInter;
  }
"#;
    let res = Evaluation::builder_pure()
        .build()
        .evaluate(code, Some(PathBuf::from("/virtual/pos_test.nix")));
    assert!(res.errors.is_empty(), "errors: {:?}", res.errors);
    let json_str = match res.value.as_ref().unwrap() {
        Value::String(s) => s.to_str().unwrap().to_string(),
        other => panic!("expected string, got {other:?}"),
    };
    let v: serde_json::Value = serde_json::from_str(&json_str).unwrap();
    assert_eq!(v["pUpdLhs"]["file"], "/virtual/pos_test.nix");
    assert_eq!(v["pUpdLhs"]["line"], 3);
    assert_eq!(v["pUpdRhs"]["file"], "/virtual/pos_test.nix");
    assert_eq!(v["pUpdRhs"]["line"], 5);
    assert!(v["pUpdNoSpan"].is_null(), "got {:?}", v["pUpdNoSpan"]);
    assert_eq!(v["pRem"]["file"], "/virtual/pos_test.nix");
    assert_eq!(v["pRem"]["line"], 6);
    assert_eq!(v["pCombo"]["file"], "/virtual/pos_test.nix");
    assert_eq!(v["pCombo"]["line"], 3);
    assert_eq!(v["pInter"]["file"], "/virtual/pos_test.nix");
    assert_eq!(v["pInter"]["line"], 8);
}
