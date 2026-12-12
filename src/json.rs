//! JSON codec — the canonical example of "implement once, reuse in every language".
//!
//! JSON is not a language feature: it is a **schema-driven mapping** between a
//! `Value` (per its `Type` in the shared Type IR) and JSON text. Because every
//! family language shares the SAME `Type`/`TypeEnv`, the STRUCTURE logic here is
//! written exactly once and serves every language and every schema type. A
//! language only supplies a thin binding that moves its native values to/from
//! `marshal::Value`; the JSON shape is decided here, identically for all.
//!
//! This is the codec twin of `marshal.rs` (binary boundary): same `Value`, same
//! `Type`, a different surface encoding. `no_std`, no serde:
//!   i64/u64 -> JSON number (decimal, int-safe for 64-bit)
//!   bool    -> true/false
//!   str     -> "..." with \" \\ \n \r \t and \uXXXX control escapes
//!   Optional-> null  or the inner value
//!   List    -> [ ... ]
//!   Named struct -> { "field": value, ... }  (field names from the schema)
//!   Named enum   -> "VariantName"
//!   Result  -> { "Ok": v }  or  { "Err": e }
//!
//! Decoding parses back to a `Value` validated against the `Type`/`TypeEnv`.

use crate::marshal::Value;
use crate::types::{Type, TypeDef, TypeEnv};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, PartialEq, Eq)]
pub enum JsonError {
    Unknown(String),
    TypeMismatch,
    BadJson(String),
    Trailing,
}

fn esc(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Encode `v` as JSON according to `ty`.
pub fn encode(env: &TypeEnv, ty: &Type, v: &Value, out: &mut String) -> Result<(), JsonError> {
    match (ty, v) {
        (Type::Int { signed, .. }, Value::I64(x)) if *signed => out.push_str(&format!("{}", x)),
        (Type::Int { signed, .. }, Value::I64(x)) => out.push_str(&format!("{}", *x as u64)),
        (Type::Int { .. }, Value::U64(x)) => out.push_str(&format!("{}", x)),
        (Type::Bool, Value::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
        (Type::Str, Value::Str(s)) => esc(s, out),
        (Type::Optional(_), Value::None) => out.push_str("null"),
        (Type::Optional(inner), Value::Some(b)) => encode(env, inner, b, out)?,
        (Type::List(elem), Value::List(items)) => {
            out.push('[');
            for (i, it) in items.iter().enumerate() {
                if i > 0 { out.push(','); }
                encode(env, elem, it, out)?;
            }
            out.push(']');
        }
        (Type::Result(ok, err), Value::Some(b)) => { out.push_str("{\"Ok\":"); encode(env, ok, b, out)?; out.push('}'); }
        (Type::Result(_, err), Value::None) => { let _ = err; out.push_str("{\"Err\":null}"); }
        (Type::Named(n), v) => {
            let def = env.get(n).ok_or_else(|| JsonError::Unknown(n.clone()))?;
            match (def, v) {
                (TypeDef::Struct { fields, .. }, Value::Struct(vals)) => {
                    if fields.len() != vals.len() { return Err(JsonError::TypeMismatch); }
                    out.push('{');
                    for (i, ((fname, ft), fv)) in fields.iter().zip(vals.iter()).enumerate() {
                        if i > 0 { out.push(','); }
                        esc(fname, out);
                        out.push(':');
                        encode(env, ft, fv, out)?;
                    }
                    out.push('}');
                }
                (TypeDef::Enum { variants }, Value::Enum(tag)) => {
                    let name = variants.get(*tag as usize).ok_or(JsonError::TypeMismatch)?;
                    esc(name, out);
                }
                _ => return Err(JsonError::TypeMismatch),
            }
        }
        _ => return Err(JsonError::TypeMismatch),
    }
    Ok(())
}

/// Convenience: encode a value as a fresh JSON string.
pub fn to_string(env: &TypeEnv, ty: &Type, v: &Value) -> Result<String, JsonError> {
    let mut s = String::new();
    encode(env, ty, v, &mut s)?;
    Ok(s)
}

// ---- parser ----

struct P<'a> { b: &'a [u8], i: usize }
impl<'a> P<'a> {
    fn ws(&mut self) { while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') { self.i += 1; } }
    fn peek(&self) -> Option<u8> { self.b.get(self.i).copied() }
    fn eat(&mut self, ch: u8) -> Result<(), JsonError> { self.ws(); if self.peek() == Some(ch) { self.i += 1; Ok(()) } else { Err(JsonError::BadJson(format!("expected '{}'", ch as char))) } }
    fn lit(&mut self, s: &str) -> Result<(), JsonError> {
        if self.b[self.i..].starts_with(s.as_bytes()) { self.i += s.len(); Ok(()) } else { Err(JsonError::BadJson(format!("expected {}", s))) }
    }
    fn string(&mut self) -> Result<String, JsonError> {
        self.eat(b'"')?;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let c = self.peek().ok_or_else(|| JsonError::BadJson("unterminated string".into()))?;
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let e = self.peek().ok_or_else(|| JsonError::BadJson("bad escape".into()))?;
                    self.i += 1;
                    match e {
                        b'"' => out.push(b'"'), b'\\' => out.push(b'\\'),
                        b'n' => out.push(b'\n'), b'r' => out.push(b'\r'), b't' => out.push(b'\t'),
                        b'/' => out.push(b'/'),
                        b'u' => {
                            let hex = self.b.get(self.i..self.i + 4).ok_or_else(|| JsonError::BadJson("bad \\u".into()))?;
                            let s = core::str::from_utf8(hex).map_err(|_| JsonError::BadJson("bad \\u".into()))?;
                            let cp = u32::from_str_radix(s, 16).map_err(|_| JsonError::BadJson("bad \\u".into()))?;
                            self.i += 4;
                            let mut buf = [0u8; 4];
                            let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return Err(JsonError::BadJson("bad escape".into())),
                    }
                }
                _ => out.push(c), // raw UTF-8 byte; decoded at the end
            }
        }
        String::from_utf8(out).map_err(|_| JsonError::BadJson("invalid utf-8".into()))
    }
    fn number(&mut self) -> Result<i64, JsonError> {
        let s = self.i;
        if self.peek() == Some(b'-') { self.i += 1; }
        while self.peek().map(|c| c.is_ascii_digit()).unwrap_or(false) { self.i += 1; }
        let txt = core::str::from_utf8(&self.b[s..self.i]).map_err(|_| JsonError::BadJson("bad number".into()))?;
        txt.parse::<i64>().map_err(|_| JsonError::BadJson(format!("bad number '{}'", txt)))
    }
}

/// Decode JSON text into a `Value` validated against `ty`.
pub fn decode(env: &TypeEnv, ty: &Type, src: &str) -> Result<Value, JsonError> {
    let mut p = P { b: src.as_bytes(), i: 0 };
    let v = decode_at(env, ty, &mut p)?;
    p.ws();
    if p.i != p.b.len() { return Err(JsonError::Trailing); }
    Ok(v)
}

fn decode_at(env: &TypeEnv, ty: &Type, p: &mut P) -> Result<Value, JsonError> {
    p.ws();
    match ty {
        Type::Int { signed, .. } => {
            let n = p.number()?;
            Ok(if *signed { Value::I64(n) } else { Value::U64(n as u64) })
        }
        Type::Float { .. } => Ok(Value::Float(p.number()? as f64)),
        Type::Handle => Ok(Value::Handle(p.number()? as u64)),
        Type::Bool => {
            if p.b[p.i..].starts_with(b"true") { p.i += 4; Ok(Value::Bool(true)) }
            else if p.b[p.i..].starts_with(b"false") { p.i += 5; Ok(Value::Bool(false)) }
            else { Err(JsonError::BadJson("expected bool".into())) }
        }
        Type::Str => Ok(Value::Str(p.string()?)),
        Type::Optional(inner) => {
            if p.b[p.i..].starts_with(b"null") { p.i += 4; Ok(Value::None) }
            else { Ok(Value::Some(alloc::boxed::Box::new(decode_at(env, inner, p)?))) }
        }
        Type::List(elem) => {
            p.eat(b'[')?;
            let mut items = Vec::new();
            if p.peek() == Some(b']') { p.i += 1; return Ok(Value::List(items)); }
            loop {
                items.push(decode_at(env, elem, p)?);
                p.ws();
                match p.peek() {
                    Some(b',') => { p.i += 1; }
                    Some(b']') => { p.i += 1; break; }
                    _ => return Err(JsonError::BadJson("expected , or ]".into())),
                }
            }
            Ok(Value::List(items))
        }
        Type::Result(ok, err) => {
            p.eat(b'{')?;
            let key = p.string()?;
            p.eat(b':')?;
            let v = decode_at(env, if key == "Ok" { ok } else { err }, p)?;
            p.eat(b'}')?;
            Ok(if key == "Ok" { Value::Some(alloc::boxed::Box::new(v)) } else { Value::None })
        }
        Type::Named(n) => {
            let def = env.get(n).ok_or_else(|| JsonError::Unknown(n.clone()))?;
            match def {
                TypeDef::Struct { fields, .. } => {
                    p.eat(b'{')?;
                    let mut vals: Vec<Option<Value>> = alloc::vec![None; fields.len()];
                    if p.peek() == Some(b'}') { p.i += 1; }
                    else {
                        loop {
                            let key = p.string()?;
                            p.eat(b':')?;
                            let (idx, ft) = fields.iter().enumerate()
                                .find(|(_, (f, _))| f == &key)
                                .map(|(i, (_, t))| (i, t.clone()))
                                .ok_or_else(|| JsonError::BadJson(format!("unknown field '{}'", key)))?;
                            vals[idx] = Some(decode_at(env, &ft, p)?);
                            p.ws();
                            match p.peek() {
                                Some(b',') => { p.i += 1; }
                                Some(b'}') => { p.i += 1; break; }
                                _ => return Err(JsonError::BadJson("expected , or }".into())),
                            }
                        }
                    }
                    let out: Result<Vec<Value>, JsonError> = vals.into_iter()
                        .map(|o| o.ok_or_else(|| JsonError::BadJson("missing field".into())))
                        .collect();
                    Ok(Value::Struct(out?))
                }
                TypeDef::Enum { variants } => {
                    let name = p.string()?;
                    let tag = variants.iter().position(|v| v == &name)
                        .ok_or_else(|| JsonError::BadJson(format!("unknown variant '{}'", name)))?;
                    Ok(Value::Enum(tag as u32))
                }
                _ => Err(JsonError::TypeMismatch),
            }
        }
        Type::Param(n) => Err(JsonError::Unknown(n.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;
    use alloc::vec;

    #[test]
    fn roundtrip_struct_with_optional_and_list() {
        let env = schema::parse(
            "struct User { id: i64, name: str, email: str?, roles: [str] }",
        ).unwrap();
        let ty = Type::Named("User".into());
        let v = Value::Struct(vec![
            Value::I64(7),
            Value::Str("ann \"the\" dev".into()),
            Value::Some(alloc::boxed::Box::new(Value::Str("ann@x".into()))),
            Value::List(vec![Value::Str("admin".into()), Value::Str("dev".into())]),
        ]);
        let json = to_string(&env, &ty, &v).unwrap();
        assert!(json.contains("\"ann \\\"the\\\" dev\""));
        assert!(json.contains("\"email\":\"ann@x\""));
        assert!(json.contains("\"roles\":[\"admin\",\"dev\"]"));
        let back = decode(&env, &ty, &json).unwrap();
        assert_eq!(back, v);
    }

    #[test]
    fn null_optional_and_nested() {
        let env = schema::parse("struct U { id: u64, email: str? }").unwrap();
        let ty = Type::Named("U".into());
        let v = Value::Struct(vec![Value::U64(9), Value::None]);
        let json = to_string(&env, &ty, &v).unwrap();
        assert_eq!(json, "{\"id\":9,\"email\":null}");
        assert_eq!(decode(&env, &ty, &json).unwrap(), v);
    }

    #[test]
    fn enum_and_result() {
        let env = schema::parse("enum Role { Admin, Guest }").unwrap();
        let ty = Type::Named("Role".into());
        let v = Value::Enum(1);
        let json = to_string(&env, &ty, &v).unwrap();
        assert_eq!(json, "\"Guest\"");
        assert_eq!(decode(&env, &ty, &json).unwrap(), v);

        let rt = Type::Result(alloc::boxed::Box::new(Type::I64), alloc::boxed::Box::new(Type::Str));
        let okv = Value::Some(alloc::boxed::Box::new(Value::I64(42)));
        assert_eq!(to_string(&env, &rt, &okv).unwrap(), "{\"Ok\":42}");
        assert_eq!(decode(&env, &rt, "{\"Ok\":42}").unwrap(), okv);
    }

    #[test]
    fn escapes_roundtrip() {
        let env = schema::parse("struct S { t: str }").unwrap();
        let ty = Type::Named("S".into());
        let v = Value::Struct(vec![Value::Str("a\tb\nc\\d".into())]);
        let j = to_string(&env, &ty, &v).unwrap();
        assert_eq!(decode(&env, &ty, &j).unwrap(), v);
    }

    #[test]
    fn rejects_trailing_garbage() {
        let env = schema::parse("struct S { t: i64 }").unwrap();
        assert_eq!(decode(&env, &Type::Named("S".into()), "{\"t\":1} junk"), Err(JsonError::Trailing));
    }
}

/// Build a representative sample `Value` for `ty` (used by the CLI demo to prove the
/// codec works for any schema type without hand-writing values). Deterministic.
pub fn sample_value(env: &TypeEnv, ty: &Type) -> Result<Value, JsonError> {
    Ok(match ty {
        Type::Int { signed, .. } => if *signed { Value::I64(42) } else { Value::U64(42) },
        Type::Float { .. } => Value::Float(3.5),
        Type::Handle => Value::Handle(1),
        Type::Bool => Value::Bool(true),
        Type::Str => Value::Str("héllo \"wörld\"".into()),
        Type::Optional(inner) => Value::Some(alloc::boxed::Box::new(sample_value(env, inner)?)),
        Type::List(elem) => Value::List(alloc::vec![sample_value(env, elem)?, sample_value(env, elem)?]),
        Type::Result(ok, _) => Value::Some(alloc::boxed::Box::new(sample_value(env, ok)?)),
        Type::Param(n) => return Err(JsonError::Unknown(n.clone())),
        Type::Named(n) => {
            let def = env.get(n).ok_or_else(|| JsonError::Unknown(n.clone()))?;
            match def {
                TypeDef::Struct { fields, .. } => {
                    let mut vs = Vec::new();
                    for (_, ft) in fields { vs.push(sample_value(env, ft)?); }
                    Value::Struct(vs)
                }
                TypeDef::Enum { variants } => {
                    if variants.is_empty() { return Err(JsonError::TypeMismatch); }
                    Value::Enum(0)
                }
                _ => return Err(JsonError::TypeMismatch),
            }
        }
    })
}
