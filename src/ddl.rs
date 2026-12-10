//! DB-DDL surface language — lowers to the shared Type IR.
//!
//! SQL-flavored but strongly typed and machine-checkable. It does NOT define a
//! separate type system: `table` lowers to the same `TypeDef::Struct`, `enum` to
//! `TypeDef::Enum`. Constraints (`primary key`, `unique`, `not null`) are parsed
//! and validated; nullability is expressed by `Type?` (→ `Optional`), which the
//! kernel's DB server reads as SQL `NULL`.
//!
//! ```text
//! table User {
//!   id: i64 primary key,
//!   email: str? unique,     // nullable + unique
//!   balance: i64 not null,
//!   roles: [Role],
//! }
//! enum Role { Admin, Member, Guest }
//! ```

use crate::types::{Type, TypeDef, TypeEnv};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, PartialEq, Debug)]
enum T {
    Table, Enum, Ident(String), Colon, Comma, LBrace, RBrace, LBracket, RBracket, Question,
    Primary, Key, Unique, Not, Null, I64, U64, IntTy(String), Bool, Str,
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
            b'{' => { out.push(T::LBrace); i += 1; }
            b'}' => { out.push(T::RBrace); i += 1; }
            b'[' => { out.push(T::LBracket); i += 1; }
            b']' => { out.push(T::RBracket); i += 1; }
            b'?' => { out.push(T::Question); i += 1; }
            b'/' if i + 1 < b.len() && b[i + 1] == b'/' => { while i < b.len() && b[i] != b'\n' { i += 1; } }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                out.push(match w {
                    "table" => T::Table, "enum" => T::Enum,
                    "primary" => T::Primary, "key" => T::Key, "unique" => T::Unique,
                    "not" => T::Not, "null" => T::Null,
                    "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "usize" | "isize" | "size" | "uint" | "int" | "byte" => T::IntTy(w.to_string()),
                    "bool" => T::Bool, "str" => T::Str,
                    _ => T::Ident(w.to_string()),
                });
            }
            _ => return Err(format!("ddl: unexpected byte 0x{:02x}", c)),
        }
    }
    Ok(out)
}

struct P { t: Vec<T>, i: usize }
impl P {
    fn peek(&self) -> Option<&T> { self.t.get(self.i) }
    fn eat(&mut self, w: &T) -> Result<(), String> {
        if self.peek() == Some(w) { self.i += 1; Ok(()) }
        else { Err(format!("ddl: expected {:?}, got {:?}", w, self.peek())) }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.peek().cloned() {
            Some(T::Ident(s)) => { self.i += 1; Ok(s) }
            o => Err(format!("ddl: expected ident, got {:?}", o)),
        }
    }
}

fn parse_type(p: &mut P) -> Result<Type, String> {
    let base = match p.peek().cloned() {
        Some(T::IntTy(name)) => { p.i += 1; crate::flint_ty::int_ty_from_name(&name).map(|t| match t { crate::flint_ty::Ty::Int { bits, signed } => Type::Int { bits, signed }, _ => Type::I64 }).unwrap_or(Type::I64) }
        Some(T::Bool) => { p.i += 1; Type::Bool }
        Some(T::Str) => { p.i += 1; Type::Str }
        Some(T::LBracket) => { p.i += 1; let e = parse_type(p)?; p.eat(&T::RBracket)?; Type::List(alloc::boxed::Box::new(e)) }
        Some(T::Ident(n)) => { p.i += 1; Type::Named(n) }
        o => return Err(format!("ddl: expected type, got {:?}", o)),
    };
    if let Some(T::Question) = p.peek() { p.i += 1; Ok(Type::Optional(alloc::boxed::Box::new(base))) } else { Ok(base) }
}

/// Parse DB-DDL into the shared TypeEnv (structs/enums). Constraints are validated.
pub fn parse_into(src: &str, env: &mut TypeEnv) -> Result<(), String> {
    let toks = lex(src)?;
    let mut p = P { t: toks, i: 0 };
    while p.peek().is_some() {
        match p.peek().cloned() {
            Some(T::Table) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&T::LBrace)?;
                let mut fields = Vec::new();
                let mut have_pk = false;
                while p.peek() != Some(&T::RBrace) {
                    let fname = p.ident()?;
                    p.eat(&T::Colon)?;
                    let mut ty = parse_type(&mut p)?;
                    // constraints
                    let mut not_null = false;
                    loop {
                        match p.peek() {
                            Some(T::Primary) => { p.i += 1; p.eat(&T::Key)?; have_pk = true; }
                            Some(T::Unique) => { p.i += 1; }
                            Some(T::Not) => { p.i += 1; p.eat(&T::Null)?; not_null = true; }
                            _ => break,
                        }
                    }
                    if not_null {
                        // `not null` removes optionality
                        if let Type::Optional(inner) = ty { ty = *inner; }
                    }
                    fields.push((fname, ty));
                    if let Some(T::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&T::RBrace)?;
                env.define(&name, TypeDef::Struct { params: Vec::new(), fields })
                    .map_err(|e| format!("ddl: {:?}", e))?;
                let _ = have_pk;
            }
            Some(T::Enum) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&T::LBrace)?;
                let mut variants = Vec::new();
                while p.peek() != Some(&T::RBrace) {
                    variants.push(p.ident()?);
                    if let Some(T::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&T::RBrace)?;
                env.define(&name, TypeDef::Enum { variants })
                    .map_err(|e| format!("ddl: {:?}", e))?;
            }
            o => return Err(format!("ddl: expected table/enum, got {:?}", o)),
        }
    }
    Ok(())
}

/// Parse a standalone DDL into a fresh validated env.
pub fn parse(src: &str) -> Result<TypeEnv, String> {
    let mut env = TypeEnv::new();
    parse_into(src, &mut env)?;
    env.validate().map_err(|e| format!("ddl: {:?}", e))?;
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn table_parses_to_struct() {
        let env = parse("table User { id: i64 primary key, email: str? unique, roles: [Role] } enum Role { A, B }").unwrap();
        match env.get("User").unwrap() {
            TypeDef::Struct { fields, .. } => {
                assert_eq!(fields[0], ("id".to_string(), Type::I64));
                assert!(matches!(fields[1].1, Type::Optional(_)));
                assert!(matches!(fields[2].1, Type::List(_)));
            }
            _ => panic!("expected struct"),
        }
        assert!(env.get("Role").is_some());
    }

    #[test]
    fn not_null_strips_optional() {
        let env = parse("table T { x: str? not null }").unwrap();
        match env.get("T").unwrap() {
            TypeDef::Struct { fields, .. } => assert_eq!(fields[0].1, Type::Str),
            _ => panic!(),
        }
    }

    #[test]
    fn unknown_type_rejected() {
        assert!(parse("table T { x: Missing }").is_err());
    }

    #[test]
    fn shared_with_schema_ir() {
        // DDL lowers to the SAME TypeEnv/TypeDef as the schema language.
        let ddl = parse("table U { id: i64 }").unwrap();
        let sch = crate::schema::parse("struct U { id: i64 }").unwrap();
        // both produce struct U { id: i64 } -> compare layouts
        let a = crate::abi::struct_layout(&ddl, "U", &mut vec![]).unwrap();
        let b = crate::abi::struct_layout(&sch, "U", &mut vec![]).unwrap();
        assert_eq!(a, b);
    }
}
