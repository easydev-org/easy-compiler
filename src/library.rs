//! Library export surface — the typed-ABI descriptor for a Flint library.
//!
//! `export fn` marks a function as part of a library's public ABI. Because the
//! only consumers are OUR languages (not foreign C/Go/Python), we do NOT use the C
//! ABI: the export surface is derived from the same Type IR / Flint types, so the
//! type system stays strong across the boundary and both sides agree exactly.
//!
//! ABI mapping (fixed, value/pointer based, zero marshalling in-process):
//!   * i64 / bool  -> passed by value (i64 word)
//!   * ref T       -> passed as a pointer (u64); T's layout is the canonical ABI
//!   * struct T    -> passed by pointer (caller-owned or library-allocated)
//! Return values follow the same rule (scalar by value; structs/refs as pointers).
//!
//! This module turns a parsed program into a `LibraryAbi` the other languages'
//! compilers consume to synthesize zero-cost FFI bindings.

use crate::flint_ty::Ty;
use crate::frontend::Program;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A parameter/return type in the ABI (mirrors flint_ty, flattened for the ABI).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbiTy {
    I64,
    Bool,
    /// pointer to a struct/array (opaque to the ABI; layout via schema)
    Ptr(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbiFn {
    pub name: String,
    pub params: Vec<(String, AbiTy)>,
    pub ret: AbiTy,
}

#[derive(Clone, Debug, Default)]
pub struct LibraryAbi {
    pub functions: Vec<AbiFn>,
}

fn abi_ty(t: &str) -> AbiTy {
    let t = t.trim();
    if let Some(inner) = t.strip_prefix("ref ") {
        return AbiTy::Ptr(inner.trim().to_string());
    }
    match t {
        "i64" => AbiTy::I64,
        "bool" => AbiTy::Bool,
        other => AbiTy::Ptr(other.to_string()), // struct by pointer
    }
}

/// Build the library ABI from a program's `export fn`s.
pub fn library_abi(program: &Program) -> LibraryAbi {
    let mut functions = Vec::new();
    for f in &program.funcs {
        if !f.is_export { continue; }
        let params = f.params.iter().map(|(n, t)| (n.clone(), abi_ty(t))).collect();
        // return type isn't stored on Func in M2 (all main-like i64); default i64.
        functions.push(AbiFn { name: f.name.clone(), params, ret: AbiTy::I64 });
    }
    LibraryAbi { functions }
}

impl LibraryAbi {
    /// Render a stable, language-neutral text descriptor (consumed by other
    /// easy-language compilers to generate FFI stubs off the SAME ABI).
    pub fn render(&self, lib_name: &str) -> String {
        let mut out = String::new();
        out.push_str(&format!("# Flint library ABI: {}\n", lib_name));
        out.push_str("# typed ABI (not C ABI): scalars by value, structs/refs by pointer\n");
        for f in &self.functions {
            let ps: Vec<String> = f.params.iter().map(|(n, t)| format!("{}: {}", n, abi_name(t))).collect();
            out.push_str(&format!("fn {}({}) -> {}\n", f.name, ps.join(", "), abi_name(&f.ret)));
        }
        out
    }
}

fn abi_name(t: &AbiTy) -> String {
    match t {
        AbiTy::I64 => "i64".into(),
        AbiTy::Bool => "bool".into(),
        AbiTy::Ptr(s) => format!("*{}", s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend;

    const LIB: &str = "
        struct Map { len: i64 }
        export fn map_new() -> i64 { return 0; }
        export fn map_put(m: ref Map, k: i64, v: i64) -> i64 { m.len = m.len + 1; return v; }
        fn helper() -> i64 { return 7; }
    ";

    #[test]
    fn only_exported_functions_are_in_abi() {
        let p = frontend::parse(LIB).unwrap();
        let abi = library_abi(&p);
        assert_eq!(abi.functions.len(), 2);
        assert!(abi.functions.iter().all(|f| f.name != "helper"));
    }

    #[test]
    fn ref_maps_to_pointer() {
        let p = frontend::parse(LIB).unwrap();
        let abi = library_abi(&p);
        let put = abi.functions.iter().find(|f| f.name == "map_put").unwrap();
        assert_eq!(put.params[0].1, AbiTy::Ptr("Map".into()));
        assert_eq!(put.params[1].1, AbiTy::I64);
    }

    #[test]
    fn render_is_stable() {
        let p = frontend::parse(LIB).unwrap();
        let abi = library_abi(&p);
        let text = abi.render("map");
        assert!(text.contains("fn map_put(m: *Map, k: i64, v: i64) -> i64"));
        assert!(!text.contains("helper"));
    }
}
