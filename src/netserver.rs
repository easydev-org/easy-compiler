//! NetServer — wire a `NetService` (from the network IDL) into a working HTTP
//! server, and generate handler scaffolds. Shared across every family language.
//!
//! Two pieces:
//!   1. **Runtime dispatch (no codegen).** `serve_http` composes the existing
//!      `Interface` stub + `serve_one` + the `http` adapter: an HTTP/1.1 request
//!      carries a stub frame, `serve_one` routes it to a `Handler` by method id,
//!      and the reply frame is wrapped as an HTTP response. This is the same table
//!      the whole family reuses — the server author only supplies a `Handler`.
//!   2. **Scaffold generator.** `scaffold(...)` emits a handler skeleton: one
//!      method arm per RPC in the service, ready for a language-side implementation.
//!      This is *source the developer fills in*, not machine code — consistent with
//!      the "no per-type codegen" rule (the dispatch itself stays a runtime table).
//!
//! Mapping: HTTP path `/svc/method` -> method index (for HTTP-native routing); but
//! the stub frame also carries the method id, so `serve_http` works regardless of
//! path. Streaming methods (`ServerStream`/`ClientStream`/`Bidi`) are flagged in the
//! scaffold but require HTTP/2 (see docs/net.md); unary maps to HTTP/1.1 today.

use crate::http::{serve_http_request, build_response};
use crate::net_idl::NetService;
use crate::stub::{serve_one, Handler, Interface, StubError};
use crate::marshal::Value;
use crate::types::RpcKind;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// SERVER, one HTTP exchange: parse the request, route its stub frame to `handler`
/// via `serve_one`, wrap the reply as HTTP. The ONE function an HTTP server loop
/// calls per request — language-agnostic.
pub fn serve_http(iface: &Interface, handler: &mut dyn Handler, raw: &[u8]) -> Vec<u8> {
    serve_http_request(raw, |body| {
        match serve_one(iface, handler, body) {
            Ok(reply) => reply,
            Err(_) => Vec::new(),
        }
    }, "application/octet-stream")
}

/// Route for an RPC method as an HTTP path: `/service/method`.
pub fn route(service: &str, method: &str) -> String {
    format!("/{}/{}", service, method)
}

/// A generated handler scaffold: a skeleton the developer fills in. Emits a Rust
/// `Handler` impl template (one `invoke` arm per method) plus per-language notes.
/// Purely textual — the runtime dispatch needs no codegen.
pub fn scaffold(svc: &NetService, lang: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("// Handler scaffold for service `{}` (lang: {})\n", svc.name, lang));
    out.push_str("// Fill in each arm. Unary methods work over HTTP/1.1 today; streaming\n");
    out.push_str("// methods (*) require HTTP/2 (see docs/net.md).\n\n");
    if lang == "rust" {
        out.push_str("impl Handler for "); out.push_str(&svc.name); out.push_str("Server {\n");
        out.push_str("    fn invoke(&mut self, method: u32, args: &[Value]) -> Option<Value> {\n");
        out.push_str("        match method {\n");
        for (id, m) in svc.methods.iter().enumerate() {
            let star = if m.kind == RpcKind::Unary { "" } else { "  // * streaming" };
            out.push_str(&format!("            {} => {{ // {}{}\n", id, m.name, star));
            out.push_str(&format!("                // req: {}, resp: {}\n", crate::types::type_name(&m.req), crate::types::type_name(&m.resp)));
            out.push_str("                todo!()\n            }\n");
        }
        out.push_str("            _ => None,\n        }\n    }\n}\n");
    } else {
        // generic (Flint/Basalt) note-style scaffold with the handler signatures.
        for (id, m) in svc.methods.iter().enumerate() {
            let star = if m.kind == RpcKind::Unary { "" } else { "  // streaming (needs HTTP/2)" };
            out.push_str(&format!("// method {}: {}  [{}]{}\n", id, m.name, kind_str(m.kind), star));
            out.push_str(&format!("//   {} -> {}\n", crate::types::type_name(&m.req), crate::types::type_name(&m.resp)));
        }
        out.push_str(&format!("\n// Serve loop (Flint/Basalt): {} handlers over `serve_http` + std/net.fl.\n", svc.methods.len()));
    }
    out
}

fn kind_str(k: RpcKind) -> &'static str {
    match k {
        RpcKind::Unary => "unary",
        RpcKind::ServerStream => "server-stream",
        RpcKind::ClientStream => "client-stream",
        RpcKind::Bidi => "bidi",
    }
}

/// Convenience for a 404 when a route is unknown at the HTTP layer.
pub fn not_found() -> Vec<u8> { build_response(404, "text/plain", b"not found") }

/// CLIENT — typed dispatch over a schema interface, by method NAME. Encodes args
/// per the interface (shared codec) and sends through any `Transport` (TCP, HTTP,
/// in-memory). The client-side twin of `serve_http`. Language-neutral: callers in
/// any family language just supply `Value`s.
pub struct NetClient<'a> {
    iface: &'a Interface<'a>,
}

impl<'a> NetClient<'a> {
    pub fn new(iface: &'a Interface<'a>) -> Self { NetClient { iface } }

    /// Resolve a method name to its id (services are ordered in the IDL).
    pub fn method_id(&self, name: &str) -> Option<u32> {
        self.iface.methods.iter().position(|m| m.name == name).map(|i| i as u32)
    }

    /// Unary call by name over a `Transport`.
    pub fn call<T: crate::stub::Transport>(&self, t: &mut T, name: &str, args: &[Value]) -> Result<Option<Value>, crate::stub::StubError> {
        let id = self.method_id(name).ok_or(crate::stub::StubError::UnknownMethod(0))?;
        self.iface.call(t, id, args)
    }
}

/// Generated client scaffold: a typed method stub per RPC the developer wraps.
pub fn scaffold_client(svc: &NetService, lang: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("// Client scaffold for service `{}` (lang: {})\n", svc.name, lang));
    out.push_str("// Each method sends a stub frame over a Transport (TCP/HTTP) and decodes the reply.\n\n");
    if lang == "rust" {
        out.push_str(&format!("struct {}Client<T: Transport> {{ iface: Interface<'static>, t: T }}\n", svc.name));
        for m in &svc.methods {
            let star = if m.kind == RpcKind::Unary { "" } else { "  // * streaming (HTTP/2)" };
            out.push_str(&format!("// fn {}(&mut self, ...) -> {}{}\n", m.name, crate::types::type_name(&m.resp), star));
        }
    } else {
        for (id, m) in svc.methods.iter().enumerate() {
            out.push_str(&format!("// client {}: {}  [{}] -> {}\n", id, m.name, kind_str(m.kind), crate::types::type_name(&m.resp)));
        }
        out.push_str("// call: client.call(transport, \"name\", args)\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net_idl;

    #[test]
    fn scaffold_lists_methods() {
        let m = net_idl::parse(
            "message U { id: u64 } service Repo { get(id: u64) -> U  watch(id: u64) -> stream U }",
        ).unwrap();
        let s = scaffold(&m.services[0], "rust");
        assert!(s.contains("impl Handler for RepoServer"));
        assert!(s.contains("// get"));
        assert!(s.contains("// watch  // * streaming"));
        let s2 = scaffold(&m.services[0], "flint");
        assert!(s2.contains("method 0: get"));
        assert!(s2.contains("method 1: watch"));
    }
}
