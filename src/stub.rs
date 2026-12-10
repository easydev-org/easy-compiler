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
use alloc::string::{String, ToString};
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
    Json(crate::json::JsonError),
}

impl From<MarshalError> for StubError {
    fn from(e: MarshalError) -> Self { StubError::Marshal(e) }
}
impl From<crate::json::JsonError> for StubError {
    fn from(e: crate::json::JsonError) -> Self { StubError::Json(e) }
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

    // ---- JSON boundary (Scheme 1: serialization happens AT the boundary) ------
    //
    // The same interface, over a JSON wire instead of the binary layout. Still a
    // runtime table driven by the schema `Method` list — NO code generation, NO
    // per-type source, NO local typed bindings. JSON text is produced/consumed
    // only here, at the boundary; programs never call a JSON codec directly.
    //
    // Wire: {"m":<method id>,"args":[<arg JSON per param type>,...]}

    /// CLIENT (JSON): encode a call as a JSON object.
    pub fn client_encode_json(&self, method: u32, args: &[Value]) -> Result<String, StubError> {
        let m = self.method(method)?;
        if m.params.len() != args.len() { return Err(StubError::Arity); }
        let mut out = String::new();
        out.push_str(&alloc::format!("{{\"m\":{},", method));
        out.push_str("\"args\":[");
        for (i, ((_, ty), v)) in m.params.iter().zip(args.iter()).enumerate() {
            if i > 0 { out.push(','); }
            crate::json::encode(self.env, ty, v, &mut out).map_err(StubError::Json)?;
        }
        out.push_str("]}");
        Ok(out)
    }

    /// SERVER (JSON): decode a JSON call into (method_id, args).
    pub fn server_decode_json(&self, text: &str) -> Result<(u32, Vec<Value>), StubError> {
        // tiny JSON object reader via the shared parser primitives.
        let (method, args_json) = parse_call_json(text)?;
        let m = self.method(method)?;
        let mut items = JsonArr::new(&args_json);
        let mut args = Vec::with_capacity(m.params.len());
        for (_, ty) in &m.params {
            let raw = items.next().ok_or(StubError::Arity)?;
            args.push(crate::json::decode(self.env, ty, &raw).map_err(StubError::Json)?);
        }
        Ok((method, args))
    }

    /// SERVER (JSON): encode a reply as JSON per the declared return type.
    pub fn server_encode_reply_json(&self, method: u32, ret: Option<&Value>) -> Result<String, StubError> {
        let m = self.method(method)?;
        match (&m.ret, ret) {
            (None, _) => Ok("null".to_string()),
            (Some(ty), Some(v)) => {
                let mut out = String::new();
                crate::json::encode(self.env, ty, v, &mut out).map_err(StubError::Json)?;
                Ok(out)
            }
            (Some(_), None) => Err(StubError::Arity),
        }
    }

    /// CLIENT (JSON): decode a JSON reply.
    pub fn client_decode_reply_json(&self, method: u32, text: &str) -> Result<Option<Value>, StubError> {
        let m = self.method(method)?;
        match &m.ret {
            None => Ok(None),
            Some(ty) => Ok(Some(crate::json::decode(self.env, ty, text).map_err(StubError::Json)?)),
        }
    }

    /// Full JSON-boundary call over a text transport.
    pub fn call_json<T: TextTransport>(&self, t: &mut T, method: u32, args: &[Value]) -> Result<Option<Value>, StubError> {
        let req = self.client_encode_json(method, args)?;
        let reply = t.request_text(&req);
        self.client_decode_reply_json(method, &reply)
    }
}

/// A transport that exchanges JSON text (e.g. an HTTP/WebSocket endpoint, a log,
/// a cross-process pipe). The same interface, a different wire surface.
pub trait TextTransport {
    fn request_text(&mut self, req: &str) -> String;
}

/// Split `{"m":N,"args":[...]}` into the method id and the JSON array text.
fn parse_call_json(text: &str) -> Result<(u32, String), StubError> {
    let t = text.trim();
    let body = t.strip_prefix('{').and_then(|x| x.strip_suffix('}'))
        .ok_or_else(|| StubError::Json(crate::json::JsonError::BadJson("call object".into())))?;
    // find `"m":` then the number; then `"args":` then the array (balanced).
    let mi = body.find("\"m\"").ok_or_else(|| StubError::Json(crate::json::JsonError::BadJson("no m".into())))?;
    let after = &body[mi + 3..];
    let colon = after.find(':').ok_or_else(|| StubError::Json(crate::json::JsonError::BadJson("no :".into())))?;
    let rest = after[colon + 1..].trim_start();
    let num_end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    let method: u32 = rest[..num_end].parse().map_err(|_| StubError::Json(crate::json::JsonError::BadJson("bad method id".into())))?;
    // args array: from first '[' to its matching ']'.
    let ai = body.find("\"args\"").ok_or_else(|| StubError::Json(crate::json::JsonError::BadJson("no args".into())))?;
    let arr = &body[ai..];
    let lb = arr.find('[').ok_or_else(|| StubError::Json(crate::json::JsonError::BadJson("no [".into())))?;
    let mut depth = 0i32; let mut end = None;
    for (k, c) in arr[lb..].char_indices() {
        match c { '[' => depth += 1, ']' => { depth -= 1; if depth == 0 { end = Some(lb + k); break; } }, _ => {} }
    }
    let end = end.ok_or_else(|| StubError::Json(crate::json::JsonError::BadJson("unbalanced [".into())))?;
    Ok((method, arr[lb..=end].to_string()))
}

/// Iterate over the top-level elements of a JSON array text.
struct JsonArr { items: Vec<String>, i: usize }
impl JsonArr {
    fn new(arr: &str) -> Self {
        let t = arr.trim().trim_start_matches('[').trim_end_matches(']');
        let mut items = Vec::new();
        let bytes = t.as_bytes(); let mut depth = 0i32; let mut start = 0usize; let mut instr = false; let mut esc = false;
        for (k, &b) in bytes.iter().enumerate() {
            if instr {
                if esc { esc = false; }
                else if b == b'\\' { esc = true; }
                else if b == b'"' { instr = false; }
                continue;
            }
            match b {
                b'"' => instr = true,
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth -= 1,
                b',' if depth == 0 => { items.push(t[start..k].trim().to_string()); start = k + 1; }
                _ => {}
            }
        }
        let tail = t[start..].trim();
        if !tail.is_empty() { items.push(tail.to_string()); }
        JsonArr { items, i: 0 }
    }
    fn next(&mut self) -> Option<String> { let v = self.items.get(self.i).cloned(); self.i += 1; v }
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
