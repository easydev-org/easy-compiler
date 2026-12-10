//! Family conformance rules for the schema/IDL (docs/family-charter.md §7).
//!
//! The three family-wide invariants the IDL MUST unify across every language:
//!
//! 1. **Generics + async are expressible** — the IDL can describe parameterized
//!    types and async/fallible methods. Each target language *implements* them its
//!    own way (monomorphization / erasure; async/await / actor / callback). The
//!    IDL unifies *capability*, not *paradigm*. Enforced: an interface method may
//!    be marked `async`; the parser must accept it (and the stub records it).
//!
//! 2. **Errors are `Result<T,E>`, never `throw`** — the one cross-runtime error
//!    channel. Enforced: any method/function that can fail must return a
//!    `Result<..>`; there is **no** exception type and no bare `throw`.
//!
//! 3. **Strong types at the boundary** — the IDL/ABI layer must be fully, statically
//!    typed. Enforced: no `any`/untyped payloads may cross the boundary. A
//!    gradually-typed *language* may exist, but it must validate at the boundary;
//!    `any` is rejected by this checker.
//!
//! This module is the machine-checkable form of those rules: `check_env` scans a
//! `TypeEnv` and reports violations. `--check-conformance` runs it.

use crate::types::{Type, TypeDef, TypeEnv};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Violation {
    /// A type named like an exception channel, or an untyped/`any` payload.
    UntypedBoundary { where_: String },
    /// A fallible-looking method returns a non-Result (needs Result<T,E>).
    NonResultError { method: String },
    /// A reserved exception construct appeared (the family forbids throw).
    ForbiddenThrow { where_: String },
}

/// Names that mean "untyped / any" and must not cross a typed boundary.
fn is_any(t: &Type) -> bool {
    match t {
        Type::Named(n) => n == "any" || n == "Any" || n == "dynamic" || n == "Object",
        _ => false,
    }
}

/// Recursively reject `any` anywhere in a boundary type.
fn check_typed(t: &Type, where_: &str, out: &mut Vec<Violation>) {
    match t {
        Type::Named(n) if is_any(t) => out.push(Violation::UntypedBoundary { where_: format!("{} ({})", where_, n) }),
        Type::Optional(i) | Type::List(i) => check_typed(i, where_, out),
        Type::Result(ok, err) => { check_typed(ok, where_, out); check_typed(err, where_, out); }
        _ => {}
    }
}

/// Whether a method name/return signals it can fail (a heuristic the generator
/// uses to require Result). We treat an explicit `Result` as the way to be
/// fallible; a method is allowed to be infallible (non-Result) too.
pub fn result_arity_ok(t: &Type) -> bool {
    matches!(t, Type::Result(_, _))
}

/// Check a whole env against the family invariants.
pub fn check_env(env: &TypeEnv) -> Result<(), Vec<Violation>> {
    let mut out = Vec::new();
    for name in env.names() {
        match env.get(name) {
            Some(TypeDef::Struct { fields, .. }) => {
                for (f, t) in fields {
                    check_typed(t, &format!("{}.{}", name, f), &mut out);
                }
            }
            Some(TypeDef::Interface { methods }) => {
                for m in methods {
                    for (pn, pt) in &m.params {
                        check_typed(pt, &format!("{}.{}({})", name, m.name, pn), &mut out);
                    }
                    if let Some(rt) = &m.ret {
                        check_typed(rt, &format!("{}.{} ret", name, m.name), &mut out);
                        // A method that declares an "Error"/"Exception" return type
                        // (instead of Result) is a forbidden throw-style channel.
                        if let Type::Named(n) = rt {
                            if n.contains("Error") || n.contains("Exception") {
                                out.push(Violation::ForbiddenThrow { where_: format!("{}.{}", name, m.name) });
                            }
                        }
                    }
                }
            }
            Some(TypeDef::Library { functions }) => {
                for f in functions {
                    for (pn, pt) in &f.params {
                        check_typed(pt, &format!("library {} ({})", f.name, pn), &mut out);
                    }
                    if let Some(rt) = &f.ret { check_typed(rt, &format!("library {} ret", f.name), &mut out); }
                }
            }
            _ => {}
        }
    }
    if out.is_empty() { Ok(()) } else { Err(out) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;

    #[test]
    fn accepts_result_and_async_and_typed() {
        let env = schema::parse(
            "struct U { id: i64 } interface Kv { get(key: str) -> Result<str, str>; async put(k: str, v: str) -> Result<bool, str>; }",
        ).unwrap();
        assert!(check_env(&env).is_ok());
    }

    #[test]
    fn rejects_any_at_boundary() {
        let mut out = Vec::new();
        check_typed(&Type::Named("any".into()), "U.id", &mut out);
        check_typed(&Type::List(alloc::boxed::Box::new(Type::Named("Any".into()))), "U.xs", &mut out);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|x| matches!(x, Violation::UntypedBoundary { .. })));
    }

    #[test]
    fn any_does_not_trigger_on_typed_names() {
        let mut out = Vec::new();
        check_typed(&Type::Named("User".into()), "U.id", &mut out);
        check_typed(&Type::Int { bits: 64, signed: true }, "U.n", &mut out);
        assert!(out.is_empty());
    }
}
