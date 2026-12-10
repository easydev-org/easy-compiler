//! Interface stub layer — turns a schema `interface` into transparent
//! cross-runtime calls.
//!
//! A schema declares an interface once:
//! ```text
//! interface KvStore {
//!   get(key: str) -> str?;
//!   put(key: str, val: str) -> bool;
//! }
//! ```
//! This module generates a **dispatch table** from that interface:
//!   * the **client stub** packs `(method_id, args...)` into bytes with the shared
//!     `marshal` codec and hands them to a transport;
//!   * the **server stub** decodes bytes, routes to the method handler, marshals
//!     the reply.
//!
//! The transport is abstract (`Transport` trait), so the same generated stubs run
//! over easyos capability IPC, an in-process channel, or a test harness. This is
//! the "no separate buf step — generate at compile time" mechanism, done as a
//! runtime table the compiler emits instead of source strings.

use crate::marshal::{decode, encode, MarshalError, Value};
use crate::types::{Method, Type, TypeEnv, TypeDef};
use alloc::string::String;
use alloc::vec::Vec;

/// The wire model of one call: method id + positional args.
pub struct Call<'a> {
    pub method: u32,
    pub args: Vec<Value>,
    pub _ty: &'a TypeEnv,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StubError {
    UnknownInterface(String),
    UnknownMethod(u32),
    Arity,
    Marshal(MarshalError),
}

impl From<MarshalError> for StubError {
    fn from(e: MarshalError) -> Self { StubError::Marshal(e) }
}

/// A generated stub for one interface, bound to a TypeEnv.
pub struct Interface<'a> {
    pub iface_name: String,
    pub methods: Vec<Method>,
    pub env: &'a TypeEnv,
}

impl<'a> Interface<'a> {
    /// Build a stub from a schema interface by name.
    pub fn new(env: &'a TypeEnv, name: &str) -> Result<Self, StubError> {
        match env.get(name) {
            Some(TypeDef::Interface { methods }) => Ok(Interface {
                iface_name: name.into(),
                methods: methods.clone(),
                env,
            }),
            _ => Err(StubError::UnknownInterface(name.into())),
        }
    }

    fn method(&self, id: u32) -> Result<&Method, StubError> {
        self.methods.get(id as usize).ok_or(StubError::UnknownMethod(id))
    }

    /// CLIENT STUB: encode a call `(method_id, args)` into wire bytes.
    /// Layout: u32 method_id, then each arg marshalled per its declared type.
    pub fn client_encode(&self, method: u32, args: &[Value]) -> Result<Vec<u8>, StubError> {
        let m = self.method(method)?;
        if m.params.len() != args.len() { return Err(StubError::Arity); }
        let mut out = Vec::new();
        out.extend_from_slice(&method.to_le_bytes());
        for ((_, ty), v) in m.params.iter().zip(args.iter()) {
            encode(self.env, ty, v, &mut out)?;
        }
        Ok(out)
    }

    /// SERVER STUB: decode a call into (method_id, args). The server then invokes
    /// its implementation and replies via `server_encode_reply`.
    pub fn server_decode(&self, bytes: &[u8]) -> Result<(u32, Vec<Value>), StubError> {
        let mut pos = 0usize;
        if bytes.len() < 4 { return Err(StubError::Marshal(MarshalError::Truncated)); }
        let method = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        pos += 4;
        let m = self.method(method)?;
        let mut args = Vec::with_capacity(m.params.len());
        for (_, ty) in &m.params {
            args.push(decode(self.env, ty, bytes, &mut pos)?);
        }
        Ok((method, args))
    }

    /// SERVER STUB: encode a reply per the method's declared return type.
    pub fn server_encode_reply(&self, method: u32, ret: Option<&Value>) -> Result<Vec<u8>, StubError> {
        let m = self.method(method)?;
        let mut out = Vec::new();
        match (&m.ret, ret) {
            (None, _) => {}
            (Some(ty), Some(v)) => encode(self.env, ty, v, &mut out)?,
            (Some(_), None) => return Err(StubError::Arity),
        }
        Ok(out)
    }

    /// CLIENT STUB: decode the reply.
    pub fn client_decode_reply(&self, method: u32, bytes: &[u8]) -> Result<Option<Value>, StubError> {
        let m = self.method(method)?;
        match &m.ret {
            None => Ok(None),
            Some(ty) => {
                let mut pos = 0;
                Ok(Some(decode(self.env, ty, bytes, &mut pos)?))
            }
        }
    }

    /// Full client-side call over a transport: encode, send, receive, decode.
    pub fn call<T: Transport>(
        &self,
        t: &mut T,
        method: u32,
        args: &[Value],
    ) -> Result<Option<Value>, StubError> {
        let req = self.client_encode(method, args)?;
        let reply = t.request(&req);
        self.client_decode_reply(method, &reply)
    }
}

/// Transport abstraction: the only I/O a client stub needs. In easyos this is an
/// Endpoint capability; in tests it's an in-memory channel. MUST be infallible
/// for the prototype (request returns the reply bytes).
pub trait Transport {
    fn request(&mut self, req: &[u8]) -> Vec<u8>;
}

/// A handler a server implements for one interface method: given args, return
/// the reply value (None for void).
pub trait Handler {
    fn invoke(&mut self, method: u32, args: &[Value]) -> Option<Value>;
}

/// SERVER STUB driver: decode a request, run the handler, encode the reply.
/// This is the one function a generated server main-loop calls per message.
pub fn serve_one(
    iface: &Interface,
    handler: &mut dyn Handler,
    req: &[u8],
) -> Result<Vec<u8>, StubError> {
    let (method, args) = iface.server_decode(req)?;
    let ret = handler.invoke(method, &args);
    iface.server_encode_reply(method, ret.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;
    use alloc::{boxed::Box, string::ToString, vec};

    const SCHEMA: &str = "
        interface KvStore {
            get(key: str) -> str?;
            put(key: str, val: str) -> bool;
            clear() -> bool;
        }
    ";

    // A server implementation (would be written in any language at the boundary).
    struct Kv { m: Vec<(String, String)> }
    impl Handler for Kv {
        fn invoke(&mut self, method: u32, args: &[Value]) -> Option<Value> {
            match method {
                0 => { // get(key) -> str?
                    let key = match &args[0] { Value::Str(s) => s.clone(), _ => return None };
                    let v = self.m.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone());
                    Some(match v {
                        Some(s) => Value::Some(Box::new(Value::Str(s))),
                        None => Value::None,
                    })
                }
                1 => { // put(key, val) -> bool
                    let (k, v) = match (&args[0], &args[1]) {
                        (Value::Str(a), Value::Str(b)) => (a.clone(), b.clone()),
                        _ => return Some(Value::Bool(false)),
                    };
                    self.m.retain(|(kk, _)| *kk != k);
                    self.m.push((k, v));
                    Some(Value::Bool(true))
                }
                2 => { self.m.clear(); Some(Value::Bool(true)) } // clear
                _ => None,
            }
        }
    }

    #[test]
    fn interface_parses() {
        let env = schema::parse(SCHEMA).unwrap();
        let i = Interface::new(&env, "KvStore").unwrap();
        assert_eq!(i.methods.len(), 3);
        assert_eq!(i.methods[0].name, "get");
        assert!(i.methods[0].ret.is_some());
        assert!(i.methods[2].ret.is_some());
    }

    #[test]
    fn full_stub_roundtrip_put_then_get() {
        let env = schema::parse(SCHEMA).unwrap();
        let i = Interface::new(&env, "KvStore").unwrap();
        let mut srv = Kv { m: vec![] };

        // CLIENT: put("k","v") -> bool true
        let req = i.client_encode(1, &[Value::Str("k".into()), Value::Str("v".into())]).unwrap();
        // SERVER: handle it
        let reply = serve_one(&i, &mut srv, &req).unwrap();
        // CLIENT: decode reply
        let r = i.client_decode_reply(1, &reply).unwrap();
        assert_eq!(r, Some(Value::Bool(true)));

        // CLIENT: get("k") -> Some("v")
        let req = i.client_encode(0, &[Value::Str("k".into())]).unwrap();
        let reply = serve_one(&i, &mut srv, &req).unwrap();
        let r = i.client_decode_reply(0, &reply).unwrap();
        assert_eq!(r, Some(Value::Some(Box::new(Value::Str("v".into())))));

        // CLIENT: get("missing") -> None
        let req = i.client_encode(0, &[Value::Str("missing".into())]).unwrap();
        let reply = serve_one(&i, &mut srv, &req).unwrap();
        let r = i.client_decode_reply(0, &reply).unwrap();
        assert_eq!(r, Some(Value::None));
    }

    #[test]
    fn arity_mismatch_rejected() {
        let env = schema::parse(SCHEMA).unwrap();
        let i = Interface::new(&env, "KvStore").unwrap();
        // put needs 2 args
        assert_eq!(i.client_encode(1, &[Value::Str("only".into())]).unwrap_err(), StubError::Arity);
    }

    #[test]
    fn unknown_method_rejected() {
        let env = schema::parse(SCHEMA).unwrap();
        let i = Interface::new(&env, "KvStore").unwrap();
        assert_eq!(i.client_encode(9, &[]).unwrap_err(), StubError::UnknownMethod(9));
    }

    #[test]
    fn unknown_interface_rejected() {
        let env = schema::parse(SCHEMA).unwrap();
        assert!(matches!(Interface::new(&env, "Nope"), Err(StubError::UnknownInterface(_))));
    }
}
