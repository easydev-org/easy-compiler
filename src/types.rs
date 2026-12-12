//! Shared Type IR — the single source of truth for types across languages.
//!
//! Multi-language interop rests on ONE canonical type representation that every
//! frontend (easy, a DB-schema DSL, a wire-proto DSL, ...) lowers to and checks
//! against. Types are declared once (in a schema) and *imported*; surfaces never
//! redefine them.
//!
//! This is the minimal viable core: primitives, nominal structs/enums, plus the
//! two composite constructors every boundary needs — `optional` (nullable) and
//! `list`. It is intentionally small but *shared*: the point of the prototype is
//! that a schema-defined type is visible to, and type-checked in, another
//! language's frontend.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A type expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    /// Integer of `bits` width (8/16/32/64), signed or unsigned. i128/u128 are
    /// rejected upstream (they need a two-register ABI; the "closed unsigned
    /// range" trick that a Python-like runtime uses doesn't apply to 128-bit).
    Int { bits: u8, signed: bool },
    /// IEEE-754 floating point: `bits` is 32 or 64 (f32/f64). Additive to ABI v1
    /// (new type; existing byte layouts unchanged). Little-endian on the wire.
    Float { bits: u8 },
    Bool,
    Str,
    /// Reference to a nominal type defined in a schema (struct/enum).
    Named(String),
    /// `T?` — nullable; the universal bridge for SQL NULL / proto optional.
    Optional(alloc::boxed::Box<Type>),
    /// `[T]` — a sequence; bridges repeated/array columns and lists.
    List(alloc::boxed::Box<Type>),
    /// A generic type parameter placeholder (`T` in `struct Page<T>`). Only valid
    /// inside a generic template; each language instantiates it per-language.
    Param(String),
    /// `Result<T, E>` — the family's ONE error channel (no exceptions/throw).
    /// On the wire: { tag: 0=Ok(payload T) | 1=Err(payload E) }.
    Result(alloc::boxed::Box<Type>, alloc::boxed::Box<Type>),
    /// An **opaque handle** to a complex object owned by the exporting module (a closure, an
    /// async task, a class instance, a stateful resource). The ABI never sees the object's layout:
    /// the u64 is a module-scoped id and all operations go through boundary functions. This is how
    /// high-level features cross the boundary WITHOUT the ABI expressing them. Layout u64 = 8/8.
    /// Additive to ABI v1 (a new leaf type; existing bytes unchanged).
    Handle,
}

pub fn type_name(t: &Type) -> alloc::string::String {
    match t {
        Type::Int { bits, signed } => alloc::format!("{}{}", if *signed { "i" } else { "u" }, bits),
        Type::Float { bits } => alloc::format!("f{}", bits),
        Type::Bool => "bool".into(),
        Type::Str => "str".into(),
        Type::Named(n) => n.clone(),
        Type::Optional(i) => alloc::format!("{}?", type_name(i)),
        Type::List(i) => alloc::format!("[{}]", type_name(i)),
        Type::Result(ok, err) => alloc::format!("Result<{}, {}>", type_name(ok), type_name(err)),
        Type::Handle => "handle".into(),
        Type::Param(n) => n.clone(),
    }
}

impl Type {
    pub const I64: Type = Type::Int { bits: 64, signed: true };
    pub const U64: Type = Type::Int { bits: 64, signed: false };
    pub const F32: Type = Type::Float { bits: 32 };
    pub const F64: Type = Type::Float { bits: 64 };
    pub const HANDLE: Type = Type::Handle;
    pub fn int(bits: u8, signed: bool) -> Type { Type::Int { bits, signed } }
    pub fn is_int(&self) -> bool { matches!(self, Type::Int { .. }) }
    pub fn bits(&self) -> Option<u8> { match self { Type::Int { bits, .. } => Some(*bits), _ => None } }
    pub fn signed(&self) -> bool { matches!(self, Type::Int { signed: true, .. }) }
    /// Storage width in bytes of a scalar primitive.
    pub fn scalar_bytes(&self) -> Option<usize> {
        match self { Type::Int { bits, .. } => Some((*bits as usize) / 8), Type::Float { bits } => Some((*bits as usize) / 8), Type::Bool => Some(1), Type::Handle => Some(8), _ => None }
    }
}

/// A named type definition in a schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeDef {
    Struct { params: Vec<String>, fields: Vec<(String, Type)> },
    Enum { variants: Vec<String> },
    /// A cross-language interface: callable methods with typed params + return.
    /// The stub generator turns this into client/server marshalling stubs.
    Interface { methods: Vec<Method> },
    /// A library of C-ABI family exports (a zig-like / no-runtime provider that any
    /// language can FFI-call directly). Methods use only family-ABI-safe types.
    Library { functions: Vec<ExternFn> },
}

/// A C-ABI family export (no GC objects: scalars, str, opaque pointers via u64).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternFn {
    pub name: String,
    pub params: Vec<(String, Type)>,
    pub ret: Option<Type>,
}

/// One method in an interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Method {
    pub name: String,
    pub params: Vec<(String, Type)>,
    pub ret: Option<Type>,
}

/// The RPC shape of a network service method (proto `stream` mapping).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RpcKind {
    Unary,        // 1 request -> 1 response
    ServerStream, // 1 request -> many responses
    ClientStream, // many requests -> 1 response
    Bidi,         // many <-> many
}

/// The set of types available to a unit of compilation (one or more schemas).
#[derive(Clone, Debug, Default)]
pub struct TypeEnv {
    defs: BTreeMap<String, TypeDef>,
    /// Generic type-parameter names declared by `struct X<T, ...>`. They are valid
    /// placeholders in field types at the IDL level; each language instantiates
    /// them. They are never concrete boundary types on their own.
    generics: alloc::collections::BTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TypeError {
    Duplicate(String),
    Unknown(String),
    EmptyEnum(String),
    EmptyStruct(String),
    DuplicateField(String, String),
}

impl TypeEnv {
    pub fn new() -> Self {
        TypeEnv { defs: BTreeMap::new(), generics: alloc::collections::BTreeSet::new() }
    }

    /// Register a definition, rejecting duplicates.
    pub fn define(&mut self, name: &str, def: TypeDef) -> Result<(), TypeError> {
        if self.defs.contains_key(name) {
            return Err(TypeError::Duplicate(name.to_string()));
        }
        match &def {
            TypeDef::Enum { variants } if variants.is_empty() => {
                return Err(TypeError::EmptyEnum(name.to_string()))
            }
            TypeDef::Struct { fields, .. } if fields.is_empty() => {
                return Err(TypeError::EmptyStruct(name.to_string()))
            }
            TypeDef::Struct { fields, .. } => {
                let mut seen = alloc::collections::BTreeSet::new();
                for (f, _) in fields {
                    if !seen.insert(f.clone()) {
                        return Err(TypeError::DuplicateField(name.to_string(), f.clone()));
                    }
                }
            }
            _ => {}
        }
        self.defs.insert(name.to_string(), def);
        Ok(())
    }

    /// Register generic type-parameter names valid as placeholders.
    pub fn declare_generics(&mut self, ps: &[alloc::string::String]) {
        for p in ps { self.generics.insert(p.clone()); }
    }

    pub fn get(&self, name: &str) -> Option<&TypeDef> {
        self.defs.get(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.defs.keys()
    }

    /// Verify every type reference inside this env resolves to a defined name.
    /// (Allows forward references within one schema set.)
    pub fn validate(&self) -> Result<(), TypeError> {
        for def in self.defs.values() {
            match def {
                TypeDef::Struct { fields, .. } => {
                    for (_, t) in fields {
                        self.check_type(t)?;
                    }
                }
                TypeDef::Enum { .. } => {}
                TypeDef::Interface { methods } => {
                    for m in methods {
                        for (_, t) in &m.params { self.check_type(t)?; }
                        if let Some(t) = &m.ret { self.check_type(t)?; }
                    }
                }
                TypeDef::Library { functions } => {
                    for f in functions {
                        for (_, t) in &f.params { self.check_type(t)?; }
                        if let Some(t) = &f.ret { self.check_type(t)?; }
                    }
                }
            }
        }
        Ok(())
    }

    /// Check a single type expression: named types must be defined; recurse into
    /// optional/list.
    pub fn check_type(&self, t: &Type) -> Result<(), TypeError> {
        match t {
            Type::Int { .. } | Type::Float { .. } | Type::Bool | Type::Str | Type::Handle | Type::Param(_) => Ok(()),
            Type::Named(n) => {
                if self.defs.contains_key(n) || self.generics.contains(n) {
                    Ok(())
                } else {
                    Err(TypeError::Unknown(n.clone()))
                }
            }
            Type::Optional(inner) | Type::List(inner) => self.check_type(inner),
            Type::Result(ok, err) => { self.check_type(ok)?; self.check_type(err) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn define_and_lookup() {
        let mut env = TypeEnv::new();
        env.define("Id", TypeDef::Struct { params: vec![], fields: vec![("v".to_string(), Type::I64)] }).unwrap();
        assert!(matches!(env.get("Id"), Some(TypeDef::Struct { .. })));
    }

    #[test]
    fn duplicate_rejected() {
        let mut env = TypeEnv::new();
        env.define("T", TypeDef::Enum { variants: vec!["A".into()] }).unwrap();
        assert_eq!(
            env.define("T", TypeDef::Enum { variants: vec!["B".into()] }),
            Err(TypeError::Duplicate("T".into()))
        );
    }

    #[test]
    fn forward_reference_and_validate() {
        let mut env = TypeEnv::new();
        // User references Role before Role is defined — allowed, validated later.
        env.define("User", TypeDef::Struct { params: vec![],
            fields: vec![
                ("id".to_string(), Type::I64),
                ("role".to_string(), Type::Named("Role".to_string())),
            ],
        }).unwrap();
        // missing Role -> validate fails
        assert_eq!(env.validate(), Err(TypeError::Unknown("Role".to_string())));
        env.define("Role", TypeDef::Enum { variants: vec!["Admin".into(), "User".into()] }).unwrap();
        assert_eq!(env.validate(), Ok(()));
    }

    #[test]
    fn nullable_and_list_checked() {
        let mut env = TypeEnv::new();
        env.define("M", TypeDef::Struct { params: vec![],
            fields: vec![
                ("n".to_string(), Type::Optional(alloc::boxed::Box::new(Type::Named("Gone".into())))),
                ("xs".to_string(), Type::List(alloc::boxed::Box::new(Type::I64))),
            ],
        }).unwrap();
        // optional's inner named type is missing
        assert_eq!(env.validate(), Err(TypeError::Unknown("Gone".to_string())));
    }
}
