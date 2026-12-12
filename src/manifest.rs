//! Language-neutral interface manifest.
//!
//! Rather than emitting code for a specific language (Rust/Go/Python — which we
//! do NOT target; the Flint-family languages are our own), we emit ONE neutral
//! interface description that every easy-language compiler consumes to synthesize
//! its own native stubs. This is the WIT-style approach: describe the contract
//! once, bind per language at that language's compile time.
//!
//! The manifest is a small, stable, line-oriented text format that is trivial to
//! parse from a `no_std` compiler:
//!
//! ```text
//! interface KvStore
//!   method 0 get
//!     param key str
//!     ret optional str
//!   method 1 put
//!     param key str
//!     param val str
//!     ret bool
//! ...
//! ```

use crate::types::{Method, Type, TypeDef, TypeEnv};
use alloc::format;
use alloc::string::String;

fn type_name(t: &Type) -> String {
    match t {
        Type::Int { bits, signed } => format!("{}{}", if *signed { "i" } else { "u" }, bits),
        Type::Float { bits } => format!("f{}", bits),
        Type::Handle => "handle".into(),
        Type::Bool => "bool".into(),
        Type::Str => "str".into(),
        Type::Named(n) => format!("named {}", n),
        Type::Optional(inner) => format!("optional {}", type_name(inner)),
        Type::List(inner) => format!("list {}", type_name(inner)),
        Type::Result(ok, err) => format!("result {} {}", type_name(ok), type_name(err)),
        Type::Param(n) => format!("param {}", n),
    }
}

/// Render a language-neutral manifest for one interface (and the types its
/// methods reference, transitively). Any easy-language compiler can parse this
/// and synthesize native stubs + call-site type info.
pub fn interface_manifest(env: &TypeEnv, name: &str) -> Result<String, String> {
    let methods = match env.get(name) {
        Some(TypeDef::Interface { methods }) => methods.clone(),
        _ => return Err(format!("manifest: unknown interface {}", name)),
    };
    let mut out = String::new();
    out.push_str(&format!("interface {}\n", name));
    for (id, m) in methods.iter().enumerate() {
        out.push_str(&format!("  method {} {}\n", id, m.name));
        for (pn, pt) in &m.params {
            out.push_str(&format!("    param {} {}\n", pn, type_name(pt)));
        }
        if let Some(rt) = &m.ret {
            out.push_str(&format!("    ret {}\n", type_name(rt)));
        }
    }
    Ok(out)
}

/// Render manifests for every interface in the env (plus a `type` section for all
/// named types, so a consumer has the full schema).
pub fn full_manifest(env: &TypeEnv) -> String {
    let mut out = String::new();
    out.push_str("# Flint language-neutral manifest\n");
    // types
    for nm in env.names() {
        match env.get(nm) {
            Some(TypeDef::Struct { fields, .. }) => {
                out.push_str(&format!("struct {}\n", nm));
                for (f, t) in fields {
                    out.push_str(&format!("  field {} {}\n", f, type_name(t)));
                }
            }
            Some(TypeDef::Enum { variants }) => {
                out.push_str(&format!("enum {}\n", nm));
                for v in variants {
                    out.push_str(&format!("  variant {}\n", v));
                }
            }
            _ => {}
        }
    }
    // interfaces
    for nm in env.names() {
        if let Some(TypeDef::Interface { .. }) = env.get(nm) {
            if let Ok(m) = interface_manifest(env, nm) {
                out.push_str(&m);
            }
        }
    }
    out
}

/// Look up a method by name on an interface (used by call-site type checking).
pub fn find_method<'a>(methods: &'a [Method], name: &str) -> Option<(u32, &'a Method)> {
    methods.iter().enumerate().find(|(_, m)| m.name == name).map(|(i, m)| (i as u32, m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;
    use crate::schema;
    #[allow(unused_imports)]
    use alloc::vec;

    #[test]
    fn manifest_renders_methods() {
        let env = schema::parse("interface KV { get(k: str) -> str?; put(k: str, v: str) -> bool; }").unwrap();
        let m = interface_manifest(&env, "KV").unwrap();
        assert!(m.contains("interface KV"));
        assert!(m.contains("method 0 get"));
        assert!(m.contains("param k str"));
        assert!(m.contains("ret optional str"));
        assert!(m.contains("method 1 put"));
    }

    #[test]
    fn full_manifest_has_types_and_ifaces() {
        let env = schema::parse("struct U { id: i64 } interface Svc { f(u: U) -> bool; }").unwrap();
        let m = full_manifest(&env);
        assert!(m.contains("struct U"));
        assert!(m.contains("field id i64"));
        assert!(m.contains("interface Svc"));
        assert!(m.contains("param u named U"));
    }

    #[test]
    fn find_method_by_name() {
        let env = schema::parse("interface KV { get(k: str) -> str?; }").unwrap();
        let methods = match env.get("KV") { Some(TypeDef::Interface{methods}) => methods.clone(), _ => panic!() };
        assert_eq!(find_method(&methods, "get").unwrap().0, 0);
        assert!(find_method(&methods, "nope").is_none());
    }
}
