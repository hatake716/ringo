/// Implementation of Value serialisation *to* JSON.
///
/// This can not be implemented through standard serde-derive methods,
/// as there is internal Nix logic that must happen within the
/// serialisation methods.
use super::{CoercionKind, Value};
use crate::NixContext;
use crate::errors::ErrorKind;
use crate::generators::{self, GenCo};

use bstr::ByteSlice;
use serde_json::Value as Json; // name clash with *our* `Value`
use serde::Serialize;
use serde_json::ser::{CompactFormatter, Formatter};
use serde_json::value::to_value;
use serde_json::{Map, Number};

/// Formats an `f64` matching C++ Nix / `nlohmann::json::detail::dtoa_impl::format_buffer`
/// (`min_exp = -4`, `max_exp = 15`, trailing `.0` for integers in `[1, 1e15)`).
pub fn format_nlohmann_f64(value: f64) -> String {
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        };
    }
    if !value.is_finite() {
        return "null".to_string();
    }

    let mut out = String::new();
    if value.is_sign_negative() {
        out.push('-');
    }
    let sci = format!("{:e}", value.abs());
    let (mantissa, exp_str) = sci
        .split_once('e')
        .expect("scientific float formatting contains 'e'");
    let exp10: i32 = exp_str.parse().expect("valid exponent");
    let mut digits = String::with_capacity(mantissa.len());
    for ch in mantissa.chars() {
        if ch != '.' {
            digits.push(ch);
        }
    }
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }

    let k = digits.len() as i32;
    let n = exp10 + 1;
    if k <= n && n <= 15 {
        out.push_str(&digits);
        for _ in 0..(n - k) {
            out.push('0');
        }
        out.push_str(".0");
    } else if 0 < n && n <= 15 {
        let split = n as usize;
        out.push_str(&digits[..split]);
        out.push('.');
        out.push_str(&digits[split..]);
    } else if -4 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        if exp10 >= 0 {
            out.push('+');
        } else {
            out.push('-');
        }
        let abs_exp = exp10.unsigned_abs();
        if abs_exp < 10 {
            out.push('0');
        }
        out.push_str(&abs_exp.to_string());
    }
    out
}

struct NlohmannCompactFormatter(CompactFormatter);

impl Formatter for NlohmannCompactFormatter {
    #[inline]
    fn write_null<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_null(writer)
    }

    #[inline]
    fn write_bool<W>(&mut self, writer: &mut W, value: bool) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_bool(writer, value)
    }

    #[inline]
    fn write_i8<W>(&mut self, writer: &mut W, value: i8) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_i8(writer, value)
    }

    #[inline]
    fn write_i16<W>(&mut self, writer: &mut W, value: i16) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_i16(writer, value)
    }

    #[inline]
    fn write_i32<W>(&mut self, writer: &mut W, value: i32) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_i32(writer, value)
    }

    #[inline]
    fn write_i64<W>(&mut self, writer: &mut W, value: i64) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_i64(writer, value)
    }

    #[inline]
    fn write_u8<W>(&mut self, writer: &mut W, value: u8) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_u8(writer, value)
    }

    #[inline]
    fn write_u16<W>(&mut self, writer: &mut W, value: u16) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_u16(writer, value)
    }

    #[inline]
    fn write_u32<W>(&mut self, writer: &mut W, value: u32) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_u32(writer, value)
    }

    #[inline]
    fn write_u64<W>(&mut self, writer: &mut W, value: u64) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_u64(writer, value)
    }

    #[inline]
    fn write_f32<W>(&mut self, writer: &mut W, value: f32) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.write_f64(writer, f64::from(value))
    }

    #[inline]
    fn write_f64<W>(&mut self, writer: &mut W, value: f64) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        writer.write_all(format_nlohmann_f64(value).as_bytes())
    }

    #[inline]
    fn write_number_str<W>(&mut self, writer: &mut W, value: &str) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_number_str(writer, value)
    }

    #[inline]
    fn begin_string<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.begin_string(writer)
    }

    #[inline]
    fn end_string<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.end_string(writer)
    }

    #[inline]
    fn write_string_fragment<W>(&mut self, writer: &mut W, fragment: &str) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_string_fragment(writer, fragment)
    }

    #[inline]
    fn write_char_escape<W>(
        &mut self,
        writer: &mut W,
        char_escape: serde_json::ser::CharEscape,
    ) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.write_char_escape(writer, char_escape)
    }

    #[inline]
    fn begin_array<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.begin_array(writer)
    }

    #[inline]
    fn end_array<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.end_array(writer)
    }

    #[inline]
    fn begin_array_value<W>(&mut self, writer: &mut W, first: bool) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.begin_array_value(writer, first)
    }

    #[inline]
    fn end_array_value<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.end_array_value(writer)
    }

    #[inline]
    fn begin_object<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.begin_object(writer)
    }

    #[inline]
    fn end_object<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.end_object(writer)
    }

    #[inline]
    fn begin_object_key<W>(&mut self, writer: &mut W, first: bool) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.begin_object_key(writer, first)
    }

    #[inline]
    fn end_object_key<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.end_object_key(writer)
    }

    #[inline]
    fn begin_object_value<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.begin_object_value(writer)
    }

    #[inline]
    fn end_object_value<W>(&mut self, writer: &mut W) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        self.0.end_object_value(writer)
    }
}

/// Serialize `val` to compact JSON matching C++ Nix (`nlohmann::json::dump`) float formatting.
pub fn to_nix_json_string<T: Serialize + ?Sized>(val: &T) -> Result<String, serde_json::Error> {
    let mut buf = Vec::with_capacity(128);
    let mut ser =
        serde_json::Serializer::with_formatter(&mut buf, NlohmannCompactFormatter(CompactFormatter));
    val.serialize(&mut ser)?;
    Ok(String::from_utf8(buf).expect("serde_json outputs valid UTF-8"))
}

impl Value {
    /// Transforms the structure into a JSON
    /// and accumulate all encountered context in the second's element
    /// of the return type.
    pub async fn into_contextful_json(self, co: &GenCo) -> Result<(Json, NixContext), ErrorKind> {
        let self_forced = generators::request_force(co, self).await;
        let mut context = NixContext::new();

        let value = match self_forced {
            Value::Null => Json::Null,
            Value::Bool(b) => Json::Bool(b),
            Value::Integer(i) => Json::Number(Number::from(i)),
            Value::Float(f) => to_value(f)?,
            Value::String(s) => {
                context.mimic(&s);

                Json::String(s.to_str()?.to_owned())
            }

            Value::Path(p) => {
                let imported = generators::request_path_import(co, *p).await;
                let path = imported.to_string_lossy().to_string();
                context = context.append(crate::NixContextElement::Plain(path.clone()));
                Json::String(path)
            }

            Value::List(l) => {
                let mut out = Vec::with_capacity(l.len());

                for val in l.into_iter() {
                    let (json_item, ctx) = Box::pin(val.into_contextful_json(co)).await?;
                    context.extend(ctx);
                    out.push(json_item);
                }

                Json::Array(out)
            }

            Value::Attrs(attrs) => {
                // Attribute sets with a callable `__toString` attribute
                // serialise to the string-coerced version of the result of
                // calling that.
                if attrs.select("__toString").is_some() {
                    let span = generators::request_span(co).await;
                    match Value::Attrs(attrs)
                        .coerce_to_string_(
                            co,
                            CoercionKind {
                                strong: false,
                                import_paths: false,
                            },
                            span,
                        )
                        .await?
                    {
                        Value::Catchable(cek) => return Err(ErrorKind::CatchableError(*cek)),
                        Value::String(s) => {
                            // We need a fresh context here because `__toString` will discard
                            // everything.
                            let mut fresh = NixContext::new();
                            fresh.mimic(&s);
                            return Ok((Json::String(s.to_str()?.to_owned()), fresh));
                        }
                        _ => panic!("Value::coerce_to_string_() returned a non-string!"),
                    }
                }

                // Attribute sets with an `outPath` attribute
                // serialise to a JSON serialisation of that inner
                // value (regardless of what it is!).
                if let Some(out_path) = attrs.select("outPath") {
                    let (json_out_path, ctx) =
                        Box::pin(out_path.clone().into_contextful_json(co)).await?;
                    context.extend(ctx);
                    return Ok((json_out_path, context));
                }

                let mut out = Map::with_capacity(attrs.len());
                for (name, value) in attrs.into_iter_sorted() {
                    let (json_value, ctx) = Box::pin(value.into_contextful_json(co)).await?;
                    context.extend(ctx);
                    out.insert(name.to_str()?.to_owned(), json_value);
                }

                Json::Object(out)
            }

            Value::Catchable(c) => return Err(ErrorKind::CatchableError(*c)),

            val @ Value::Closure(_)
            | val @ Value::Thunk(_)
            | val @ Value::Builtin(_)
            | val @ Value::AttrNotFound
            | val @ Value::Blueprint(_)
            | val @ Value::DeferredUpvalue(_)
            | val @ Value::UnresolvedPath(_)
            | val @ Value::FinaliseRequest(_) => {
                return Err(ErrorKind::NotSerialisableToJson(val.type_of()));
            }
        };
        Ok((value, context))
    }

    /// Stream `self` directly into a compact JSON string matching C++ Nix
    /// (`nlohmann::json::dump`) without constructing an intermediate
    /// `serde_json::Value` tree or recursing with `Box::pin`.
    pub async fn into_contextful_json_string(
        self,
        co: &GenCo,
    ) -> Result<(String, NixContext), ErrorKind> {
        enum Item {
            Value(Value),
            Byte(u8),
            Key(crate::NixString, Value, bool),
            ListElem(Value, bool),
        }

        #[inline]
        fn write_escaped_str(out: &mut Vec<u8>, s: &str) -> Result<(), ErrorKind> {
            let mut ser = serde_json::Serializer::with_formatter(
                out,
                NlohmannCompactFormatter(CompactFormatter),
            );
            s.serialize(&mut ser)
                .map_err(|e| ErrorKind::JsonError(e.to_string()))
        }

        let mut out = Vec::with_capacity(256);
        let mut context = NixContext::new();
        let mut stack: Vec<Item> = vec![Item::Value(self)];

        while let Some(item) = stack.pop() {
            match item {
                Item::Byte(b) => out.push(b),
                Item::ListElem(val, need_comma) => {
                    if need_comma {
                        out.push(b',');
                    }
                    stack.push(Item::Value(val));
                }
                Item::Key(k, v, need_comma) => {
                    if need_comma {
                        out.push(b',');
                    }
                    write_escaped_str(&mut out, k.to_str()?)?;
                    out.push(b':');
                    stack.push(Item::Value(v));
                }
                Item::Value(val) => {
                    let forced = generators::request_force(co, val).await;
                    match forced {
                        Value::Null => out.extend_from_slice(b"null"),
                        Value::Bool(true) => out.extend_from_slice(b"true"),
                        Value::Bool(false) => out.extend_from_slice(b"false"),
                        Value::Integer(i) => {
                            let mut ser = serde_json::Serializer::with_formatter(
                                &mut out,
                                NlohmannCompactFormatter(CompactFormatter),
                            );
                            i.serialize(&mut ser)
                                .map_err(|e| ErrorKind::JsonError(e.to_string()))?;
                        }
                        Value::Float(f) => {
                            let _ = to_value(f)?;
                            out.extend_from_slice(format_nlohmann_f64(f).as_bytes());
                        }
                        Value::String(s) => {
                            context.mimic(&s);
                            write_escaped_str(&mut out, s.to_str()?)?;
                        }
                        Value::Path(p) => {
                            let imported = generators::request_path_import(co, *p).await;
                            let path = imported.to_string_lossy().to_string();
                            write_escaped_str(&mut out, &path)?;
                            context = context.append(crate::NixContextElement::Plain(path));
                        }
                        Value::List(l) => {
                            out.push(b'[');
                            stack.push(Item::Byte(b']'));
                            let len = l.len();
                            for (i, elem) in l.into_iter().enumerate().rev() {
                                stack.push(Item::ListElem(elem, i != 0 && len > 1));
                            }
                        }
                        Value::Attrs(attrs) => {
                            if attrs.select("__toString").is_some() {
                                let span = generators::request_span(co).await;
                                match Value::Attrs(attrs)
                                    .coerce_to_string_(
                                        co,
                                        CoercionKind {
                                            strong: false,
                                            import_paths: false,
                                        },
                                        span,
                                    )
                                    .await?
                                {
                                    Value::Catchable(cek) => {
                                        return Err(ErrorKind::CatchableError(*cek));
                                    }
                                    Value::String(s) => {
                                        context.mimic(&s);
                                        write_escaped_str(&mut out, s.to_str()?)?;
                                        continue;
                                    }
                                    _ => {
                                        panic!("Value::coerce_to_string_() returned a non-string!")
                                    }
                                }
                            }
                            if let Some(out_path) = attrs.select("outPath") {
                                stack.push(Item::Value(out_path.clone()));
                                continue;
                            }
                            out.push(b'{');
                            stack.push(Item::Byte(b'}'));
                            let len = attrs.len();
                            for (i, (k, v)) in attrs.into_iter_sorted().enumerate().rev() {
                                stack.push(Item::Key(k, v, i != 0 && len > 1));
                            }
                        }
                        Value::Catchable(c) => return Err(ErrorKind::CatchableError(*c)),
                        val @ Value::Closure(_)
                        | val @ Value::Thunk(_)
                        | val @ Value::Builtin(_)
                        | val @ Value::AttrNotFound
                        | val @ Value::Blueprint(_)
                        | val @ Value::DeferredUpvalue(_)
                        | val @ Value::UnresolvedPath(_)
                        | val @ Value::FinaliseRequest(_) => {
                            return Err(ErrorKind::NotSerialisableToJson(val.type_of()));
                        }
                    }
                }
            }
        }

        let s = String::from_utf8(out).expect("serde_json outputs valid UTF-8");
        Ok((s, context))
    }
}

#[cfg(test)]
mod tests {
    use super::{format_nlohmann_f64, to_nix_json_string};

    #[test]
    fn nlohmann_float_formatting_matches_cpp_nix() {
        let cases = [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (1.5, "1.5"),
            (0.1, "0.1"),
            (1.0e-4, "0.0001"),
            (9.99999e-5, "9.99999e-05"),
            (1.0e-5, "1e-05"),
            (1.0e-6, "1e-06"),
            (100000.0, "100000.0"),
            (1000000.0, "1000000.0"),
            (1.0e14, "100000000000000.0"),
            (999999999999999.0, "999999999999999.0"),
            (123456789012345.0, "123456789012345.0"),
            (123456789012345.5, "123456789012345.5"),
            (1.0e15, "1e+15"),
            (1234567890123456.0, "1.234567890123456e+15"),
            (1.0e20, "1e+20"),
            (1.0e21, "1e+21"),
            (1.0e-300, "1e-300"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (-1.0e-5, "-1e-05"),
            (-1.0e15, "-1e+15"),
        ];
        for (val, expected) in cases {
            assert_eq!(format_nlohmann_f64(val), expected, "for value {val:?}");
            assert_eq!(to_nix_json_string(&val).unwrap(), expected);
        }
    }
}
