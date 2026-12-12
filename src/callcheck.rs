//! Call-site type checking for cross-interface calls.
//!
//! Once a variable is bound to an interface type (`let store: KvStore;`), a call
//! `store.get("k")` must be checked against the interface's method table: the
//! method exists, the argument count matches, and each argument's type is
//! compatible with the declared parameter type. This is what makes a call to
//! *another language's server* look and type-check like an ordinary call — the
//! language-specific compiler consumes the neutral manifest and performs this
//! check at compile time.
//!
//! Argument expressions here are limited to literals (int/string/bool) and the
//! variable names of nullable/struct bindings is out of scope for the prototype;
//! the goal is to demonstrate the *checking*, not a full expression type system.

use crate::types::{Method, Type, TypeDef, TypeEnv};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
enum Tk { Ident(String), Dot, LParen, RParen, Comma, Int(i64), StrLit(String), True, False }

fn lex(src: &str) -> Result<Vec<Tk>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'.' => { out.push(Tk::Dot); i += 1; }
            b'(' => { out.push(Tk::LParen); i += 1; }
            b')' => { out.push(Tk::RParen); i += 1; }
            b',' => { out.push(Tk::Comma); i += 1; }
            b'"' => {
                i += 1; let s = i;
                while i < b.len() && b[i] != b'"' { i += 1; }
                if i >= b.len() { return Err("callcheck: unterminated string".into()); }
                out.push(Tk::StrLit(core::str::from_utf8(&b[s..i]).unwrap().into()));
                i += 1;
            }
            b'0'..=b'9' => {
                let s = i;
                while i < b.len() && b[i].is_ascii_digit() { i += 1; }
                out.push(Tk::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().map_err(|_| "callcheck: bad int".to_string())?));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                out.push(match w { "true" => Tk::True, "false" => Tk::False, _ => Tk::Ident(w.into()) });
            }
            _ => { i += 1; } // ignore other punctuation
        }
    }
    Ok(out)
}

/// A parsed call: `<recv>.<method>(args...)`.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub recv: String,
    pub method: String,
    pub args: Vec<ArgLit>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ArgLit { Int(i64), Str(String), Bool(bool) }

impl ArgLit {
    fn ty(&self) -> Type {
        match self {
            ArgLit::Int(_) => Type::I64,
            ArgLit::Str(_) => Type::Str,
            ArgLit::Bool(_) => Type::Bool,
        }
    }
}

/// Extract `recv.method(arg, ...)` calls (literal args only).
pub fn scan_calls(src: &str) -> Result<Vec<Call>, String> {
    let t = lex(src)?;
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        // pattern: Ident Dot Ident LParen [args] RParen
        if let (Some(Tk::Ident(recv)), Some(Tk::Dot), Some(Tk::Ident(method))) =
            (t.get(i), t.get(i + 1), t.get(i + 2))
        {
            if let Some(Tk::LParen) = t.get(i + 3) {
                let mut j = i + 4;
                let mut args = Vec::new();
                while j < t.len() {
                    match &t[j] {
                        Tk::Int(v) => { args.push(ArgLit::Int(*v)); j += 1; }
                        Tk::StrLit(s) => { args.push(ArgLit::Str(s.clone())); j += 1; }
                        Tk::True => { args.push(ArgLit::Bool(true)); j += 1; }
                        Tk::False => { args.push(ArgLit::Bool(false)); j += 1; }
                        Tk::Comma => { j += 1; }
                        Tk::RParen => { j += 1; break; }
                        _ => return Err(format!("callcheck: unexpected arg token {:?}", t[j])),
                    }
                }
                out.push(Call { recv: recv.clone(), method: method.clone(), args });
                i = j;
                continue;
            }
        }
        i += 1;
    }
    Ok(out)
}

#[derive(Debug, PartialEq, Eq)]
pub enum CallError {
    NoSuchReceiver(String),
    NotAnInterface(String),
    NoSuchMethod(String, String),
    ArgCount { method: String, want: usize, got: usize },
    ArgType { method: String, idx: usize, want: String, got: String },
}

fn tname(t: &Type) -> String {
    match t {
        Type::Int { bits, signed } => alloc::format!("{}{}", if *signed {"i"} else {"u"}, bits),
        Type::Float { bits } => alloc::format!("f{}", bits), Type::Handle => "handle".into(), Type::Bool => "bool".into(),
        Type::Str => "str".into(), Type::Named(n) => n.clone(),
        Type::Optional(_) => "optional".into(), Type::List(_) => "list".into(),
        Type::Result(ok, err) => alloc::format!("Result<{},{}>", tname(ok), tname(err)),
        Type::Param(n) => n.clone(),
    }
}

/// Type-check all calls in `src`. `bindings` maps a variable name to the
/// interface type it was declared as (`let store: KvStore`).
pub fn check_calls(env: &TypeEnv, bindings: &[(String, String)], src: &str) -> Result<Vec<Call>, CallError> {
    let calls = scan_calls(src).map_err(|e| CallError::NoSuchReceiver(e))?;
    for c in &calls {
        // find the interface bound to the receiver
        let iface = bindings.iter().find(|(n, _)| *n == c.recv)
            .map(|(_, i)| i.clone())
            .ok_or_else(|| CallError::NoSuchReceiver(c.recv.clone()))?;
        let methods: &[Method] = match env.get(&iface) {
            Some(TypeDef::Interface { methods }) => methods,
            _ => return Err(CallError::NotAnInterface(iface)),
        };
        let m = methods.iter().find(|m| m.name == c.method)
            .ok_or_else(|| CallError::NoSuchMethod(iface.clone(), c.method.clone()))?;
        if m.params.len() != c.args.len() {
            return Err(CallError::ArgCount { method: c.method.clone(), want: m.params.len(), got: c.args.len() });
        }
        for (idx, ((_, pt), a)) in m.params.iter().zip(c.args.iter()).enumerate() {
            // literal arg type must equal the declared param type (strict for now)
            if a.ty() != *pt {
                return Err(CallError::ArgType {
                    method: c.method.clone(), idx,
                    want: tname(pt), got: tname(&a.ty()),
                });
            }
        }
    }
    Ok(calls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use crate::schema;

    fn kv() -> TypeEnv {
        schema::parse("interface KvStore { get(key: str) -> str?; put(key: str, val: str) -> bool; clear() -> bool; }").unwrap()
    }

    #[test]
    fn valid_calls_typecheck() {
        let env = kv();
        let binds = vec![("store".to_string(), "KvStore".to_string())];
        let src = r#"
            let r = store.get("k");
            store.put("k", "v");
            store.clear();
        "#;
        let calls = check_calls(&env, &binds, src).unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].method, "get");
        assert_eq!(calls[1].args.len(), 2);
    }

    #[test]
    fn wrong_argument_count() {
        let env = kv();
        let binds = vec![("s".to_string(), "KvStore".to_string())];
        assert!(matches!(
            check_calls(&env, &binds, r#"s.put("only-one");"#),
            Err(CallError::ArgCount { .. })
        ));
    }

    #[test]
    fn wrong_argument_type() {
        let env = kv();
        let binds = vec![("s".to_string(), "KvStore".to_string())];
        // put(key:str, val:str) but we pass an int
        assert!(matches!(
            check_calls(&env, &binds, r#"s.put(5, "v");"#),
            Err(CallError::ArgType { idx: 0, .. })
        ));
    }

    #[test]
    fn unknown_method_and_receiver() {
        let env = kv();
        let binds = vec![("s".to_string(), "KvStore".to_string())];
        assert!(matches!(check_calls(&env, &binds, r#"s.nope();"#), Err(CallError::NoSuchMethod(_, _))));
        assert!(matches!(check_calls(&env, &binds, r#"x.get("k");"#), Err(CallError::NoSuchReceiver(_))));
    }
}
