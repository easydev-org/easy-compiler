//! Schema language frontend — the *canonical type definition* surface.
//!
//! A small DSL for declaring the shared types once:
//!
//! ```text
//! struct User {
//!   id: i64,
//!   name: str,
//!   email: str?,            // optional (nullable)
//!   roles: [Role],          // list
//! }
//! enum Role { Admin, User }
//! ```
//!
//! Parsing produces a `types::TypeEnv`. Other language frontends (easy, a wire
//! DSL, ...) import this env instead of redefining types.

use crate::types::{Type, TypeDef, TypeEnv};
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, PartialEq, Debug)]
enum Tok {
    Struct, Enum, Ident(String), Colon, Comma, LBrace, RBrace, LBracket, RBracket, Question,
    I64, U64, Int(String), Bool, Str, Interface, Library, Arrow, Semi, LParen, RParen,
    Result, Async, Lt, Gt, Ref, Float(String), Handle,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b':' => { out.push(Tok::Colon); i += 1; }
            b',' => { out.push(Tok::Comma); i += 1; }
            b'{' => { out.push(Tok::LBrace); i += 1; }
            b'}' => { out.push(Tok::RBrace); i += 1; }
            b'[' => { out.push(Tok::LBracket); i += 1; }
            b']' => { out.push(Tok::RBracket); i += 1; }
            b'?' => { out.push(Tok::Question); i += 1; }
            b'<' => { out.push(Tok::Lt); i += 1; }
            b'>' => { out.push(Tok::Gt); i += 1; }
            b';' => { out.push(Tok::Semi); i += 1; }
            b'(' => { out.push(Tok::LParen); i += 1; }
            b')' => { out.push(Tok::RParen); i += 1; }
            b'-' if i + 1 < b.len() && b[i + 1] == b'>' => { out.push(Tok::Arrow); i += 2; }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                match w {
                    "struct" => out.push(Tok::Struct),
                    "enum" => out.push(Tok::Enum),
                    "interface" => out.push(Tok::Interface),
                    "library" => out.push(Tok::Library),
                    "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "usize" | "isize" | "size" | "uint" | "int" | "byte"
                        => out.push(Tok::Int(w.to_string())),
                    "f32" | "f64" => out.push(Tok::Float(w.to_string())),
                    "handle" => out.push(Tok::Handle),
                    "bool" => out.push(Tok::Bool),
                    "async" => out.push(Tok::Async),
                    "Result" => out.push(Tok::Result),
                    "ref" => out.push(Tok::Ref),
                    "str" => out.push(Tok::Str),
                    _ => out.push(Tok::Ident(w.to_string())),
                }
            }
            b'/' if i + 1 < b.len() && b[i + 1] == b'/' => {
                while i < b.len() && b[i] != b'\n' { i += 1; }
            }
            _ => return Err(alloc::format!("schema: unexpected byte 0x{:02x}", c)),
        }
    }
    Ok(out)
}

struct P { t: Vec<Tok>, i: usize }
impl P {
    fn peek(&self) -> Option<&Tok> { self.t.get(self.i) }
    fn eat(&mut self, want: &Tok) -> Result<(), String> {
        if self.peek() == Some(want) { self.i += 1; Ok(()) }
        else { Err(alloc::format!("schema: expected {:?}, got {:?}", want, self.peek())) }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.peek().cloned() {
            Some(Tok::Ident(s)) => { self.i += 1; Ok(s) }
            other => Err(alloc::format!("schema: expected ident, got {:?}", other)),
        }
    }
}

fn to_shared_int(t: crate::flint_ty::Ty) -> Type {
    match t { crate::flint_ty::Ty::Int { bits, signed } => Type::Int { bits, signed }, _ => Type::I64 }
}

fn parse_type(p: &mut P) -> Result<Type, String> {
    let base = match p.peek().cloned() {
        Some(Tok::Ref) => return Err(
            "schema: `ref T` is a language-internal memory construct and is not allowed in the IDL; \
             express links as `T?`, an id (u64), or an interface method".to_string()),
        Some(Tok::Int(name)) => { p.i += 1; crate::flint_ty::int_ty_from_name(&name).map(to_shared_int).unwrap_or(Type::I64) }
        Some(Tok::I64) => { p.i += 1; Type::I64 }
        Some(Tok::U64) => { p.i += 1; Type::U64 }
        Some(Tok::Bool) => { p.i += 1; Type::Bool }
        Some(Tok::Float(name)) => { p.i += 1; Type::Float { bits: if name == "f32" { 32 } else { 64 } } }
        Some(Tok::Handle) => { p.i += 1; Type::Handle }
        Some(Tok::Str) => { p.i += 1; Type::Str }
        Some(Tok::Result) => {
            p.i += 1;
            p.eat(&Tok::Lt)?;
            let ok = parse_type(p)?;
            p.eat(&Tok::Comma)?;
            let err = parse_type(p)?;
            p.eat(&Tok::Gt)?;
            Type::Result(Box::new(ok), Box::new(err))
        }
        Some(Tok::LBracket) => {
            p.i += 1;
            let inner = parse_type(p)?;
            p.eat(&Tok::RBracket)?;
            Type::List(Box::new(inner))
        }
        Some(Tok::Ident(n)) => {
            p.i += 1;
            // generic type application `Page<User>` / `Map<str, User>`: parse and
            // discard the arguments for the boundary IR (nominal head type).
            if let Some(Tok::Lt) = p.peek() {
                p.i += 1;
                let mut depth = 1;
                while depth > 0 {
                    match p.peek().cloned() {
                        Some(Tok::Lt) => { depth += 1; p.i += 1; }
                        Some(Tok::Gt) => { depth -= 1; p.i += 1; }
                        Some(_) => { p.i += 1; }
                        None => break,
                    }
                }
            }
            Type::Named(n)
        }
        other => return Err(alloc::format!("schema: expected type, got {:?}", other)),
    };
    // trailing '?' = optional
    if let Some(Tok::Question) = p.peek() {
        p.i += 1;
        Ok(Type::Optional(Box::new(base)))
    } else {
        Ok(base)
    }
}

/// Parse a schema source into declarations (applied onto `env`).
pub fn parse_into(src: &str, env: &mut TypeEnv) -> Result<(), String> {
    let toks = lex(src)?;
    let mut p = P { t: toks, i: 0 };
    while p.peek().is_some() {
        match p.peek().cloned() {
            Some(Tok::Struct) => {
                p.i += 1;
                let name = p.ident()?;
                // optional generic parameters: `struct Page<T, U>` (carried as
                // placeholders; instantiation is per-language).
                let mut _params: Vec<String> = Vec::new();
                if let Some(Tok::Lt) = p.peek() {
                    p.i += 1;
                    while p.peek() != Some(&Tok::Gt) {
                        _params.push(p.ident()?);
                        if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                    }
                    p.eat(&Tok::Gt)?;
                }
                if !_params.is_empty() { env.declare_generics(&_params); }
                // remember generic params to map `T` fields to Type::Param(T)
                let generic_set: alloc::collections::BTreeSet<String> = _params.iter().cloned().collect();
                p.eat(&Tok::LBrace)?;
                let mut fields = Vec::new();
                while p.peek() != Some(&Tok::RBrace) {
                    let f = p.ident()?;
                    p.eat(&Tok::Colon)?;
                    let mut ty = parse_type(&mut p)?;
                    if let crate::types::Type::Named(nm) = &ty {
                        if generic_set.contains(nm) { ty = crate::types::Type::Param(nm.clone()); }
                    }
                    fields.push((f, ty));
                    if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&Tok::RBrace)?;
                env.define(&name, TypeDef::Struct { params: _params.clone(), fields })
                    .map_err(|e| alloc::format!("schema: {:?}", e))?;
            }
            Some(Tok::Enum) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&Tok::LBrace)?;
                let mut variants = Vec::new();
                while p.peek() != Some(&Tok::RBrace) {
                    variants.push(p.ident()?);
                    if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&Tok::RBrace)?;
                env.define(&name, TypeDef::Enum { variants })
                    .map_err(|e| alloc::format!("schema: {:?}", e))?;
            }
            Some(Tok::Interface) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&Tok::LBrace)?;
                let mut methods = Vec::new();
                while p.peek() != Some(&Tok::RBrace) {
                    let is_async = if let Some(Tok::Async) = p.peek() { p.i += 1; true } else { false };
                    let mname = p.ident()?;
                    let _ = is_async;
                    p.eat(&Tok::LParen)?;
                    let mut params = Vec::new();
                    while p.peek() != Some(&Tok::RParen) {
                        let pn = p.ident()?;
                        p.eat(&Tok::Colon)?;
                        let pt = parse_type(&mut p)?;
                        params.push((pn, pt));
                        if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                    }
                    p.eat(&Tok::RParen)?;
                    let ret = if let Some(Tok::Arrow) = p.peek() {
                        p.i += 1;
                        Some(parse_type(&mut p)?)
                    } else { None };
                    if let Some(Tok::Semi) = p.peek() { p.i += 1; }
                    methods.push(crate::types::Method { name: mname, params, ret });
                }
                p.eat(&Tok::RBrace)?;
                env.define(&name, TypeDef::Interface { methods })
                    .map_err(|e| alloc::format!("schema: {:?}", e))?;
            }
            Some(Tok::Library) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&Tok::LBrace)?;
                let mut functions = Vec::new();
                while p.peek() != Some(&Tok::RBrace) {
                    let fname = p.ident()?;
                    p.eat(&Tok::LParen)?;
                    let mut params = Vec::new();
                    while p.peek() != Some(&Tok::RParen) {
                        let pn = p.ident()?;
                        p.eat(&Tok::Colon)?;
                        let pt = parse_type(&mut p)?;
                        params.push((pn, pt));
                        if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                    }
                    p.eat(&Tok::RParen)?;
                    let ret = if let Some(Tok::Arrow) = p.peek() { p.i += 1; Some(parse_type(&mut p)?) } else { None };
                    if let Some(Tok::Semi) = p.peek() { p.i += 1; }
                    functions.push(crate::types::ExternFn { name: fname, params, ret });
                }
                p.eat(&Tok::RBrace)?;
                env.define(&name, TypeDef::Library { functions })
                    .map_err(|e| alloc::format!("schema: {:?}", e))?;
            }
            other => return Err(alloc::format!("schema: expected struct/enum/interface/library, got {:?}", other)),
        }
    }
    Ok(())
}

/// Parse a standalone schema into a fresh env, then validate all references.
pub fn parse(src: &str) -> Result<TypeEnv, String> {
    let mut env = TypeEnv::new();
    parse_into(src, &mut env)?;
    env.validate().map_err(|e| alloc::format!("schema: {:?}", e))?;
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn parse_struct_and_enum() {
        let env = parse("struct User { id: i64, name: str } enum Role { Admin, User }").unwrap();
        assert!(env.get("User").is_some());
        assert!(env.get("Role").is_some());
        assert_eq!(env.names().count(), 2);
    }

    #[test]
    fn parse_optional_and_list() {
        let env = parse("struct U { email: str?, tags: [str] }").unwrap();
        match env.get("U").unwrap() {
            TypeDef::Struct { fields, .. } => {
                assert!(matches!(fields[0].1, Type::Optional(_)));
                assert!(matches!(fields[1].1, Type::List(_)));
            }
            _ => panic!("expected struct"),
        }
    }

    #[test]
    fn cross_reference_validates() {
        // Role used before defined in the same source.
        let env = parse("struct User { role: Role } enum Role { A }").unwrap();
        assert!(env.get("Role").is_some());
    }

    #[test]
    fn missing_ref_rejected() {
        assert!(parse("struct U { x: Missing }").is_err());
    }

    #[test]
    fn comments_ignored() {
        let env = parse("// a comment\nstruct U { a: i64 } // trailing").unwrap();
        assert!(env.get("U").is_some());
    }
}
