//! Network protocol IDL — the easy family's RPC/wire service description.
//!
//! This is the "network proto" surface: it declares messages, enums and a
//! `service` whose methods carry an **RPC shape** (unary / server-stream /
//! client-stream / bidi) and an **error type**. It lowers to the SHARED `Type` IR
//! (so messages are the same types every language already knows) plus a neutral
//! `NetService` descriptor (methods + RpcKind + error). From that descriptor:
//!   * a Basalt/Go-like server can be generated/checked, and
//!   * the same `stub`/`marshal`/`json` boundary carries the calls.
//!
//! Syntax (proto-flavored, extended for modern RPC):
//! ```proto
//! message User { id: u64 = 1, name: str = 2, email: str? = 3 }
//! enum Role { Admin, Member }
//! service UserService {
//!   get(id: u64) -> User                       // unary
//!   watch(id: u64) -> stream User               // server streaming
//!   upload(stream User) -> u64                 // client streaming
//!   chat(stream User) -> stream User           // bidirectional
//!   // every method may be fallible; the wire uses Result<T, Error>
//! }
//! ```
//! `stream T` marks a streaming side. Errors are uniform (`error { code: i64,
//! message: str }` available as the built-in `Error` message) — the family's
//! Result-not-throw rule applies at the network boundary too.

use crate::types::{RpcKind, Type, TypeDef, TypeEnv};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One RPC method with its shape.
#[derive(Clone, Debug, PartialEq)]
pub struct NetMethod {
    pub name: String,
    pub req: Type,
    pub resp: Type,
    pub kind: RpcKind,
    /// can the method fail? (always true in the family unless marked `!error`)
    pub fallible: bool,
}

/// A parsed network service.
#[derive(Clone, Debug, PartialEq)]
pub struct NetService {
    pub name: String,
    pub methods: Vec<NetMethod>,
}

#[derive(Default)]
pub struct NetModule {
    pub env: TypeEnv,
    pub services: Vec<NetService>,
}

// ---- lexer ----
#[derive(Clone, PartialEq, Debug)]
enum T {
    Message, Service, Enum, Stream, Ident(String), Colon, Comma, Semi, LBrace, RBrace,
    LBracket, RBracket, LParen, RParen, Question, Arrow, Eq, Int(u32), IntTy(String),
    Bool, Str,
}
fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b':' => { out.push(T::Colon); i += 1; }
            b',' => { out.push(T::Comma); i += 1; }
            b';' => { out.push(T::Semi); i += 1; }
            b'{' => { out.push(T::LBrace); i += 1; }
            b'}' => { out.push(T::RBrace); i += 1; }
            b'[' => { out.push(T::LBracket); i += 1; }
            b']' => { out.push(T::RBracket); i += 1; }
            b'?' => { out.push(T::Question); i += 1; }
            b'=' => { out.push(T::Eq); i += 1; }
            b'(' => { out.push(T::LParen); i += 1; }
            b')' => { out.push(T::RParen); i += 1; }
            b'-' if i + 1 < b.len() && b[i + 1] == b'>' => { out.push(T::Arrow); i += 2; }
            b'/' if i + 1 < b.len() && b[i + 1] == b'/' => { while i < b.len() && b[i] != b'\n' { i += 1; } }
            b'0'..=b'9' => { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; }
                out.push(T::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().map_err(|_| "net: bad int".to_string())?)); }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => { let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                out.push(match w {
                    "message" => T::Message, "service" => T::Service, "enum" => T::Enum, "stream" => T::Stream,
                    "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "usize" | "isize" | "size" | "uint" | "int" | "byte" => T::IntTy(w.to_string()),
                    "bool" => T::Bool, "str" => T::Str,
                    _ => T::Ident(w.to_string()),
                }); }
            _ => return Err(format!("net: unexpected byte 0x{:02x}", c)),
        }
    }
    Ok(out)
}

struct P { t: Vec<T>, i: usize }
impl P {
    fn peek(&self) -> Option<&T> { self.t.get(self.i) }
    fn bump(&mut self) -> Option<T> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn eat(&mut self, w: &T) -> Result<(), String> {
        if self.peek() == Some(w) { self.i += 1; Ok(()) } else { Err(format!("net: expected {:?}, got {:?}", w, self.peek())) }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.peek().cloned() { Some(T::Ident(s)) => { self.i += 1; Ok(s) } o => Err(format!("net: expected ident, got {:?}", o)) }
    }
    fn skip_tag(&mut self) { if let Some(T::Eq) = self.peek() { self.i += 1; if let Some(T::Int(_)) = self.peek() { self.i += 1; } } }
}

fn parse_type(p: &mut P) -> Result<Type, String> {
    let base = match p.peek().cloned() {
        Some(T::IntTy(n)) => { p.i += 1; crate::flint_ty::int_ty_from_name(&n).map(|t| match t { crate::flint_ty::Ty::Int { bits, signed } => Type::Int { bits, signed }, _ => Type::I64 }).unwrap_or(Type::I64) }
        Some(T::Bool) => { p.i += 1; Type::Bool }
        Some(T::Str) => { p.i += 1; Type::Str }
        Some(T::LBracket) => { p.i += 1; let inner = parse_type(p)?; p.eat(&T::RBracket)?; Type::List(alloc::boxed::Box::new(inner)) }
        Some(T::Ident(n)) => { p.i += 1; Type::Named(n) }
        o => return Err(format!("net: expected type, got {:?}", o)),
    };
    // trailing '?' -> Optional
    if let Some(T::Question) = p.peek() { p.i += 1; Ok(Type::Optional(alloc::boxed::Box::new(base))) } else { Ok(base) }
}

/// Parse a full network IDL module: messages, enums, and services.
pub fn parse(src: &str) -> Result<NetModule, String> {
    let toks = lex(src)?;
    let mut p = P { t: toks, i: 0 };
    let mut m = NetModule::default();
    while p.peek().is_some() {
        match p.peek().cloned() {
            Some(T::Message) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&T::LBrace)?;
                let mut fields = Vec::new();
                while p.peek() != Some(&T::RBrace) {
                    let f = p.ident()?;
                    p.eat(&T::Colon)?;
                    let ty = parse_type(&mut p)?;
                    p.skip_tag();
                    fields.push((f, ty));
                    if let Some(T::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&T::RBrace)?;
                m.env.define(&name, TypeDef::Struct { params: Vec::new(), fields }).map_err(|e| format!("net: {:?}", e))?;
            }
            Some(T::Enum) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&T::LBrace)?;
                let mut variants = Vec::new();
                while p.peek() != Some(&T::RBrace) {
                    variants.push(p.ident()?);
                    if let Some(T::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&T::RBrace)?;
                m.env.define(&name, TypeDef::Enum { variants }).map_err(|e| format!("net: {:?}", e))?;
            }
            Some(T::Service) => {
                p.i += 1;
                let name = p.ident()?;
                p.eat(&T::LBrace)?;
                let mut methods = Vec::new();
                while p.peek() != Some(&T::RBrace) {
                    let mname = p.ident()?;
                    p.eat(&T::LParen)?;
                    let req_stream = if let Some(T::Stream) = p.peek() { p.i += 1; true } else { false };
                    if let (Some(T::Ident(_)), Some(T::Colon)) = (p.peek().cloned(), p.t.get(p.i + 1).cloned()) { p.i += 1; p.eat(&T::Colon)?; }
                    let req = parse_type(&mut p)?;
                    p.eat(&T::RParen)?;
                    p.eat(&T::Arrow)?;
                    let resp_stream = if let Some(T::Stream) = p.peek() { p.i += 1; true } else { false };
                    let resp = parse_type(&mut p)?;
                    if let Some(T::Semi) = p.peek() { p.i += 1; }
                    let kind = match (req_stream, resp_stream) {
                        (false, false) => RpcKind::Unary,
                        (false, true) => RpcKind::ServerStream,
                        (true, false) => RpcKind::ClientStream,
                        (true, true) => RpcKind::Bidi,
                    };
                    methods.push(NetMethod { name: mname, req, resp, kind, fallible: true });
                }
                p.eat(&T::RBrace)?;
                m.services.push(NetService { name, methods });
            }
            o => return Err(format!("net: expected message/enum/service, got {:?}", o)),
        }
    }
    Ok(m)
}

impl NetService {
    /// A short human description of the RPC shape, for docs/manifests.
    pub fn kind_str(k: RpcKind) -> &'static str {
        match k { RpcKind::Unary => "unary", RpcKind::ServerStream => "server-stream",
                 RpcKind::ClientStream => "client-stream", RpcKind::Bidi => "bidi" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const SRC: &str = "
        message User { id: u64 = 1, name: str = 2, email: str? = 3 }
        enum Role { Admin, Member }
        service UserService {
            get(id: u64) -> User
            watch(id: u64) -> stream User
            upload(stream User) -> u64
            chat(stream User) -> stream User
        }
    ";

    #[test]
    fn parses_messages_types_into_shared_ir() {
        let m = parse(SRC).unwrap();
        assert!(matches!(m.env.get("User"), Some(TypeDef::Struct { .. })));
        assert!(matches!(m.env.get("Role"), Some(TypeDef::Enum { .. })));
    }

    #[test]
    fn classifies_all_four_rpc_kinds() {
        let m = parse(SRC).unwrap();
        let svc = &m.services[0];
        assert_eq!(svc.name, "UserService");
        let kinds: Vec<RpcKind> = svc.methods.iter().map(|x| x.kind).collect();
        assert_eq!(kinds, vec![RpcKind::Unary, RpcKind::ServerStream, RpcKind::ClientStream, RpcKind::Bidi]);
        assert_eq!(svc.methods[0].name, "get");
        assert_eq!(svc.methods[0].req, Type::U64);
        assert_eq!(svc.methods[0].resp, Type::Named("User".into()));
    }

    #[test]
    fn optional_field_is_optional() {
        let m = parse(SRC).unwrap();
        if let Some(TypeDef::Struct { fields, .. }) = m.env.get("User") {
            assert!(matches!(fields[2].1, Type::Optional(_)));
        } else { panic!() }
    }
}
