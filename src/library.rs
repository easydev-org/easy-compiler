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
use crate::types::{Type, TypeDef, TypeEnv};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;


/// Map a Flint type-text (e.g. "i64", "bool", "ref Counter", "[i64; 4]", "Counter")
/// to the shared `Type` used for canonical layout. Values passed `by pointer` (ref,
/// struct, array) have a POINTER layout in the call (8 bytes) — but for the descriptor
/// we report the *pointee/data* size when knowable, which is what a host must match.
/// Returns None if the type is not directly layout-able (e.g. a bare generic param).
pub fn type_text_to_shared(t: &str, env: &TypeEnv) -> Option<Type> {
    let t = t.trim();
    if let Some(inner) = t.strip_prefix("ref ") { return type_text_to_shared(inner.trim(), env); }
    if t.starts_with('[') {
        // [Elem; N] -> List(Elem) at data level (the array data is elem-layout repeated)
        let end = t.rfind(';')?;
        let elem = t[1..end].trim();
        return Some(Type::List(alloc::boxed::Box::new(type_text_to_shared(elem, env)?)));
    }
    match t {
        "i8" => Some(Type::int(8, true)), "u8" => Some(Type::int(8, false)),
        "i16" => Some(Type::int(16, true)), "u16" => Some(Type::int(16, false)),
        "i32" => Some(Type::int(32, true)), "u32" => Some(Type::int(32, false)),
        "i64" => Some(Type::I64), "u64" => Some(Type::U64),
        "usize" | "uint" | "size" => Some(Type::U64),
        "bool" => Some(Type::Bool),
        "str" => Some(Type::Str),
        "handle" | "Handle" => Some(Type::Handle),
        other => {
            // a named struct/enum present in the program
            if env.get(other).is_some() { Some(Type::Named(other.to_string())) } else { None }
        }
    }
}

/// Build a `TypeEnv` from a program's struct declarations so we can compute canonical
/// layouts for the exports that mention them.
fn env_from_program(program: &Program) -> TypeEnv {
    let mut env = TypeEnv::new();
    for sd in &program.structs {
        let fields: Vec<(String, Type)> = sd.fields.iter()
            .filter_map(|(n, t)| type_text_to_shared(t, &env).map(|ty| (n.clone(), ty)))
            .collect();
        if fields.is_empty() { continue; } // TypeEnv rejects empty structs
        let _ = env.define(&sd.name, TypeDef::Struct { params: sd.params.clone(), fields });
    }
    env
}

/// Data-layout ABI major version. Bumping this means existing byte layouts changed
/// (forbidden within a major; requires a migration story — see `docs/abi-v1.md`).
pub const ABI_MAJOR: u32 = 1;
/// Additive ABI minor version. Bumping this means new capabilities were added that do NOT
/// change existing layouts (e.g. new value types such as f32/f64 or an opaque Handle). A host
/// that speaks minor `h` can USE a library at minor `l` only when `l <= h` (it must already
/// understand every feature the library may use); a newer library (l > h) is rejected so the
/// host never mis-reads a type it does not know. MAJOR must match exactly.
pub const ABI_MINOR: u32 = 1;

/// A parameter/return type in the ABI (mirrors flint_ty, flattened for the ABI).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbiTy {
    I64,
    Bool,
    /// pointer to a struct/array (opaque to the ABI; layout via schema)
    Ptr(String),
    /// an opaque handle id (u64) to a module-owned object (closure/async/class instance).
    /// Unlike `Ptr`, a handle crosses the boundary as a plain u64 and MUST be released via a
    /// paired release export (see `check_ownership`).
    Handle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbiFn {
    pub name: String,
    pub params: Vec<(String, AbiTy)>,
    pub ret: AbiTy,
    /// Canonical data-layout size (bytes) of each parameter's VALUE (0 if not layout-able).
    pub param_sizes: Vec<usize>,
    /// Canonical data-layout size (bytes) of the return VALUE (0 if not layout-able).
    pub ret_size: usize,
    /// True if this export returns a heap-buffer-like value BY POINTER (a struct/array via a
    /// pointer). Such an export hands ownership across the boundary and MUST have a paired free
    /// export (see `check_ownership`). A bare integer handle (`i64`) is caller-owned and not flagged.
    pub returns_buffer: bool,
    /// SysV-style passing class for each parameter (by value vs by pointer). Small scalar-only
    /// aggregates (<=16B) are ByValue (register parity with the C ABI); larger/aggregate-containing
    /// structs and `ref T` are ByRef.
    pub param_passing: alloc::vec::Vec<crate::abi::Passing>,
    /// True if this export returns an opaque `Handle` (u64 id to a module-owned object). Such an
    /// export hands a live object across the boundary and MUST have a paired release export
    /// (`release`/`handle_release`/`release_*`) so the object can be freed (see `check_ownership`).
    pub returns_handle: bool,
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
        "handle" | "Handle" => AbiTy::Handle,
        _ => AbiTy::Ptr(t.to_string()), // struct/other by pointer
    }
}


/// True if a return type-text denotes a **heap buffer returned by pointer** (a struct value or a
/// fixed array) — i.e. ownership crosses the boundary and a paired free is required. A scalar, a
/// `bool`, or a bare integer handle is caller-owned and NOT a heap-buffer return (returns None).
fn returns_heap_buffer(t: &str) -> bool {
    let t = t.trim();
    // A `ref T` return is a borrowed pointer (caller does not own) -> not owned.
    if t.starts_with("ref ") { return false; }
    // A fixed array `[T; N]` returned by value is materialised as a pointer to N elements -> owned.
    if t.starts_with('[') { return true; }
    // Opaque handles are scalar ids released via a separate paired release (not a raw buffer free).
    if t == "handle" || t == "Handle" { return false; }
    // Scalars / handles: caller-owned.
    matches!(t,
        "i8"|"u8"|"i16"|"u16"|"i32"|"u32"|"i64"|"u64"|"usize"|"uint"|"size"|"bool"|"str"|"f32"|"f64") == false
        // otherwise a named struct returned by value -> owned heap buffer
        && !t.is_empty()
}

/// Is `f` a "free" export for a buffer? Accepts `free`, `free_bytes`, or `free_<suffix>` that takes
/// a pointer parameter and returns a scalar (i64/usize/bool). This is the documented `free_bytes`
/// convention (docs/abi-v1.md §5): every owned-buffer return must have a paired free.
fn is_free_export(name: &str, params: &[(String, AbiTy)], ret: &AbiTy) -> bool {
    let named_free = name == "free" || name == "free_bytes" || name.starts_with("free_");
    if !named_free { return false; }
    let takes_ptr = params.iter().any(|(_, t)| matches!(t, AbiTy::Ptr(_)));
    let scalar_ret = matches!(ret, AbiTy::I64 | AbiTy::Bool);
    takes_ptr && scalar_ret
}

/// True if a return type-text is an opaque handle.
fn returns_handle_ty(t: &str) -> bool {
    let t = t.trim();
    t == "handle" || t == "Handle"
}

/// Is `f` a release export for a handle? Accepts `release`, `handle_release`, or `release_*` that
/// takes a handle (or plain u64/usize id) parameter and returns a scalar. Paired with a handle
/// return to satisfy the Handle lifecycle contract (docs/abi-v1.md §5/§6).
fn is_release_export(name: &str, params: &[(String, AbiTy)], ret: &AbiTy) -> bool {
    let named = name == "release" || name == "handle_release" || name.starts_with("release_");
    if !named { return false; }
    let takes_handle = params.iter().any(|(_, t)| matches!(t, AbiTy::Handle | AbiTy::I64));
    let scalar_ret = matches!(ret, AbiTy::I64 | AbiTy::Bool);
    takes_handle && scalar_ret
}

/// Build the library ABI from a program's `export fn`s.
/// A **language-independent** export surface: one entry per exported function, with the type of each
/// parameter/return expressed as the shared `types::Type`. Any frontend (Flint, Jade, Quartz, ...)
/// produces this from its own type system; `library_abi_from_surface` then generates the SAME
/// descriptor (version, @size_of, by-value/by-ptr, ownership) regardless of source language.
#[derive(Clone, Debug, Default)]
pub struct AbiSurface {
    /// Exported functions in declaration order.
    pub exports: Vec<AbiExport>,
    /// Schema/struct types referenced by signatures (so sizes/passing can be computed).
    pub types: TypeEnv,
}

/// One function in an `AbiSurface` (language-independent).
#[derive(Clone, Debug)]
pub struct AbiExport {
    pub name: String,
    /// (param name, param type) in order.
    pub params: Vec<(String, Type)>,
    pub ret: Type,
    /// True if the param type is a borrowed reference (`ref T`): passed by pointer, and a struct
    /// return of such a param is caller-owned. (Represented in the Type as the pointee; this flag
    /// carries the ref-ness the shared `Type` IR does not model at the ABI level.)
    pub param_refs: Vec<bool>,
    /// True if the whole export returns a borrowed reference (`ref T`).
    pub ret_ref: bool,
}

fn abi_ty_of(t: &Type, is_ref: bool) -> AbiTy {
    if is_ref { return AbiTy::Ptr(crate::types::type_name(t)); }
    match t {
        Type::Int { .. } | Type::Float { .. } => AbiTy::I64,
        Type::Bool => AbiTy::Bool,
        Type::Handle => AbiTy::Handle,
        Type::Str | Type::List(_) => AbiTy::Ptr(crate::types::type_name(t)),
        Type::Named(n) => AbiTy::Ptr(n.clone()),
        _ => AbiTy::Ptr(crate::types::type_name(t)),
    }
}

/// Build the library ABI from a language-independent `AbiSurface`. This is the shared path every
/// frontend uses; `library_abi(program)` (Flint) is a thin adapter over it, and other languages
/// (Jade/Quartz/Graphite) build an `AbiSurface` from their own type info.
pub fn library_abi_from_surface(surface: &AbiSurface) -> LibraryAbi {
    let env = &surface.types;
    let mut functions = Vec::new();
    for e in &surface.exports {
        let params: Vec<(String, AbiTy)> = e.params.iter().enumerate()
            .map(|(i, (n, t))| (n.clone(), abi_ty_of(t, e.param_refs.get(i).copied().unwrap_or(false))))
            .collect();
        let param_sizes: Vec<usize> = e.params.iter()
            .map(|(_, t)| crate::abi::layout_of(env, t).map(|l| l.size).unwrap_or(0)).collect();
        let param_passing: alloc::vec::Vec<crate::abi::Passing> = e.params.iter().enumerate()
            .map(|(i, (_, t))| if e.param_refs.get(i).copied().unwrap_or(false) {
                crate::abi::Passing::ByRef
            } else { crate::abi::passing(env, t) })
            .collect();
        let ret = abi_ty_of(&e.ret, e.ret_ref);
        let ret_size = crate::abi::layout_of(env, &e.ret).map(|l| l.size).unwrap_or(0);
        let returns_buffer = !e.ret_ref && returns_buffer_type(&e.ret);
        let returns_handle = !e.ret_ref && matches!(e.ret, Type::Handle);
        functions.push(AbiFn { name: e.name.clone(), params, ret, param_sizes, ret_size, param_passing, returns_buffer, returns_handle });
    }
    LibraryAbi { functions, major: ABI_MAJOR, minor: ABI_MINOR }
}

/// Is a (shared `Type`) return an owned heap buffer (a struct value or fixed array)? Scalars, str,
/// handles, and borrowed refs are not.
fn returns_buffer_type(t: &Type) -> bool {
    matches!(t, Type::Named(_) | Type::List(_))
}

/// Build an `AbiSurface` from a Flint program's `export fn`s (the Flint adapter). Any other frontend
/// can construct an `AbiSurface` directly from its own `types::Type`s and call
/// `library_abi_from_surface`.
pub fn surface_from_flint(program: &Program) -> AbiSurface {
    let env = env_from_program(program);
    let mut exports = Vec::new();
    for f in &program.funcs {
        if !f.is_export { continue; }
        let mut params = Vec::new();
        let mut param_refs = Vec::new();
        for (pn, pt) in &f.params {
            let is_ref = pt.trim().starts_with("ref ");
            let ty = type_text_to_shared(pt, &env).unwrap_or(Type::I64);
            params.push((pn.clone(), ty));
            param_refs.push(is_ref);
        }
        let ret = type_text_to_shared(&f.ret_ty, &env).unwrap_or(Type::I64);
        let ret_ref = f.ret_ty.trim().starts_with("ref ");
        exports.push(AbiExport { name: f.name.clone(), params, ret, param_refs, ret_ref });
    }
    AbiSurface { exports, types: env }
}

pub fn library_abi(program: &Program) -> LibraryAbi {
    library_abi_from_surface(&surface_from_flint(program))
}

#[derive(Debug, PartialEq, Eq)]
pub enum AbiCompatError {
    /// The library's layout MAJOR differs from the host's — bytes may not agree.
    MajorMismatch { host: u32, lib: u32 },
    /// The library uses a newer additive MINOR the host does not understand yet.
    MinorTooNew { host: u32, lib: u32 },
}

impl LibraryAbi {
    /// Check that a host built against `(host_major, host_minor)` can safely use this
    /// library's ABI. MAJOR must match exactly (byte layout may differ across majors). MINOR is
    /// additive: the library's minor must be **<=** the host's (the host must already understand
    /// every feature the library might use). An older library (l.minor <= h.minor) is always fine.
    pub fn check_compatible(&self, host_major: u32, host_minor: u32) -> Result<(), AbiCompatError> {
        if self.major != host_major {
            return Err(AbiCompatError::MajorMismatch { host: host_major, lib: self.major });
        }
        if self.minor > host_minor {
            return Err(AbiCompatError::MinorTooNew { host: host_minor, lib: self.minor });
        }
        Ok(())
    }

    /// Enforce the ownership contract (docs/abi-v1.md §5): every export that returns a heap buffer
    /// by pointer must have a **paired free export** (`free`/`free_bytes`/`free_*` taking a pointer
    /// and returning a scalar). Returns the names of leaking exports (empty = OK).
    pub fn check_ownership(&self) -> Vec<String> {
        let mut leaks: alloc::vec::Vec<String> = alloc::vec::Vec::new();
        // Heap buffers: a `free*` export must exist if any export returns one.
        let has_free = self.functions.iter().any(|f| is_free_export(&f.name, &f.params, &f.ret));
        if !has_free {
            for f in self.functions.iter().filter(|f| f.returns_buffer) { leaks.push(f.name.clone()); }
        }
        // Opaque handles: a `release*` export must exist if any export returns one (else the
        // module-owned object can never be freed -> leak). Distinct from raw buffer free.
        let has_release = self.functions.iter().any(|f| is_release_export(&f.name, &f.params, &f.ret));
        if !has_release {
            for f in self.functions.iter().filter(|f| f.returns_handle) { leaks.push(f.name.clone()); }
        }
        leaks
    }

    /// Render a stable, language-neutral text descriptor (consumed by other
    /// easy-language compilers to generate FFI stubs off the SAME ABI). Includes the
    /// ABI version so a host can handshake before linking.
    pub fn render(&self, lib_name: &str) -> String {
        let mut out = String::new();
        out.push_str(&format!("# Flint library ABI: {}\n", lib_name));
        out.push_str(&format!("abi_version: {}.{}\n", self.major, self.minor));
        let leaks = self.check_ownership();
        if leaks.is_empty() {
            out.push_str("ownership: ok (owned buffers paired with free)\n");
        } else {
            out.push_str(&format!("ownership: LEAK {}", leaks.join(",")));
            out.push('\n');
        }
        out.push_str("# typed ABI (not C ABI): scalars by value, structs/refs by pointer\n");
        for f in &self.functions {
            // "name: type@SIZE" so a host can detect a struct-layout change before linking.
            let ps: Vec<String> = f.params.iter().enumerate()
                .map(|(i, (n, t))| {
                    let sz = f.param_sizes.get(i).copied().unwrap_or(0);
                    let by_value = matches!(f.param_passing.get(i), Some(crate::abi::Passing::ByValue));
                    // A small scalar-only struct passed by value is not a pointer: drop the `*` sigil.
                    let mut tname = abi_name(t);
                    if by_value && tname.starts_with('*') { tname = tname.trim_start_matches('*').to_string(); }
                    let pass = match f.param_passing.get(i) {
                        Some(crate::abi::Passing::ByValue) => " by value",
                        Some(crate::abi::Passing::ByRef) => " by ptr",
                        None => "",
                    };
                    if sz > 0 { format!("{}: {}@{}{}", n, tname, sz, pass) } else { format!("{}: {}{}", n, tname, pass) }
                })
                .collect();
            let ret = if f.ret_size > 0 { format!("{}@{}", abi_name(&f.ret), f.ret_size) } else { abi_name(&f.ret) };
            out.push_str(&format!("fn {}({}) -> {}\n", f.name, ps.join(", "), ret));
        }
        out
    }
}

fn abi_name(t: &AbiTy) -> String {
    match t {
        AbiTy::I64 => "i64".into(),
        AbiTy::Bool => "bool".into(),
        AbiTy::Ptr(s) => format!("*{}", s),
        AbiTy::Handle => "handle".into(),
    }
}

/// The data-layout version packed into a single `u32` as `major << 16 | minor`. A generated
/// `abi_version() -> i64` returns this, so a binary self-describes its ABI version at runtime
/// (a host reads it by calling the export; no text parsing needed).
pub const fn packed_version() -> u32 { (ABI_MAJOR << 16) | ABI_MINOR }

/// The Flint source of a canonical `abi_version() -> i64` export carrying `packed_version()`.
/// Appended via `easyc --emit-abi-version` so the compiled binary exposes its own ABI version.
pub fn abi_version_fn_src() -> String {
    format!("fn abi_version() -> i64 {{ return {}; }}\n", packed_version())
}

/// Parse the per-function `@SIZE` annotations out of a rendered descriptor into a map
/// `fn_name -> Vec<usize>` (params first, then return). Used by a host to compare a
/// library's advertised sizes against the sizes it computes itself (layout-drift check).
pub fn parse_descriptor_sizes(desc: &str) -> BTreeMap<String, Vec<usize>> {
    let mut out: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut cur: Option<String> = None;
    for line in desc.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("fn ") {
            // fn NAME(params) -> RET
            let name = rest.split('(').next().unwrap_or("").trim().to_string();
            let mut sizes: Vec<usize> = Vec::new();
            // param sizes: every "@N" inside the parens, in order
            if let Some(lp) = line.find('(') {
                if let Some(rp) = line[lp..].find(')') {
                    let params = line[lp + 1..lp + rp].trim();
                    if !params.is_empty() {
                        for part in params.split(',') {
                            sizes.push(size_after_at(part).unwrap_or(0));
                        }
                    }
                }
            }
            // return size: "@N" after "->"
            if let Some(a) = line.rfind("->") {
                sizes.push(size_after_at(&line[a + 2..]).unwrap_or(0));
            }
            cur = Some(name.clone());
            out.insert(name, sizes);
        } else if line.is_empty() {
            cur = None;
        } else {
            let _ = &cur;
        }
    }
    out
}

fn size_after_at(s: &str) -> Option<usize> {
    let at = s.rfind('@')?;
    let rest = &s[at + 1..];
    let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    num.parse().ok()
}

/// Ownership check over a parsed library: names of exports that return a heap buffer but lack a
/// paired free export (empty = OK). Mirror of `LibraryAbi::check_ownership` for the CLI.
pub fn check_ownership(program: &Program) -> Vec<String> {
    library_abi(program).check_ownership()
}

/// Compare a library descriptor's advertised sizes with the sizes computed from the
/// current layout of `program`. Returns a list of drift lines (fn.param: desc vs now).
/// Empty = no drift (safe to link).
pub fn check_size_drift(desc: &str, program: &Program) -> Vec<String> {
    check_size_drift_abi(desc, &library_abi(program))
}

/// Language-independent size-drift check against any `LibraryAbi` (built from a Program or an
/// `AbiSurface`, so every frontend can use it).
pub fn check_size_drift_abi(desc: &str, abi: &LibraryAbi) -> Vec<String> {
    let advertised = parse_descriptor_sizes(desc);
    let now = abi;
    let mut drift = Vec::new();
    for f in &now.functions {
        let Some(adv) = advertised.get(&f.name) else { continue };
        let mut mine: Vec<usize> = f.param_sizes.clone();
        mine.push(f.ret_size);
        for (i, (a, m)) in adv.iter().zip(mine.iter()).enumerate() {
            if a != m && (*a != 0 && *m != 0) {
                let which = if i < f.params.len() { format!("param {}", f.params[i].0) } else { "return".to_string() };
                drift.push(format!("{}.{}: descriptor @{} vs now @{}", f.name, which, a, m));
            }
        }
    }
    drift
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
        assert!(text.contains("fn map_put(m: *Map@8 by ptr, k: i64@8 by value, v: i64@8 by value) -> i64@8"), "descriptor: {}", text);
        assert!(text.contains("fn get_flag() -> bool@1"), "return type + size rendered");
        assert!(!text.contains("helper"));
        assert!(text.contains(&format!("abi_version: {}.{}", ABI_MAJOR, ABI_MINOR)));
        // and the version round-trips from the descriptor text
        assert_eq!(parse_descriptor_version(&text), Some((ABI_MAJOR, ABI_MINOR)));
    }

    #[test]
    fn ownership_pairs_required_for_buffer_returns() {
        // A library that returns a struct (owned pointer) AND exports a free -> passes.
        let ok = "
            struct Buf { n: i64 }
            export fn make_buf() -> Buf { let b: Buf; b.n = 0; return b; }
            export fn free_buf(b: ref Buf) -> i64 { return 0; }
        ";
        let p = frontend::parse(ok).unwrap();
        assert!(library_abi(&p).check_ownership().is_empty(), "paired free present -> OK");
        assert!(check_ownership(&p).is_empty());
    }

    #[test]
    fn ownership_rejects_leaking_buffer_return() {
        // Same struct-returning export but NO free -> leaks; the export is named.
        let leak = "
            struct Buf { n: i64 }
            export fn make_buf() -> Buf { let b: Buf; b.n = 0; return b; }
            export fn use_buf(b: ref Buf) -> i64 { return b.n; }
        ";
        let p = frontend::parse(leak).unwrap();
        let leaks = check_ownership(&p);
        assert_eq!(leaks, alloc::vec!["make_buf".to_string()], "make_buf leaks; got {:?}", leaks);
    }

    #[test]
    fn scalar_returns_need_no_free() {
        // Only scalars/handles returned -> ownership check passes trivially.
        let p = frontend::parse("export fn f() -> i64 { return 0; } export fn g() -> bool { return true; }").unwrap();
        assert!(check_ownership(&p).is_empty());
        // and no export is flagged as a buffer return
        assert!(library_abi(&p).functions.iter().all(|f| !f.returns_buffer));
    }

    #[test]
    fn ref_return_is_borrowed_not_owned() {
        // A `ref T` return is borrowed (caller does not own) -> not a heap-buffer return.
        let p = frontend::parse("struct B { n: i64 } export fn peek(b: ref B) -> ref B { return b; }").unwrap();
        assert!(check_ownership(&p).is_empty());
        assert!(library_abi(&p).functions.iter().all(|f| !f.returns_buffer));
    }

    #[test]
    fn handle_return_requires_paired_release() {
        let ok = "export fn make_obj() -> handle { return 0; } export fn release_obj(h: handle) -> i64 { return 0; }";
        let p = frontend::parse(ok).unwrap();
        assert!(check_ownership(&p).is_empty(), "handle + release -> OK");
        let abi = library_abi(&p);
        assert!(abi.functions.iter().any(|f| f.returns_handle && f.name == "make_obj"));
        // A handle return is NOT classified as a raw heap-buffer return.
        assert!(abi.functions.iter().all(|f| !(f.name == "make_obj" && f.returns_buffer)));

        let leak = "export fn make_obj() -> handle { return 0; } export fn use_obj(h: handle) -> i64 { return 0; }";
        let p2 = frontend::parse(leak).unwrap();
        assert_eq!(check_ownership(&p2), alloc::vec!["make_obj".to_string()], "handle with no release leaks");
    }

    #[test]
    fn handle_abi_ty_and_size() {
        let p = frontend::parse("export fn make_obj() -> handle { return 0; } export fn rel(h: handle) -> i64 { return 0; }").unwrap();
        let abi = library_abi(&p);
        let mk = abi.functions.iter().find(|f| f.name == "make_obj").unwrap();
        assert_eq!(mk.ret, AbiTy::Handle);
        assert_eq!(mk.ret_size, 8, "handle is a u64 id");
        let text = abi.render("h");
        assert!(text.contains("fn make_obj() -> handle@8"), "{}", text);
    }

    #[test]
    fn packed_version_and_runtime_fn() {
        // 1.1 -> (1<<16)|1 = 65537
        assert_eq!(packed_version(), (ABI_MAJOR << 16) | ABI_MINOR);
        assert_eq!(packed_version(), 65537, "1.1 packed");
        let src = abi_version_fn_src();
        assert!(src.contains("fn abi_version() -> i64"));
        assert!(src.contains("65537"));
    }

    #[test]
    fn version_compat_rules() {
        let p = frontend::parse(LIB).unwrap();
        let abi = library_abi(&p);
        // host at or above the library's minor is compatible
        assert!(abi.check_compatible(ABI_MAJOR, ABI_MINOR).is_ok());
        assert!(abi.check_compatible(ABI_MAJOR, ABI_MINOR + 5).is_ok());
        // host OLDER than the library's minor is rejected (it may not know a new feature)
        assert_eq!(abi.check_compatible(ABI_MAJOR, ABI_MINOR - 1),
                   Err(AbiCompatError::MinorTooNew { host: ABI_MINOR - 1, lib: ABI_MINOR }));
        // different major is a hard reject
        assert_eq!(abi.check_compatible(ABI_MAJOR + 1, 0),
                   Err(AbiCompatError::MajorMismatch { host: ABI_MAJOR + 1, lib: ABI_MAJOR }));
    }
}
