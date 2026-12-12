//! Boundary marshalling — the concrete cross-runtime boundary.
//!
//! Different language runtimes (Go-like GC, Python-like dynamic, Zig-like manual)
//! cannot share each other's objects, so a value crossing a language boundary is
//! *flattened to a canonical byte encoding* per the shared schema Type IR, then
//! decoded on the other side. This module implements that encoding for the core
//! types, with a stable little-endian layout that any runtime can implement.
//!
//! Encoding (canonical, self-describing enough to round-trip):
//!   i64/u64 : 8 bytes LE
//!   bool    : 1 byte (0/1)
//!   str     : u32 length + UTF-8 bytes
//!   optional: 1 byte tag (0=none,1=some) + payload if some
//!   list    : u32 count + count * element encoding
//!   named   : encoded via its TypeDef (struct = fields in order; enum = u32 tag)

use crate::types::{Type, TypeDef, TypeEnv};
use alloc::string::String;
use alloc::vec::Vec;

/// A dynamic value crossing a boundary. Field/variant names are not carried on
/// the wire; only the schema-defined order matters.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    I64(i64),
    U64(u64),
    /// IEEE-754 float. Carries f64; f32 is narrowed on encode/decode per the type's bits.
    Float(f64),
    /// An opaque handle id (u64). Crosses the boundary as a plain id; the object stays module-side.
    Handle(u64),
    Bool(bool),
    Str(String),
    None,
    Some(alloc::boxed::Box<Value>),
    List(Vec<Value>),
    /// A struct: values in TypeDef field order.
    Struct(Vec<Value>),
    /// An enum: the variant index.
    Enum(u32),
}

#[derive(Debug, PartialEq, Eq)]
pub enum MarshalError {
    Unknown(String),
    TypeMismatch,
    Truncated,
    BadTag,
}

/// Encode `v` as `ty` into `out` (canonical LE layout).
pub fn encode(env: &TypeEnv, ty: &Type, v: &Value, out: &mut Vec<u8>) -> Result<(), MarshalError> {
    match (ty, v) {
        (Type::Int { bits, signed }, v) => {
            // Take the integer (from I64 or U64), emit `bits/8` little-endian bytes.
            let raw: u64 = match v { Value::I64(x) => *x as u64, Value::U64(x) => *x, _ => return Err(MarshalError::TypeMismatch) };
            let n = (*bits as usize) / 8;
            let bytes = raw.to_le_bytes();
            out.extend_from_slice(&bytes[..n]);
            Ok(())
        }
        (Type::Float { bits }, Value::Float(x)) => {
            // LE, per width: f32 = 4 bytes, f64 = 8 bytes.
            if *bits == 32 { out.extend_from_slice(&(*x as f32).to_bits().to_le_bytes()); }
            else { out.extend_from_slice(&x.to_bits().to_le_bytes()); }
            Ok(())
        }
        (Type::Handle, Value::Handle(id)) => { out.extend_from_slice(&id.to_le_bytes()); Ok(()) }
        (Type::Bool, Value::Bool(b)) => { out.push(if *b { 1 } else { 0 }); Ok(()) }
        (Type::Str, Value::Str(s)) => {
            out.extend_from_slice(&(s.len() as u32).to_le_bytes());
            out.extend_from_slice(s.as_bytes());
            Ok(())
        }
        (Type::Result(ok, err), Value::Enum(tag)) => {
            // tag 0 = Ok, 1 = Err ; encoding here only carries the discriminant for
            // the type-shape (payloads are encoded via Ok/Err helper values below).
            out.push(*tag as u8);
            let _ = (ok, err);
            Ok(())
        }
        (Type::Optional(inner), Value::None) => { out.push(0); Ok(()) }
        (Type::Optional(inner), Value::Some(boxed)) => {
            out.push(1);
            encode(env, inner, boxed, out)
        }
        (Type::List(elem), Value::List(items)) => {
            out.extend_from_slice(&(items.len() as u32).to_le_bytes());
            for it in items {
                encode(env, elem, it, out)?;
            }
            Ok(())
        }
        (Type::Named(n), v) => {
            let def = env.get(n).ok_or_else(|| MarshalError::Unknown(n.clone()))?;
            match (def, v) {
                (TypeDef::Struct { fields, .. }, Value::Struct(vals)) => {
                    if fields.len() != vals.len() { return Err(MarshalError::TypeMismatch); }
                    for ((_, ft), fv) in fields.iter().zip(vals.iter()) {
                        encode(env, ft, fv, out)?;
                    }
                    Ok(())
                }
                (TypeDef::Enum { variants }, Value::Enum(tag)) => {
                    if (*tag as usize) >= variants.len() { return Err(MarshalError::BadTag); }
                    out.extend_from_slice(&tag.to_le_bytes());
                    Ok(())
                }
                (TypeDef::Interface { .. }, _) | (TypeDef::Library { .. }, _) => Err(MarshalError::TypeMismatch),
                _ => Err(MarshalError::TypeMismatch),
            }
        }
        _ => Err(MarshalError::TypeMismatch),
    }
}

/// Decode a value of type `ty` from the front of `buf`, advancing `pos`.
pub fn decode(env: &TypeEnv, ty: &Type, buf: &[u8], pos: &mut usize) -> Result<Value, MarshalError> {
    fn need(buf: &[u8], pos: usize, n: usize) -> Result<(), MarshalError> {
        if pos + n > buf.len() { Err(MarshalError::Truncated) } else { Ok(()) }
    }
    match ty {
        Type::Int { bits, signed } => {
            let n = (*bits as usize) / 8;
            need(buf, *pos, n)?;
            let mut a = [0u8; 8];
            a[..n].copy_from_slice(&buf[*pos..*pos + n]);
            *pos += n;
            let raw = u64::from_le_bytes(a);
            if *signed {
                // sign-extend from the actual width (32-bit -2 must decode to -2).
                let shift = 64 - (*bits as u32);
                Ok(Value::I64(((raw << shift) as i64) >> shift))
            } else { Ok(Value::U64(raw)) }
        }
        Type::Float { bits } => {
            let n = (*bits as usize) / 8;
            need(buf, *pos, n)?;
            let v = if *bits == 32 {
                let raw = u32::from_le_bytes([buf[*pos],buf[*pos+1],buf[*pos+2],buf[*pos+3]]);
                f32::from_bits(raw) as f64
            } else {
                let mut a = [0u8; 8]; a.copy_from_slice(&buf[*pos..*pos+8]);
                f64::from_bits(u64::from_le_bytes(a))
            };
            *pos += n;
            Ok(Value::Float(v))
        }
        Type::Handle => {
            need(buf, *pos, 8)?;
            let mut a = [0u8; 8]; a.copy_from_slice(&buf[*pos..*pos+8]);
            *pos += 8;
            Ok(Value::Handle(u64::from_le_bytes(a)))
        }
        Type::Bool => { need(buf, *pos, 1)?; let b = buf[*pos] != 0; *pos+=1; Ok(Value::Bool(b)) }
        Type::Str => {
            need(buf, *pos, 4)?;
            let len = u32::from_le_bytes([buf[*pos],buf[*pos+1],buf[*pos+2],buf[*pos+3]]) as usize;
            *pos += 4;
            need(buf, *pos, len)?;
            let s = core::str::from_utf8(&buf[*pos..*pos+len]).map_err(|_| MarshalError::TypeMismatch)?.into();
            *pos += len;
            Ok(Value::Str(s))
        }
        Type::Param(n) => Err(MarshalError::Unknown(n.clone())),
        Type::Result(_, _) => {
            // discriminant only; payload decoding is context-specific (Ok/Err).
            need(buf, *pos, 1)?;
            let tag = buf[*pos] as u32; *pos += 1;
            if tag > 1 { return Err(MarshalError::BadTag); }
            Ok(Value::Enum(tag))
        }
        Type::Optional(inner) => {
            need(buf, *pos, 1)?;
            let tag = buf[*pos]; *pos += 1;
            match tag {
                0 => Ok(Value::None),
                1 => Ok(Value::Some(alloc::boxed::Box::new(decode(env, inner, buf, pos)?))),
                _ => Err(MarshalError::BadTag),
            }
        }
        Type::List(elem) => {
            need(buf, *pos, 4)?;
            let n = u32::from_le_bytes([buf[*pos],buf[*pos+1],buf[*pos+2],buf[*pos+3]]) as usize;
            *pos += 4;
            let mut items = Vec::with_capacity(n.min(1024));
            for _ in 0..n {
                items.push(decode(env, elem, buf, pos)?);
            }
            Ok(Value::List(items))
        }
        Type::Named(name) => {
            let def = env.get(name).ok_or_else(|| MarshalError::Unknown(name.clone()))?;
            match def {
                TypeDef::Struct { fields, .. } => {
                    let mut vals = Vec::with_capacity(fields.len());
                    for (_, ft) in fields {
                        vals.push(decode(env, ft, buf, pos)?);
                    }
                    Ok(Value::Struct(vals))
                }
                TypeDef::Enum { variants } => {
                    need(buf, *pos, 4)?;
                    let tag = u32::from_le_bytes([buf[*pos],buf[*pos+1],buf[*pos+2],buf[*pos+3]]);
                    *pos += 4;
                    if (tag as usize) >= variants.len() { return Err(MarshalError::BadTag); }
                    Ok(Value::Enum(tag))
                }
                TypeDef::Interface { .. } | TypeDef::Library { .. } => Err(MarshalError::TypeMismatch),
            }
        }
    }
}

/// Convenience: encode then decode must round-trip (checked in tests / callers).
pub fn roundtrip(env: &TypeEnv, ty: &Type, v: &Value) -> Result<Value, MarshalError> {
    let mut buf = Vec::new();
    encode(env, ty, v, &mut buf)?;
    let mut pos = 0;
    decode(env, ty, &buf, &mut pos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;
    use alloc::vec;

    #[test]
    fn width_int_roundtrip() {
        let env = schema::parse("struct Dummy { x: i64 }").unwrap();
        // u8: 1 byte on the wire, value preserved
        let mut out = Vec::new();
        encode(&env, &Type::int(8, false), &Value::U64(255), &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0], 255);
        let mut pos = 0;
        assert_eq!(decode(&env, &Type::int(8, false), &out, &mut pos).unwrap(), Value::U64(255));
        // i32 negative: 4 bytes, sign preserved
        let mut out2 = Vec::new();
        encode(&env, &Type::int(32, true), &Value::I64(-2), &mut out2).unwrap();
        assert_eq!(out2.len(), 4);
        let mut p2 = 0;
        assert_eq!(decode(&env, &Type::int(32, true), &out2, &mut p2).unwrap(), Value::I64(-2));
        // u16: exactly 2 bytes
        let mut out3 = Vec::new();
        encode(&env, &Type::int(16, false), &Value::U64(60000), &mut out3).unwrap();
        assert_eq!(out3.len(), 2);
    }

    #[test]
    fn scalar_roundtrip() {
        let env = schema::parse("struct Dummy { x: i64 }").unwrap();
        assert_eq!(roundtrip(&env, &Type::I64, &Value::I64(-5)).unwrap(), Value::I64(-5));
        assert_eq!(roundtrip(&env, &Type::Bool, &Value::Bool(true)).unwrap(), Value::Bool(true));
        assert_eq!(roundtrip(&env, &Type::Str, &Value::Str("hi".into())).unwrap(), Value::Str("hi".into()));
    }

    #[test]
    fn struct_roundtrip_across_boundary() {
        let env = schema::parse("struct User { id: i64, name: str, email: str? }").unwrap();
        // User { id=7, name="ann", email=None }
        let v = Value::Struct(vec![
            Value::I64(7),
            Value::Str("ann".into()),
            Value::None,
        ]);
        let got = roundtrip(&env, &Type::Named("User".into()), &v).unwrap();
        assert_eq!(got, v);
        // with Some(email)
        let v2 = Value::Struct(vec![
            Value::I64(8),
            Value::Str("bob".into()),
            Value::Some(alloc::boxed::Box::new(Value::Str("bob@x".into()))),
        ]);
        assert_eq!(roundtrip(&env, &Type::Named("User".into()), &v2).unwrap(), v2);
    }

    #[test]
    fn list_and_enum_roundtrip() {
        let env = schema::parse("enum Role { Admin, Member } struct Team { roles: [Role] }").unwrap();
        let v = Value::Struct(vec![Value::List(vec![Value::Enum(0), Value::Enum(1)])]);
        assert_eq!(roundtrip(&env, &Type::Named("Team".into()), &v).unwrap(), v);
    }

    #[test]
    fn bad_enum_tag_rejected() {
        let env = schema::parse("enum Role { Admin, Member }").unwrap();
        let mut buf = Vec::new();
        // tag 5 is out of range
        assert_eq!(
            encode(&env, &Type::Named("Role".into()), &Value::Enum(5), &mut buf),
            Err(MarshalError::BadTag)
        );
    }

    #[test]
    fn truncated_rejected() {
        let env = schema::parse("struct U { x: i64 }").unwrap();
        let buf = [1u8, 2, 3]; // too short for i64
        let mut pos = 0;
        assert_eq!(decode(&env, &Type::I64, &buf, &mut pos), Err(MarshalError::Truncated));
    }
}
