//! Flint's own type representation (M2) plus struct declarations, and the bridge
//! to the shared ABI layout.
//!
//! Value semantics + `ref T`: values are by-value (8-byte scalar here); a `ref T`
//! is a pointer to an lvalue (a local struct or another ref's field). Field access
//! on a `ref T` auto-dereferences (no `p.*`). This module owns struct layout for
//! codegen.

use crate::types::TypeEnv;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Flint type.
///
/// Integers carry their width and signedness (`Int { bits, signed }`), so the
/// backend can load/store exactly the right number of bytes and pick signed vs
/// unsigned compare/shift/div. `Bool` is a real 1-byte type. `usize`/`isize` are
/// `Int { bits: 64 }` (pointer width on our x86-64 targets). `i128`/`u128` are
/// rejected at parse time for now (they need a two-register ABI).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    /// Integer of `bits` width (8/16/32/64), signed or unsigned.
    Int { bits: u8, signed: bool },
    /// Boolean, 1 byte in memory, 0/1 in a register.
    Bool,
    /// A named struct (must be declared).
    Struct(String),
    /// Reference to a `T` (value semantics + explicit refs; auto-deref on field).
    Ref(alloc::boxed::Box<Ty>),
    /// Fixed-size array `[T; N]`.
    Array(alloc::boxed::Box<Ty>, usize),
    /// Dynamic list `[T]` (heap-backed, like every other core language).
    List(alloc::boxed::Box<Ty>),
}

impl Ty {
    /// The canonical 64-bit signed integer (the language's default numeric type).
    pub const I64: Ty = Ty::Int { bits: 64, signed: true };
    /// The canonical 64-bit unsigned integer (also `usize`/`u64`).
    pub const U64: Ty = Ty::Int { bits: 64, signed: false };
    pub const BOOL: Ty = Ty::Bool;

    pub fn is_int(&self) -> bool { matches!(self, Ty::Int { .. }) }
    pub fn bits(&self) -> Option<u8> { match self { Ty::Int { bits, .. } => Some(*bits), _ => None } }
    pub fn signed(&self) -> bool { matches!(self, Ty::Int { signed: true, .. }) }
    /// Width in bytes of the scalar; None for aggregates.
    pub fn scalar_bytes(&self) -> Option<usize> {
        match self { Ty::Int { bits, .. } => Some((*bits as usize) / 8), Ty::Bool => Some(1), _ => None }
    }
}

/// A declared struct: ordered fields with types.
#[derive(Clone, Debug)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
}

/// All struct declarations in a program + their computed layout.
#[derive(Default)]
pub struct TyCtx {
    pub structs: alloc::collections::BTreeMap<String, StructDef>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TyError {
    Unknown(String),
    NotAStruct(String),
    UnknownField(String, String),
}

impl TyCtx {
    pub fn new() -> Self { TyCtx { structs: alloc::collections::BTreeMap::new() } }

    pub fn declare(&mut self, def: StructDef) {
        self.structs.insert(def.name.clone(), def);
    }

    /// Byte size of a type (scalars 8/1, struct = sum of padded fields, ref = 8).
    pub fn size_of(&self, ty: &Ty) -> usize {
        match ty {
            Ty::Int { bits, .. } => (*bits as usize) / 8,
            Ty::Bool => 1,
            Ty::Ref(_) => 8,
            Ty::Array(elem, n) => self.size_of(elem) * n,
            Ty::List(_) => 8, // a list is a heap handle,
            Ty::Struct(n) => {
                let mut off = 0usize;
                let mut maxa = 1usize;
                if let Some(def) = self.structs.get(n) {
                    for (_, ft) in &def.fields {
                        let (sz, al) = self.size_align(ft);
                        off = align_up(off, al);
                        off += sz;
                        maxa = maxa.max(al);
                    }
                }
                align_up(off, maxa)
            }
        }
    }

    pub fn align_of(&self, ty: &Ty) -> usize {
        match ty {
            Ty::Int { bits, .. } => ((*bits as usize) / 8).max(1),
            Ty::Ref(_) => 8,
            Ty::Bool => 1,
            Ty::Array(elem, _) => self.align_of(elem),
            Ty::List(_) => 8,
            Ty::Struct(_) => {
                let mut maxa = 1usize;
                if let Ty::Struct(n) = ty {
                    if let Some(def) = self.structs.get(n) {
                        for (_, ft) in &def.fields { maxa = maxa.max(self.align_of(ft)); }
                    }
                }
                maxa
            }
        }
    }

    fn size_align(&self, ty: &Ty) -> (usize, usize) {
        (self.size_of(ty), self.align_of(ty))
    }

    /// Byte offset of `field` within struct `name`.
    pub fn field_offset(&self, name: &str, field: &str) -> Result<(usize, Ty), TyError> {
        let def = self.structs.get(name).ok_or_else(|| TyError::Unknown(name.to_string()))?;
        let mut off = 0usize;
        for (fname, ft) in &def.fields {
            let al = self.align_of(ft);
            off = align_up(off, al);
            if fname == field {
                return Ok((off, ft.clone()));
            }
            off += self.size_of(ft);
        }
        Err(TyError::UnknownField(name.to_string(), field.to_string()))
    }

    /// Field type lookup (for type-checking `p.field`).
    pub fn field_type(&self, name: &str, field: &str) -> Result<Ty, TyError> {
        let def = self.structs.get(name).ok_or_else(|| TyError::Unknown(name.to_string()))?;
        def.fields.iter().find(|(f, _)| f == field).map(|(_, t)| t.clone())
            .ok_or_else(|| TyError::UnknownField(name.to_string(), field.to_string()))
    }
}

fn align_up(off: usize, al: usize) -> usize { if al <= 1 { off } else { (off + al - 1) & !(al - 1) } }

/// Bridge: convert a Flint `Ty` to the shared schema `types::Type` (for ABI interop,
/// e.g. `export`ed library functions). Refs map to u64 handles across the ABI.
pub fn to_shared(ty: &Ty) -> crate::types::Type {
    match ty {
        Ty::Int { signed: true, bits: 64 } => crate::types::Type::I64,
        Ty::Int { signed: false, .. } => crate::types::Type::U64,
        Ty::Int { .. } => crate::types::Type::I64, // narrower ints widen to the shared i64 word
        Ty::Bool => crate::types::Type::Bool,
        Ty::Struct(n) => crate::types::Type::Named(n.clone()),
        Ty::Ref(_) => crate::types::Type::U64, // pointer/handle across the ABI
        Ty::Array(elem, _) | Ty::List(elem) => crate::types::Type::List(alloc::boxed::Box::new(to_shared(elem))),
    }
}

/// Canonical textual name of a type (inverse of `parse_ty_text`).
pub fn ty_text(t: &Ty) -> String {
    match t {
        Ty::Int { bits: 64, signed: true } => "i64".into(),
        Ty::Int { bits: 64, signed: false } => "u64".into(),
        Ty::Int { bits, signed } => alloc::format!("{}{}", if *signed { "i" } else { "u" }, bits),
        Ty::Bool => "bool".into(),
        Ty::Struct(n) => n.clone(),
        Ty::Ref(i) => alloc::format!("ref {}", ty_text(i)),
        Ty::Array(e, n) => alloc::format!("[{}; {}]", ty_text(e), n),
        Ty::List(e) => alloc::format!("[{}]", ty_text(e)),
    }
}

/// Map an integer type name (with aliases) to its `Ty`. Returns None if the name
/// is not an integer keyword. `size`/`uint`/`int`/`byte` are convenience aliases.
pub fn int_ty_from_name(t: &str) -> Option<Ty> {
    let mk = |bits: u8, signed: bool| Some(Ty::Int { bits, signed });
    match t {
        "i8" => mk(8, true), "i16" => mk(16, true), "i32" => mk(32, true), "i64" => mk(64, true),
        "u8" | "byte" | "ubyte" => mk(8, false),
        "u16" => mk(16, false), "u32" => mk(32, false), "u64" => mk(64, false),
        "usize" | "size" | "uint" => mk(64, false),
        "isize" | "sizei" | "int" => mk(64, true),
        // i128/u128 need a two-register ABI; rejected explicitly (see parse error).
        _ => None,
    }
}

/// Parse a Flint type from its textual form (shared by backend/frontend/module IR).
pub fn parse_ty_text(t: &str) -> Result<Ty, String> {
    let t = t.trim();
    if let Some(rest) = t.strip_prefix("ref ") {
        return Ok(Ty::Ref(alloc::boxed::Box::new(parse_ty_text(rest)?)));
    }
    if t.starts_with('[') && t.ends_with(']') {
        let inner = &t[1..t.len() - 1];
        if let Some(pos) = inner.rfind(';') {
            let elem = parse_ty_text(inner[..pos].trim())?;
            let n: usize = inner[pos + 1..].trim().parse().map_err(|_| "flint: bad array size".to_string())?;
            return Ok(Ty::Array(alloc::boxed::Box::new(elem), n));
        }
        // `[T]` — a dynamic list.
        return Ok(Ty::List(alloc::boxed::Box::new(parse_ty_text(inner.trim())?)));
    }
    if t == "bool" { return Ok(Ty::Bool); }
    if t == "i128" || t == "u128" {
        return Err(alloc::format!("flint: `{}` is not supported yet (needs a two-register ABI)", t));
    }
    if let Some(it) = int_ty_from_name(t) { return Ok(it); }
    if t == "str" {
        return Err("flint: `str` is not a Flint value type yet (strings cross the language boundary via the schema/marshal layer, not as in-language values)".to_string());
    }
    Ok(Ty::Struct(t.to_string()))
}


#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn ctx() -> TyCtx {
        let mut c = TyCtx::new();
        c.declare(StructDef { name: "Pair".into(), fields: vec![("a".into(), Ty::I64), ("b".into(), Ty::I64)] });
        c.declare(StructDef { name: "Mixed".into(), fields: vec![("flag".into(), Ty::Bool), ("n".into(), Ty::I64)] });
        c
    }

    #[test]
    fn sizes_and_aligns() {
        let c = ctx();
        assert_eq!(c.size_of(&Ty::I64), 8);
        assert_eq!(c.size_of(&Ty::Struct("Pair".into())), 16);
        assert_eq!(c.size_of(&Ty::Struct("Mixed".into())), 16);
        assert_eq!(c.align_of(&Ty::Struct("Mixed".into())), 8);
    }

    #[test]
    fn field_offsets() {
        let c = ctx();
        assert_eq!(c.field_offset("Pair", "a").unwrap().0, 0);
        assert_eq!(c.field_offset("Pair", "b").unwrap().0, 8);
        assert_eq!(c.field_offset("Mixed", "n").unwrap().0, 8);
    }

    #[test]
    fn unknown_field() {
        let c = ctx();
        assert!(matches!(c.field_offset("Pair", "zzz"), Err(TyError::UnknownField(_, _))));
    }

    #[test]
    fn integer_widths_and_aliases() {
        assert_eq!(parse_ty_text("u8").unwrap(), Ty::Int { bits: 8, signed: false });
        assert_eq!(parse_ty_text("i16").unwrap(), Ty::Int { bits: 16, signed: true });
        assert_eq!(parse_ty_text("u32").unwrap(), Ty::Int { bits: 32, signed: false });
        assert_eq!(parse_ty_text("usize").unwrap(), Ty::U64);
        assert_eq!(parse_ty_text("size").unwrap(), Ty::U64);
        assert_eq!(parse_ty_text("uint").unwrap(), Ty::U64);
        assert_eq!(parse_ty_text("isize").unwrap(), Ty::I64);
        assert_eq!(parse_ty_text("int").unwrap(), Ty::I64);
        assert_eq!(parse_ty_text("byte").unwrap(), Ty::Int { bits: 8, signed: false });
        assert_eq!(parse_ty_text("bool").unwrap(), Ty::Bool);
    }

    #[test]
    fn i128_is_rejected() {
        assert!(parse_ty_text("i128").is_err());
        assert!(parse_ty_text("u128").is_err());
    }

    #[test]
    fn mixed_width_struct_has_no_overlap() {
        let mut c = TyCtx::new();
        c.declare(StructDef { name: "W".into(), fields: vec![
            ("a".into(), parse_ty_text("u8").unwrap()),
            ("b".into(), parse_ty_text("u16").unwrap()),
            ("c".into(), parse_ty_text("u32").unwrap()),
            ("d".into(), parse_ty_text("u64").unwrap()),
        ]});
        assert_eq!(c.field_offset("W", "a").unwrap().0, 0);
        assert_eq!(c.field_offset("W", "b").unwrap().0, 2);
        assert_eq!(c.field_offset("W", "c").unwrap().0, 4);
        assert_eq!(c.field_offset("W", "d").unwrap().0, 8);
        assert_eq!(c.size_of(&Ty::Struct("W".into())), 16);
    }
}
