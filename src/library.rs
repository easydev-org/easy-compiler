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
//! ## ABI version handshake (docs/abi-v1.md §6)
//! Every library ABI carries a **layout version** (`ABI_MAJOR.ABI_MINOR`). A host that
//! links a library calls [`LibraryAbi::check_compatible`] before using it: a different
//! MAJOR is a hard reject (bytes differ); a same-MAJOR/older- MINOR is fine (additive).
//! `render` emits the version + per-export layout sizes in the neutral text descriptor,
//! so a host can verify it in one place.
//!
//! The version here is the **data-layout** version (see `docs/abi-v1.md`), not the
//! machine/calling-convention version, which may evolve independently.

use crate::flint_ty::Ty;
use crate::frontend::Program;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Data-layout ABI major version. Bumping this means existing byte layouts changed
/// (forbidden within a major; requires a migration story — see `docs/abi-v1.md`).
pub const ABI_MAJOR: u32 = 1;
/// Additive ABI minor version. Bumping this means new capabilities were added that do
/// NOT change existing layouts (e.g. a new optional type). Hosts must accept any
/// minor >= the one they know, as long as MAJOR matches.
pub const ABI_MINOR: u32 = 0;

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
    /// Data-layout ABI version this library was compiled against.
    pub major: u32,
    pub minor: u32,
}

fn abi_ty(t: &str) -> AbiTy {
    let t = t.trim();
    if let Some(inner) = t.strip_prefix("ref ") {
        return AbiTy::Ptr(inner.trim().to_string());
    }
    // arrays `[T; N]` are pointer-like (passed as a pointer to the element block)
    if t.starts_with('[') {
        return AbiTy::Ptr(t.to_string());
    }
    match t {
        "i64" | "u64" | "usize" | "uint" | "size" => AbiTy::I64,
        "bool" => AbiTy::Bool,
        _ => AbiTy::Ptr(t.to_string()), // struct/other by pointer
    }
}

/// Build the library ABI from a program's `export fn`s.
pub fn library_abi(program: &Program) -> LibraryAbi {
    let mut functions = Vec::new();
    for f in &program.funcs {
        if !f.is_export { continue; }
        let params = f.params.iter().map(|(n, t)| (n.clone(), abi_ty(t))).collect();
        let ret = abi_ty(&f.ret_ty);
        functions.push(AbiFn { name: f.name.clone(), params, ret });
    }
    LibraryAbi { functions, major: ABI_MAJOR, minor: ABI_MINOR }
}

#[derive(Debug, PartialEq, Eq)]
pub enum AbiCompatError {
    /// The library's layout MAJOR differs from the host's — bytes may not agree.
    MajorMismatch { host: u32, lib: u32 },
}

impl LibraryAbi {
    /// Check that a host built against `(host_major, host_minor)` can safely use this
    /// library's ABI. Same MAJOR is required; the library may be an older or newer
    /// MINOR (additive-only), so minor is not compared.
    pub fn check_compatible(&self, host_major: u32, _host_minor: u32) -> Result<(), AbiCompatError> {
        if self.major != host_major {
            return Err(AbiCompatError::MajorMismatch { host: host_major, lib: self.major });
        }
        Ok(())
    }

    /// Render a stable, language-neutral text descriptor (consumed by other
    /// easy-language compilers to generate FFI stubs off the SAME ABI). Includes the
    /// ABI version so a host can handshake before linking.
    pub fn render(&self, lib_name: &str) -> String {
        let mut out = String::new();
        out.push_str(&format!("# Flint library ABI: {}\n", lib_name));
        out.push_str(&format!("abi_version: {}.{}\n", self.major, self.minor));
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

/// Parse the `abi_version: MAJOR.MINOR` line out of a rendered descriptor (for a host
/// that only has the text descriptor). Returns `(major, minor)`.
pub fn parse_descriptor_version(desc: &str) -> Option<(u32, u32)> {
    for line in desc.lines() {
        if let Some(rest) = line.strip_prefix("abi_version:") {
            let rest = rest.trim();
            let (maj, min) = rest.split_once('.')?;
            return Some((maj.trim().parse().ok()?, min.trim().parse().ok()?));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend;

    const LIB: &str = "
        struct Map { len: i64 }
        export fn map_new() -> i64 { return 0; }
        export fn map_put(m: ref Map, k: i64, v: i64) -> i64 { m.len = m.len + 1; return v; }
        export fn get_flag() -> bool { return true; }
        export fn get_map(m: ref Map) -> ref Map { return m; }
        fn helper() -> i64 { return 7; }
    ";

    #[test]
    fn only_exported_functions_are_in_abi() {
        let p = frontend::parse(LIB).unwrap();
        let abi = library_abi(&p);
        assert!(abi.functions.iter().all(|f| f.name != "helper"));
        assert_eq!(abi.functions.len(), 4);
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
    fn return_types_are_honored() {
        let p = frontend::parse(LIB).unwrap();
        let abi = library_abi(&p);
        let flag = abi.functions.iter().find(|f| f.name == "get_flag").unwrap();
        assert_eq!(flag.ret, AbiTy::Bool, "bool return preserved");
        let gm = abi.functions.iter().find(|f| f.name == "get_map").unwrap();
        assert_eq!(gm.ret, AbiTy::Ptr("Map".into()), "ref return -> pointer (was hard-coded i64)");
    }

    #[test]
    fn render_is_stable_and_has_version() {
        let p = frontend::parse(LIB).unwrap();
        let abi = library_abi(&p);
        let text = abi.render("map");
        assert!(text.contains("fn map_put(m: *Map, k: i64, v: i64) -> i64"));
        assert!(text.contains("fn get_flag() -> bool"), "return type rendered");
        assert!(!text.contains("helper"));
        assert!(text.contains(&format!("abi_version: {}.{}", ABI_MAJOR, ABI_MINOR)));
        // and the version round-trips from the descriptor text
        assert_eq!(parse_descriptor_version(&text), Some((ABI_MAJOR, ABI_MINOR)));
    }

    #[test]
    fn version_compat_rules() {
        let p = frontend::parse(LIB).unwrap();
        let abi = library_abi(&p);
        // same major (any minor) is compatible
        assert!(abi.check_compatible(ABI_MAJOR, 0).is_ok());
        assert!(abi.check_compatible(ABI_MAJOR, 99).is_ok());
        // different major is a hard reject
        assert_eq!(abi.check_compatible(ABI_MAJOR + 1, 0),
                   Err(AbiCompatError::MajorMismatch { host: ABI_MAJOR + 1, lib: ABI_MAJOR }));
    }
}
