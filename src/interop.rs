//! Cross-language interop: an `easy` unit *imports* a schema's `TypeEnv` and its
//! type annotations are checked against those shared types — no redefinition, no
//! codegen step.
//!
//! Minimal but real demonstration of the multi-language goal:
//!   * a schema (`schema::parse`) declares types ONCE,
//!   * Flint source uses `let <name>: <Type>` where `<Type>` names a schema type,
//!   * `check_program` resolves every annotation through the imported `TypeEnv`
//!     and reports unknown/undefined types.
//!
//! This is checked at compile time by the Flint frontend, using the very same
//! `types::Type` IR the schema lowers to — the shared type source of truth.

use crate::types::{Type, TypeEnv};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A `let name: Type` annotation found in Flint source.
#[derive(Clone, Debug, PartialEq)]
pub struct LetAnn {
    pub name: String,
    pub ty: Type,
}

/// Extract `let ident : Type ;` annotations from Flint source. A tiny, dedicated
/// scanner (the full expression parser is separate; this focuses on the
/// cross-language type surface).
pub fn scan_lets(src: &str) -> Result<Vec<LetAnn>, String> {
    let toks = lex_for_types(src)?;
    let mut out = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if let Tok2::Let = toks[i] {
            i += 1;
            let name = match toks.get(i) {
                Some(Tok2::Ident(s)) => { i += 1; s.clone() }
                _ => return Err("interop: expected name after 'let'".to_string()),
            };
            match toks.get(i) {
                Some(Tok2::Colon) => i += 1,
                _ => return Err("interop: expected ':' in let annotation".to_string()),
            }
            let (ty, ni) = parse_type_toks(&toks, i)?;
            i = ni;
            // optional trailing ';'
            if let Some(Tok2::Semi) = toks.get(i) { i += 1; }
            out.push(LetAnn { name, ty });
        } else {
            i += 1;
        }
    }
    Ok(out)
}

/// Type-check Flint source against an imported `TypeEnv`: every `let` annotation's
/// named types must resolve. Returns the resolved annotations on success.
pub fn check_program(src: &str, env: &TypeEnv) -> Result<Vec<LetAnn>, String> {
    let lets = scan_lets(src)?;
    for l in &lets {
        env.check_type(&l.ty)
            .map_err(|e| alloc::format!("interop: let {}: {:?}", l.name, e))?;
    }
    Ok(lets)
}

// ---- small tokenizer for the interop surface ----
#[derive(Clone, PartialEq, Debug)]
enum Tok2 {
    Let, Semi, Ident(String), Colon, LBracket, RBracket, Question, I64, U64, Bool, Str,
}

fn lex_for_types(src: &str) -> Result<Vec<Tok2>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b';' => { out.push(Tok2::Semi); i += 1; }
            b':' => { out.push(Tok2::Colon); i += 1; }
            b'[' => { out.push(Tok2::LBracket); i += 1; }
            b']' => { out.push(Tok2::RBracket); i += 1; }
            b'?' => { out.push(Tok2::Question); i += 1; }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                out.push(match w {
                    "let" => Tok2::Let,
                    "i64" => Tok2::I64,
                    "u64" => Tok2::U64,
                    "bool" => Tok2::Bool,
                    "str" => Tok2::Str,
                    _ => Tok2::Ident(w.to_string()),
                });
            }
            _ => { i += 1; } // ignore other punctuation (exprs) for this focused scan
        }
    }
    Ok(out)
}

fn parse_type_toks(t: &[Tok2], mut i: usize) -> Result<(Type, usize), String> {
    use alloc::boxed::Box;
    let base = match t.get(i) {
        Some(Tok2::I64) => { i += 1; Type::I64 }
        Some(Tok2::U64) => { i += 1; Type::U64 }
        Some(Tok2::Bool) => { i += 1; Type::Bool }
        Some(Tok2::Str) => { i += 1; Type::Str }
        Some(Tok2::LBracket) => {
            i += 1;
            let (inner, ni) = parse_type_toks(t, i)?;
            i = ni;
            match t.get(i) { Some(Tok2::RBracket) => i += 1, _ => return Err("interop: expected ']'".to_string()) }
            Type::List(Box::new(inner))
        }
        Some(Tok2::Ident(n)) => { i += 1; Type::Named(n.clone()) }
        other => return Err(alloc::format!("interop: expected type, got {:?}", other)),
    };
    if let Some(Tok2::Question) = t.get(i) {
        i += 1;
        Ok((Type::Optional(Box::new(base)), i))
    } else {
        Ok((base, i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use crate::schema;

    #[test]
    fn imports_schema_types_into_easy() {
        // 1) a schema defines types once
        let env = schema::parse("struct User { id: i64, email: str? } enum Role { Admin, User }").unwrap();

        // 2) easy code 'imports' them by using the names in let annotations
        let src = "
            let u: User;
            let r: Role;
            let xs: [User];
        ";
        let lets = check_program(src, &env).unwrap();
        assert_eq!(lets.len(), 3);
        assert_eq!(lets[0].ty, Type::Named("User".into()));
        assert_eq!(lets[1].ty, Type::Named("Role".into()));
        assert!(matches!(lets[2].ty, Type::List(_)));
    }

    #[test]
    fn rejects_undefined_schema_type() {
        let env = schema::parse("struct User { id: i64 }").unwrap();
        let src = "let x: Order;"; // Order not in schema
        let err = check_program(src, &env).unwrap_err();
        assert!(err.contains("Order"), "err={}", err);
    }

    #[test]
    fn shared_type_is_single_source_of_truth() {
        // If the schema changes the shape, easy code referencing it still
        // type-checks against the SAME env; nothing is redefined in easy.
        let env = schema::parse("struct Account { balance: i64, owner: str }").unwrap();
        let src = "let a: Account; let b: Account?;";
        assert!(check_program(src, &env).is_ok());
    }
}
