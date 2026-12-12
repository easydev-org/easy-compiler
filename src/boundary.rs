//! Boundary closure — the single-source-of-truth rule for types.
//!
//! Charter (`docs/family-charter.md` §8): a type that crosses a language boundary
//! (appears in an `export fn` signature, an interface method, a module interface)
//! MUST be defined ONCE in the schema IDL. Languages keep the ability to define
//! *private implementation* structs, but those may not leak into a public boundary.
//!
//! This module:
//!   1. **injects** schema `struct`s into a Flint program (so the type is used, not
//!      re-declared locally) — and rejects a local redefinition of a schema type;
//!   2. **checks** that every `export fn` parameter/return whose type is a named
//!      struct resolves to a schema type (boundary closure).
//!
//! Only Flint-representable field types are injected (ints/bool/nested schema
//! structs). A schema struct with `str`/list/optional/Result fields cannot be laid
//! out by Flint's current value model and yields a clear error (honest limit).

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::frontend::{Program, StructDecl};
use crate::types::{Type, TypeDef, TypeEnv};

/// Map a shared `Type` to the text form Flint's `parse_ty_text` understands, or
/// error if Flint cannot represent it in memory.
fn to_flint_text(t: &Type) -> Result<String, String> {
    match t {
        Type::Int { bits, signed } => Ok(format!("{}{}", if *signed { "i" } else { "u" }, bits)),
        Type::Float { .. } => Err("float (f32/f64) is not representable in Flint's value model yet".into()),
        Type::Handle => Ok("usize".into()), // an opaque handle is just a u64 id
        Type::Bool => Ok("bool".into()),
        Type::Named(n) => Ok(n.clone()),
        Type::Param(n) => Ok(n.clone()),
        Type::Optional(_) => Err("optional (T?) is not representable in Flint's value model yet".into()),
        Type::List(_) => Err("list [T] is not representable in Flint's value model yet".into()),
        Type::Result(_, _) => Err("Result<T,E> is not representable as a plain value in Flint yet".into()),
        Type::Str => Err("str is not representable in Flint's value model yet".into()),
    }
}

/// Convert one schema `TypeDef::Struct` to a Flint `StructDecl` (mangling generic
/// params through as-is; instantiation happens in `mono`).
fn struct_decl_from_schema(name: &str, params: &[String], fields: &[(String, Type)]) -> Result<StructDecl, String> {
    let mut out = Vec::with_capacity(fields.len());
    for (fname, ft) in fields {
        out.push((fname.clone(), to_flint_text(ft).map_err(|e| format!("schema struct {}.{}: {}", name, fname, e))?));
    }
    // Carry generic params so Flint's monomorphizer instantiates `Name<T>` uses.
    Ok(StructDecl { name: name.to_string(), params: params.to_vec(), fields: out })
}

/// Inject every schema struct into the program. Returns an error if the program
/// locally redefines a schema type (single-source-of-truth violation).
///
/// Structs whose fields Flint cannot lay out as a plain value (`str`, `[T]`, `T?`,
/// `Result`) are **boundary-only**: they are NOT injected as Flint value structs
/// (so you cannot `let x: That` in Flint), but they remain in the schema `TypeEnv`
/// for interface signatures, marshalling and stubs. `boundary_only` lists them.
pub fn inject_schema(program: &mut Program, env: &TypeEnv) -> Result<Vec<String>, String> {
    let local: BTreeSet<String> = program.structs.iter().map(|s| s.name.clone()).collect();
    let mut boundary_only: Vec<String> = Vec::new();
    for name in env.names() {
        if let Some(TypeDef::Struct { params, fields }) = env.get(name) {
            if local.contains(name) {
                return Err(format!(
                    "type `{}` is defined in the schema; remove the Flint `struct {}` and let the schema own it",
                    name, name
                ));
            }
            match struct_decl_from_schema(name, params, fields) {
                Ok(decl) => program.structs.push(decl),
                Err(_) => boundary_only.push(name.clone()), // not a Flint value; boundary-only
            }
        }
    }
    Ok(boundary_only)
}

/// Base named type of a type text (unwrap `ref `, `[T; N]`), for boundary checks.
fn base_named(text: &str) -> Option<String> {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix("ref ") {
        return base_named(rest);
    }
    if t.starts_with('[') {
        return None; // arrays of primitives; element named types covered elsewhere
    }
    if t.is_empty() || t == "i64" || t == "bool" || t == "u8" || t == "u16" || t == "u32"
        || t == "u64" || t == "i8" || t == "i16" || t == "i32" || t == "usize" || t == "isize"
        || t == "size" || t == "uint" || t == "int" || t == "byte"
    {
        return None;
    }
    // strip generic args: `Box<i64>` -> `Box`
    let head = t.split('<').next().unwrap_or(t).trim();
    Some(head.to_string())
}

/// Enforce boundary closure: every `export fn` param/return named type must be a
/// schema type. Private (non-export) functions are unconstrained.
pub fn check_boundary(program: &Program, env: &TypeEnv) -> Result<(), String> {
    let schema_types: BTreeSet<String> = env
        .names()
        .filter(|n| matches!(env.get(n), Some(TypeDef::Struct { .. }) | Some(TypeDef::Enum { .. })))
        .cloned()
        .collect();
    for f in &program.funcs {
        if !f.is_export {
            continue;
        }
        let mut sig: Vec<(String, String)> = f.params.iter().map(|(n, t)| (n.clone(), t.clone())).collect();
        sig.push(("<return>".to_string(), f.ret_ty.clone()));
        for (pname, tytext) in sig {
            if let Some(named) = base_named(&tytext) {
                if !schema_types.contains(&named) {
                    return Err(format!(
                        "export fn `{}` {} uses type `{}`, which is not defined in the schema — \
                         boundary types must come from the schema IDL (private impl structs may not be exported)",
                        f.name, pname, named
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::parse;
    use crate::schema;

    fn schema_env(src: &str) -> TypeEnv { schema::parse(src).unwrap() }

    #[test]
    fn injects_schema_struct_so_no_local_def_needed() {
        let mut prog = parse("fn main() -> i64 { let p: Point; p.x = 1; p.y = 2; return p.x + p.y; }").unwrap();
        let env = schema_env("struct Point { x: i64, y: i64 }");
        inject_schema(&mut prog, &env).unwrap();
        assert!(prog.structs.iter().any(|s| s.name == "Point"));
    }

    #[test]
    fn rejects_local_redefinition_of_schema_type() {
        let mut prog = parse("struct Point { x: i64 } fn main() -> i64 { return 0; }").unwrap();
        let env = schema_env("struct Point { x: i64, y: i64 }");
        let e = inject_schema(&mut prog, &env).unwrap_err();
        assert!(e.contains("defined in the schema"), "got: {}", e);
    }

    #[test]
    fn boundary_requires_export_types_from_schema() {
        let prog = parse("struct Priv { a: i64 } export fn f(p: ref Priv) -> i64 { return p.a; } fn main() -> i64 { return 0; }").unwrap();
        let env = schema_env("struct Other { x: i64 }");
        let e = check_boundary(&prog, &env).unwrap_err();
        assert!(e.contains("not defined in the schema"), "got: {}", e);
        // now with the type in the schema it passes
        let env2 = schema_env("struct Priv { a: i64 }");
        assert!(check_boundary(&prog, &env2).is_ok());
    }

    #[test]
    fn schema_generic_template_is_injected_with_params() {
        let mut prog = parse("fn main() -> i64 { let b: Box<i64>; b.v = 1; return b.v; }").unwrap();
        let env = schema_env("struct Box<T> { v: T }");
        inject_schema(&mut prog, &env).unwrap();
        let b = prog.structs.iter().find(|s| s.name == "Box").unwrap();
        assert_eq!(b.params, alloc::vec!["T".to_string()]);
        // and it monomorphizes
        crate::mono::monomorphize(&mut prog).unwrap();
        assert!(prog.structs.iter().any(|s| s.name == "Box__i64"));
    }

    #[test]
    fn str_field_struct_is_boundary_only_not_injected() {
        let mut prog = parse("fn main() -> i64 { return 0; }").unwrap();
        let env = schema_env("struct User { id: u64, name: str, email: str? }");
        let boundary_only = inject_schema(&mut prog, &env).unwrap();
        assert_eq!(boundary_only, alloc::vec!["User".to_string()]);
        assert!(!prog.structs.iter().any(|s| s.name == "User"));
    }

    #[test]
    fn schema_ref_field_is_rejected() {
        // schema parse itself rejects `ref` fields (language-internal construct).
        assert!(crate::schema::parse("struct Node { v: i64, next: ref Node }").is_err());
    }

    #[test]
    fn boundary_allows_primitive_only_exports() {
        let prog = parse("export fn ok(a: i64, b: i64) -> i64 { return a + b; } fn main() -> i64 { return 0; }").unwrap();
        assert!(check_boundary(&prog, &schema_env("struct X { x: i64 }")).is_ok());
    }
}
