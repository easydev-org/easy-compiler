//! HTTP/1.1 — the shared application-protocol adapter over the family's
//! `Transport` boundary. Written ONCE; every family language reuses it.
//!
//! This is the HTTP/1.1 rung of the protocol ladder (docs/net.md): HTTP is an
//! application protocol on top of a byte transport, so — exactly like the JSON
//! codec — it is a *shared library*, not a language feature. The schema/stub/
//! marshal layer (`src/stub.rs`) is unchanged; only the `Transport` impl differs.
//!
//! `HttpTransport<T>` wraps any inner `Transport` (the TCP framed transport, an
//! in-memory channel, an easyos capability endpoint, ...) and speaks HTTP/1.1:
//!   - client: a stub request becomes `POST <path> ... \r\n\r\n<body=frame>`;
//!             the reply body is the stub reply frame.
//!   - server: parse the request, expose its body as the frame, wrap the reply
//!             frame as `200 OK \r\n\r\n<body>`.
//!
//! Scope (v0): HTTP/1.1 request-line + headers + Content-Length body. No chunked,
//! no keep-alive pipelining, no HPACK/streams (those are HTTP/2 — a separate
//! milestone). This is deliberately honest: unary RPC maps cleanly to HTTP/1.1;
//! streaming maps to HTTP/2 later.

use crate::stub::Transport;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, PartialEq, Eq)]
pub enum HttpError {
    MalformedRequestLine,
    MalformedHeader,
    MissingContentLength,
    BadLength,
}

/// A parsed HTTP/1.1 request (only what the boundary needs).
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        let n = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| k.to_ascii_lowercase() == n).map(|(_, v)| v.as_str())
    }
}

/// Serialize a request to HTTP/1.1 bytes (Content-Length framed, Connection: close).
pub fn build_request(method: &str, path: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut s = String::new();
    s.push_str(&format!("{} {} HTTP/1.1\r\n", method, path));
    s.push_str("Host: local\r\n");
    s.push_str(&format!("Content-Type: {}\r\n", content_type));
    s.push_str("Connection: close\r\n");
    s.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut out = s.into_bytes();
    out.extend_from_slice(body);
    out
}

/// Parse an HTTP/1.1 request from raw bytes.
pub fn parse_request(raw: &[u8]) -> Result<Request, HttpError> {
    // split header block from body at \r\n\r\n
    let sep = find(raw, b"\r\n\r\n").ok_or(HttpError::MalformedRequestLine)?;
    let head = core::str::from_utf8(&raw[..sep]).map_err(|_| HttpError::MalformedHeader)?;
    let body = raw[sep + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let mut rl = lines.next().ok_or(HttpError::MalformedRequestLine)?.split_whitespace();
    let method = rl.next().ok_or(HttpError::MalformedRequestLine)?.to_string();
    let path = rl.next().ok_or(HttpError::MalformedRequestLine)?.to_string();
    let _ver = rl.next().ok_or(HttpError::MalformedRequestLine)?;
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() { continue; }
        let (k, v) = line.split_once(':').ok_or(HttpError::MalformedHeader)?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let req = Request { method, path, headers, body };
    // verify Content-Length if present (body already sliced by framing)
    if let Some(cl) = req.header("content-length") {
        let n: usize = cl.trim().parse().map_err(|_| HttpError::BadLength)?;
        if n != req.body.len() { return Err(HttpError::BadLength); }
    }
    Ok(req)
}

/// Build a complete HTTP/1.1 response with a body (200 OK by default).
pub fn build_response(status: u16, content_type: &str, body: &[u8]) -> Vec<u8> {
    let reason = match status { 200 => "OK", 400 => "Bad Request", 404 => "Not Found", 500 => "Internal Server Error", _ => "OK" };
    let mut s = String::new();
    s.push_str(&format!("HTTP/1.1 {} {}\r\n", status, reason));
    s.push_str(&format!("Content-Type: {}\r\n", content_type));
    s.push_str("Connection: close\r\n");
    s.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut out = s.into_bytes();
    out.extend_from_slice(body);
    out
}

/// Parse a response; returns (status, body).
pub fn parse_response(raw: &[u8]) -> Result<(u16, Vec<u8>), HttpError> {
    let sep = find(raw, b"\r\n\r\n").ok_or(HttpError::MalformedRequestLine)?;
    let head = core::str::from_utf8(&raw[..sep]).map_err(|_| HttpError::MalformedHeader)?;
    let status_line = head.lines().next().ok_or(HttpError::MalformedRequestLine)?;
    let mut it = status_line.split_whitespace();
    let _ver = it.next().ok_or(HttpError::MalformedRequestLine)?;
    let status: u16 = it.next().ok_or(HttpError::MalformedRequestLine)?.parse().map_err(|_| HttpError::MalformedRequestLine)?;
    Ok((status, raw[sep + 4..].to_vec()))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() { return None; }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

/// A `Transport` that speaks HTTP/1.1 over an inner byte transport. The stub's
/// request bytes become the HTTP body of a POST; the HTTP response body becomes the
/// stub's reply. So `Interface::call` works unchanged over HTTP/1.1.
pub struct HttpTransport<T: Transport> {
    inner: T,
    path: String,
    content_type: String,
}

impl<T: Transport> HttpTransport<T> {
    pub fn new(inner: T, path: &str, content_type: &str) -> Self {
        HttpTransport { inner, path: path.to_string(), content_type: content_type.to_string() }
    }
}

impl<T: Transport> Transport for HttpTransport<T> {
    fn request(&mut self, req: &[u8]) -> Vec<u8> {
        let wire = build_request("POST", &self.path, &self.content_type, req);
        let resp = self.inner.request(&wire);
        match parse_response(&resp) {
            Ok((_status, body)) => body,
            Err(_) => Vec::new(),
        }
    }
}

/// SERVER side: given an HTTP request's raw bytes and a handler closure that maps
/// the request BODY (a stub frame) to a reply frame, produce an HTTP response.
pub fn serve_http_request<F: FnMut(&[u8]) -> Vec<u8>>(raw: &[u8], mut handler: F, content_type: &str) -> Vec<u8> {
    match parse_request(raw) {
        Ok(req) => {
            let reply = handler(&req.body);
            build_response(200, content_type, &reply)
        }
        Err(_) => build_response(400, "text/plain", b"bad request"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn roundtrip_request() {
        let raw = build_request("POST", "/rpc", "application/octet-stream", &[1, 2, 3, 4]);
        let req = parse_request(&raw).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/rpc");
        assert_eq!(req.body, vec![1, 2, 3, 4]);
        assert_eq!(req.header("content-length"), Some("4"));
        assert_eq!(req.header("Content-Type"), Some("application/octet-stream"));
    }

    #[test]
    fn roundtrip_response() {
        let raw = build_response(200, "application/json", b"{\"ok\":1}");
        let (st, body) = parse_response(&raw).unwrap();
        assert_eq!(st, 200);
        assert_eq!(body, b"{\"ok\":1}");
    }

    #[test]
    fn http_transport_carries_stub_frame() {
        // inner transport: pretend wire; echo the body as the reply body.
        struct Echo;
        impl Transport for Echo {
            fn request(&mut self, req: &[u8]) -> Vec<u8> {
                // server: parse request, echo body inside a 200 response
                let r = parse_request(req).unwrap();
                let mut echoed = r.body.clone();
                echoed.reverse();
                build_response(200, "application/octet-stream", &echoed)
            }
        }
        let mut t = HttpTransport::new(Echo, "/stub", "application/octet-stream");
        let reply = t.request(&[10, 20, 30]);
        assert_eq!(reply, vec![30, 20, 10]);
    }

    #[test]
    fn serve_one_maps_body_to_reply() {
        let raw = build_request("POST", "/rpc", "application/octet-stream", &[7, 7]);
        let resp = serve_http_request(&raw, |body| {
            // a stub server would call serve_one here; we just echo+1
            let mut v = body.to_vec();
            if let Some(b) = v.first_mut() { *b += 1; }
            v
        }, "application/octet-stream");
        let (st, body) = parse_response(&resp).unwrap();
        assert_eq!(st, 200);
        assert_eq!(body, vec![8, 7]);
    }

    #[test]
    fn malformed_request_is_rejected() {
        assert!(parse_request(b"garbage").is_err());
    }
}
