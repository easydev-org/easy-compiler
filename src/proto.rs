//! Web-protocol surface language — lowers to the shared Type IR.
//!
//! Protobuf-flavored: `message` (→ struct), `service` (→ interface), `enum`,
//! `repeated T` (→ List), optional `T?`. Field numbers are accepted (`= N`) for
//! wire-compatibility and ignored in the type IR (the marshal codec is
//! position-based for the prototype; tags can drive field-numbered encoding
//! later). `oneof` lowers to an enum of the alternative names.
//!
//! ```text
//! message User {
//!   id: i64 = 1,
//!   name: str = 2,
//!   email: str? = 3,
//!   repeated roles: [Role] = 4,
//! }
//! enum Role { Admin, Member }
//! service Kv {
//!   get(key: str) -> str?;
//!   put(key: str, val: str) -> bool;
//! }
//! ```

use crate::types::{Method, Type, TypeDef, TypeEnv};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, PartialEq, Debug)]
enum T {
    Message, Service, Enum, Repeated, Oneof, Ident(String), Colon, Comma, Semi,
    LBrace, RBrace, LBracket, RBracket, LParen, RParen, Question, Arrow, Eq, Int(u32),
    I64, U64, IntTy(String), Bool, Str,
}

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b':' => { out.push(T::Colon); i += 1; }
            b',' => { out.push(T::Comma); i += 1; }
            b';' => { out.push(T::Semi); i += 1; }
            b'{' => { out.push(T::LBrace); i += 1; }
            b'}' => { out.push(T::RBrace); i += 1; }
            b'[' => { out.push(T::LBracket); i += 1; }
            b']' => { out.push(T::RBracket); i += 1; }
            b'?' => { out.push(T::Question); i += 1; }
            b'=' => { out.push(T::Eq); i += 1; }
            b'(' => { out.push(T::LParen); i += 1; }
            b')' => { out.push(T::RParen); i += 1; }
            b'-' if i + 1 < b.len() && b[i + 1] == b'>' => { out.push(T::Arrow); i += 2; }
            b'0'..=b'9' => {
                let s = i;
                while i < b.len() && b[i].is_ascii_digit() { i += 1; }
                out.push(T::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().map_err(|_| "proto: bad int".to_string())?));
            }
            b'/' if i + 1 < b.len() && b[i + 1] == b'/' => { while i < b.len() && b[i] != b'\n' { i += 1; } }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                out.push(match w {
                    "message" => T::Message, "service" => T::Service, "enum" => T::Enum,
                    "repeated" => T::Repeated, "oneof" => T::Oneof,
                    "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "usize" | "isize" | "size" | "uint" | "int" | "byte" => T::IntTy(w.to_string()),
                    "bool" => T::Bool, "str" => T::Str,
                    _ => T::Ident(w.to_string()),
                });
            }
            _ => return Err(format!("proto: unexpected byte 0x{:02x}", c)),
        }
    }
    Ok(out)
}

struct P { t: Vec<T>, i: usize }
impl P {
    fn peek(&self) -> Option<&T> { self.t.get(self.i) }
    fn eat(&mut self, w: &T) -> Result<(), String> {
        if self.peek() == Some(w) { self.i += 1; Ok(()) }
        else { Err(format!("proto: expected {:?}, got {:?}", w, self.peek())) }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.peek().cloned() {
            Some(T::Ident(s)) => { self.i += 1; Ok(s) }
            o => Err(format!("proto: expected ident, got {:?}", o)),
        }
    }
    fn skip_tag(&mut self) {
        if let Some(T::Eq) = self.peek() {
            self.i += 1;
            if let Some(T::Int(_)) = self.peek() { self.i += 1; }
        }
    }
}

fn parse_type(p: &mut P) -> Result<Type, String> {
    let repeated = if let Some(T::Repeated) = p.peek() { p.i += 1; true } else { false };
    let base = match p.peek().cloned() {
        Some(T::IntTy(name)) => { p.i += 1; crate::flint_ty::int_ty_from_name(&name).map(|t| match t { crate::flint_ty::Ty::Int { bits, signed } => Type::Int { bits, signed }, _ => Type::I64 }).unwrap_or(Type::I64) }
        Some(T::Bool) => { p.i += 1; Type::Bool }
        Some(T::Str) => { p.i += 1; Type::Str }
        Some(T::LBracket) => { p.i += 1; let e = parse_type(p)?; p.eat(&T::RBracket)?; return Ok(Type::List(alloc::boxed::Box::new(e))); }
        Some(T::Ident(n)) => { p.i += 1; Type::Named(n) }
        o => return Err(format!("proto: expected type, got {:?}", o)),
    };
    let t = if let Some(T::Question) = p.peek() { p.i += 1; Type::Optional(alloc::boxed::Box::new(base)) } else { base };
    if repeated { Ok(Type::List(alloc::boxed::Box::new(t))) } else { Ok(t) }
}

/// Parse proto surface into the shared TypeEnv.
pub fn parse_into(src: &str, env: &mut TypeEnv) -> Result<(), String> {
    let toks = lex(src)?;
    let mut p = P { t: toks, i: 0 };
    while p.peek().is_some() {
        match p.peek().cloned() {
            Some(T::Message) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&T::LBrace)?;
                let mut fields = Vec::new();
                while p.peek() != Some(&T::RBrace) {
                    if let Some(T::Oneof) = p.peek() {
                        // oneof -> enum of alternative names (payloads later)
                        p.i += 1;
                        p.eat(&T::LBrace)?;
                        let mut variants = Vec::new();
                        while p.peek() != Some(&T::RBrace) {
                            let vn = p.ident()?;
                            p.eat(&T::Colon)?;
                            let _vt = parse_type(&mut p)?;
                            p.skip_tag();
                            variants.push(vn);
                            if let Some(T::Comma) = p.peek() { p.i += 1; }
                        }
                        p.eat(&T::RBrace)?;
                        let ename = format!("{}_{}Oneof", name, fields.len());
                        env.define(&ename, TypeDef::Enum { variants })
                            .map_err(|e| format!("proto: {:?}", e))?;
                        fields.push((format!("oneof_{}", fields.len()), Type::Named(ename)));
                        continue;
                    }
                    let fname = p.ident()?;
                    p.eat(&T::Colon)?;
                    let ty = parse_type(&mut p)?;
                    p.skip_tag();
                    fields.push((fname, ty));
                    if let Some(T::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&T::RBrace)?;
                env.define(&name, TypeDef::Struct { params: Vec::new(), fields }).map_err(|e| format!("proto: {:?}", e))?;
            }
            Some(T::Enum) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&T::LBrace)?;
                let mut variants = Vec::new();
                while p.peek() != Some(&T::RBrace) {
                    variants.push(p.ident()?);
                    p.skip_tag();
                    if let Some(T::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&T::RBrace)?;
                env.define(&name, TypeDef::Enum { variants }).map_err(|e| format!("proto: {:?}", e))?;
            }
            Some(T::Service) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&T::LBrace)?;
                let mut methods = Vec::new();
                while p.peek() != Some(&T::RBrace) {
                    let mname = p.ident()?;
                    p.eat(&T::LParen)?;
                    let mut params = Vec::new();
                    while p.peek() != Some(&T::RParen) {
                        let pn = p.ident()?;
                        p.eat(&T::Colon)?;
                        let pt = parse_type(&mut p)?;
                        params.push((pn, pt));
                        if let Some(T::Comma) = p.peek() { p.i += 1; }
                    }
                    p.eat(&T::RParen)?;
                    let ret = if let Some(T::Arrow) = p.peek() { p.i += 1; Some(parse_type(&mut p)?) } else { None };
                    if let Some(T::Semi) = p.peek() { p.i += 1; }
                    methods.push(crate::types::Method { name: mname, params, ret });
                }
                p.eat(&T::RBrace)?;
                env.define(&name, TypeDef::Interface { methods }).map_err(|e| format!("proto: {:?}", e))?;
            }
            o => return Err(format!("proto: expected message/enum/service, got {:?}", o)),
        }
    }
    Ok(())
}

pub fn parse(src: &str) -> Result<TypeEnv, String> {
    let mut env = TypeEnv::new();
    parse_into(src, &mut env)?;
    env.validate().map_err(|e| format!("proto: {:?}", e))?;
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn message_to_struct_with_tags() {
        let env = parse("message User { id: i64 = 1, name: str = 2, email: str? = 3 }").unwrap();
        match env.get("User").unwrap() {
            TypeDef::Struct { fields, .. } => {
                assert_eq!(fields[0], ("id".to_string(), Type::I64));
                assert_eq!(fields[1], ("name".to_string(), Type::Str));
                assert!(matches!(fields[2].1, Type::Optional(_)));
            }
            _ => panic!(),
        }
    }

    #[test]
    fn repeated_is_list() {
        let env = parse("message M { xs: repeated i64 = 1 }").unwrap();
        match env.get("M").unwrap() {
            TypeDef::Struct { fields, .. } => assert!(matches!(fields[0].1, Type::List(_))),
            _ => panic!(),
        }
    }

    #[test]
    fn oneof_to_enum() {
        let env = parse("message M { oneof { email: str, phone: str } }").unwrap();
        // a generated enum exists and the field refers to it
        match env.get("M").unwrap() {
            TypeDef::Struct { fields, .. } => match &fields[0].1 {
                Type::Named(n) => assert!(matches!(env.get(n), Some(TypeDef::Enum { .. }))),
                _ => panic!("oneof field should be a named enum"),
            },
            _ => panic!(),
        }
    }

    #[test]
    fn proto_and_schema_agree_on_layout() {
        // The same logical type via proto vs schema lowers to identical layout.
        let pr = parse("message U { id: i64 = 1, name: str = 2 }").unwrap();
        let sc = crate::schema::parse("struct U { id: i64, name: str }").unwrap();
        let a = crate::abi::struct_layout(&pr, "U", &mut vec![]).unwrap();
        let b = crate::abi::struct_layout(&sc, "U", &mut vec![]).unwrap();
        assert_eq!(a, b);
    }
}
