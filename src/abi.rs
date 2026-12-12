//! Canonical ABI layout — the "typed ABI from schema IDL" core.
//!
//! Our languages only interoperate with each other, so we do NOT have to use the C
//! ABI. Instead the schema (Type IR) is the single contract, and this module
//! computes a **deterministic canonical layout** for every type: size, alignment,
//! and field offsets (including nullable tags, enum tags, and list/str as
//! `(ptr, len)` pairs). Both ends generate from the same Type IR, so their
//! in-memory representations agree byte-for-byte — no `void*` guessing, full type
//! strength carried into the ABI.
//!
//! Layout rules (family-canonical, little-endian, 8-byte pointer/len):
//!   i64/u64  : 8 bytes, align 8
//!   bool     : 1 byte,  align 1
//!   str      : { ptr: u64, len: u64 }  16 bytes, align 8
//!   [T]      : { ptr: u64, len: u64 }  16 bytes, align 8  (element layout = T)
//!   T?       : { tag: u8, pad, payload } where payload is layout(T); align = max(1, align(T))
//!   named struct : fields in order, each aligned, struct align = max field align
//!   named enum   : { tag: u32 }  4 bytes, align 4
//!
//! This is the "canonical ABI" idea (cf. WIT/Component Model), specialized to our
//! closed family so the type system stays strong across the boundary.

use crate::types::{Type, TypeDef, TypeEnv};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub size: usize,
    pub align: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    Unknown(String),
    Recursive(String),
    NotALayoutType(String),
}

impl Layout {
    fn new(size: usize, align: usize) -> Self { Layout { size, align } }
}

#[inline]
fn align_up(off: usize, align: usize) -> usize {
    if align <= 1 { off } else { (off + align - 1) & !(align - 1) }
}

/// A struct's field layout: per-field offset + the struct's own size/align.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructLayout {
    pub fields: Vec<(String, usize, Type)>, // (name, offset, type)
    pub layout: Layout,
}

/// Compute the canonical layout of `ty` given the env (for named types).
pub fn layout_of(env: &TypeEnv, ty: &Type) -> Result<Layout, LayoutError> {
    layout_rec(env, ty, &mut Vec::new())
}

fn layout_rec(env: &TypeEnv, ty: &Type, stack: &mut Vec<String>) -> Result<Layout, LayoutError> {
    match ty {
        Type::Int { bits, .. } => { let n = (*bits as usize)/8; Ok(Layout::new(n, n.max(1))) }
        Type::Float { bits } => { let n = (*bits as usize)/8; Ok(Layout::new(n, n.max(1))) } // f32=4/4, f64=8/8
        Type::Handle => Ok(Layout::new(8, 8)), // opaque u64 handle
        Type::Param(n) => Err(LayoutError::Unknown(n.clone())), // unresolved generic param
        Type::Bool => Ok(Layout::new(1, 1)),
        Type::Str => Ok(Layout::new(16, 8)),    // ptr + len
        Type::List(_) => Ok(Layout::new(16, 8)), // ptr + len (elements laid out as T)
        Type::Result(ok, err) => {
            // tag byte + pad + max(payload) sized/align-merged union of ok and err.
            let lo = layout_rec(env, ok, stack)?;
            let le = layout_rec(env, err, stack)?;
            let align = lo.align.max(le.align);
            let pay = lo.size.max(le.size);
            let payload_off = align_up(1, align);
            Ok(Layout::new(align_up(payload_off + pay, align), align.max(1)))
        }
        Type::Optional(inner) => {
            let l = layout_rec(env, inner, stack)?;
            // tag byte + padding to inner align, then payload
            let payload_off = align_up(1, l.align);
            let size = align_up(payload_off + l.size, l.align);
            Ok(Layout::new(size, l.align.max(1)))
        }
        Type::Named(n) => {
            if stack.iter().any(|s| s == n) {
                return Err(LayoutError::Recursive(n.clone()));
            }
            let def = env.get(n).ok_or_else(|| LayoutError::Unknown(n.clone()))?;
            match def {
                TypeDef::Struct { .. } => Ok(struct_layout(env, n, stack)?.layout),
                TypeDef::Enum { .. } => Ok(Layout::new(4, 4)), // u32 tag
                _ => Err(LayoutError::NotALayoutType(n.clone())),
            }
        }
    }
}

/// Compute a named struct's full field layout.
pub fn struct_layout(env: &TypeEnv, name: &str, stack: &mut Vec<String>) -> Result<StructLayout, LayoutError> {
    let fields = match env.get(name) {
        Some(TypeDef::Struct { fields, .. }) => fields.clone(),
        _ => return Err(LayoutError::NotALayoutType(name.into())),
    };
    stack.push(name.to_string());
    let mut off = 0usize;
    let mut max_align = 1usize;
    let mut out = Vec::with_capacity(fields.len());
    for (fname, fty) in &fields {
        let l = layout_rec(env, fty, stack)?;
        max_align = max_align.max(l.align);
        off = align_up(off, l.align);
        out.push((fname.clone(), off, fty.clone()));
        off += l.size;
    }
    stack.pop();
    let size = align_up(off, max_align);
    Ok(StructLayout { fields: out, layout: Layout::new(size, max_align) })
}

/// How a value of a type crosses an in-process ABI boundary (SysV-style calling convention).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Passing {
    /// Passed in registers/on the stack by value (scalars, and SMALL scalar-only aggregates).
    ByValue,
    /// Passed as a pointer to caller-owned/borrowed memory (large aggregates, arrays, borrowed refs).
    ByRef,
}

/// Maximum size of an aggregate that may be passed BY VALUE in registers (two 8-byte words = 16B),
/// matching the SysV/most-ABI "small aggregate" rule. Keeps hot-path small structs register-passed
/// (parity with the C ABI) while large aggregates/arrays stay by pointer.
pub const SMALL_AGGREGATE_MAX: usize = 16;

/// Classify how `ty` is passed across an in-process boundary:
///   * scalars (int/bool/float), str/[T] (two words), enum (u32), optional/result of small payloads,
///     and a struct whose canonical size is <= 16B AND all fields are scalars -> `ByValue`;
///   * a larger struct, or one containing any by-ref/aggregate field -> `ByRef`.
///
/// This is additivity-safe: it changes only the *calling convention* choice for a subset of structs
/// (the small ones), not any data layout byte; a value's memory layout (size/align/offsets) is
/// identical whether passed by value or behind a pointer.
pub fn passing(env: &TypeEnv, ty: &Type) -> Passing {
    match ty {
        Type::Int { .. } | Type::Float { .. } | Type::Bool | Type::Str | Type::List(_)
        | Type::Handle | Type::Param(_) => Passing::ByValue,
        // enum is a u32 tag; optional/result classify by their payload size
        Type::Named(n) => match env.get(n) {
            Some(TypeDef::Enum { .. }) => Passing::ByValue,
            _ => {
                match layout_of(env, ty) {
                    Ok(l) if l.size <= SMALL_AGGREGATE_MAX && struct_is_all_scalar(env, n) => Passing::ByValue,
                    _ => Passing::ByRef,
                }
            }
        },
        Type::Optional(inner) | Type::Result(inner, _) => {
            // a small tagged value (tag+payload) that fits in the small-aggregate window is by value
            match layout_of(env, ty) {
                Ok(l) if l.size <= SMALL_AGGREGATE_MAX => passing(env, inner),
                _ => Passing::ByRef,
            }
        }
    }
}

/// True if a named struct's fields are all scalar-like (no nested structs/aggregates that would make
/// by-value register passing ambiguous). Recurses through flattened field layouts conservatively.
fn struct_is_all_scalar(env: &TypeEnv, name: &str) -> bool {
    match env.get(name) {
        Some(TypeDef::Struct { fields, .. }) => fields.iter().all(|(_, fty)| match fty {
            Type::Int { .. } | Type::Float { .. } | Type::Bool | Type::Handle => true,
            // str/[T]/optional/result/named -> not "all scalar" for the small-by-value rule
            _ => false,
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;

    #[test]
    fn scalar_layouts() {
        let env = schema::parse("struct D { x: i64 }").unwrap();
        assert_eq!(layout_of(&env, &Type::I64).unwrap(), Layout::new(8, 8));
        assert_eq!(layout_of(&env, &Type::Bool).unwrap(), Layout::new(1, 1));
        assert_eq!(layout_of(&env, &Type::Str).unwrap(), Layout::new(16, 8));
    }

    #[test]
    fn struct_field_offsets() {
        let env = schema::parse("struct U { id: i64, flag: bool, name: str }").unwrap();
        let sl = struct_layout(&env, "U", &mut Vec::new()).unwrap();
        // id @0 (8), flag @8 (1), name aligned to 8 -> @16 (16) ; size 32, align 8
        assert_eq!(sl.fields[0], ("id".to_string(), 0, Type::I64));
        assert_eq!(sl.fields[1].1, 8);
        assert_eq!(sl.fields[2].1, 16);
        assert_eq!(sl.layout, Layout::new(32, 8));
    }

    #[test]
    fn optional_layout() {
        let env = schema::parse("struct D { x: i64 }").unwrap();
        // i64? -> tag(1) + pad to 8 + payload 8 = 16, align 8
        assert_eq!(layout_of(&env, &Type::Optional(alloc::boxed::Box::new(Type::I64))).unwrap(), Layout::new(16, 8));
        // bool? -> tag(1) + payload(1) = 2, align 1
        assert_eq!(layout_of(&env, &Type::Optional(alloc::boxed::Box::new(Type::Bool))).unwrap(), Layout::new(2, 1));
    }

    #[test]
    fn enum_is_tag() {
        let env = schema::parse("enum E { A, B, C }").unwrap();
        assert_eq!(layout_of(&env, &Type::Named("E".into())).unwrap(), Layout::new(4, 4));
    }

    #[test]
    fn nested_struct_aligns() {
        let env = schema::parse("struct Inner { a: i64, b: bool } struct Outer { x: bool, inner: Inner }").unwrap();
        // Inner: a@0(8), b@8(1) -> size 16 align 8. Outer: x@0(1), inner aligned 8 @8, size 8+16=24 align 8
        let outer = struct_layout(&env, "Outer", &mut Vec::new()).unwrap();
        assert_eq!(outer.fields[0].1, 0);
        assert_eq!(outer.fields[1].1, 8);
        assert_eq!(outer.layout, Layout::new(24, 8));
    }
}
