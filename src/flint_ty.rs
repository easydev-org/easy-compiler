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
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    I64,
    Bool,
    /// A named struct (must be declared).
    Struct(String),
    /// Reference to a `T` (value semantics + explicit refs; auto-deref on field).
    Ref(alloc::boxed::Box<Ty>),
    /// Fixed-size array `[T; N]`.
    Array(alloc::boxed::Box<Ty>, usize),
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
            Ty::I64 => 8,
            Ty::Bool => 1,
            Ty::Ref(_) => 8,
            Ty::Array(elem, n) => self.size_of(elem) * n,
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
            Ty::I64 | Ty::Ref(_) => 8,
            Ty::Bool => 1,
            Ty::Array(elem, _) => self.align_of(elem),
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
        Ty::I64 => crate::types::Type::I64,
        Ty::Bool => crate::types::Type::Bool,
        Ty::Struct(n) => crate::types::Type::Named(n.clone()),
        Ty::Ref(_) => crate::types::Type::U64, // pointer/handle across the ABI
        Ty::Array(elem, _) => crate::types::Type::List(alloc::boxed::Box::new(to_shared(elem))),
    }
}

#[allow(unused_imports)]
use TypeEnv as _TypeEnv;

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
        // Mixed: flag(0..1), n aligned to 8 ->16 .. 24 ; size 24 align 8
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
    }
    Ok(match t {
        "i64" => Ty::I64,
        "bool" => Ty::Bool,
        other => Ty::Struct(other.to_string()),
    })
}
