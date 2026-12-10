# Networking — one shared stack, per-language drivers

Networking follows the same "reuse by layer" rule as atomics/JSON/fibers. The
ladder:

```
application  HTTP/1.1 (src/http.rs)            ← shared lib (once, all languages)
             HTTP/2 / HTTP/3 QUIC              ← later milestones (see below)
contract     schema interface + marshal/JSON    ← shared (net_idl/stub/json)
transport    Transport { request(&[u8])->Vec<u8> } ← shared seam
byte pump    TCP sockets + framing (std/net.fl)  ← shared (once)
system       socket/bind/listen/accept/send/recv syscalls ← kernel
```

Only the **topmost language SDK** (how you *drive* it: `go handle(conn)` in Basalt,
a sync loop in Flint, `async` later) is per-language. Everything below is shared.

## TCP + framing (`std/net.fl`, Flint over syscalls)

`std/net.fl` implements real TCP in pure Flint via syscalls (`socket=41, bind=49,
listen=50, accept=43, connect=42, send=44, recv=45, close=3`), with **length-
prefixed framing** (`net_send_frame`/`net_recv_frame`: u32 LE length + payload).
`examples/tcp_echo.fl`: forks a server, a client connects over 127.0.0.1, sends a
framed message, server echoes it +1 → exit 42. Verified.

## HTTP/1.1 adapter (`src/http.rs`)

`HttpTransport<T: Transport>` wraps ANY inner transport and speaks HTTP/1.1: a stub
request becomes a `POST` body; the response body is the stub reply. So the whole
schema/stub/marshal stack rides over HTTP unchanged — `Interface::call` works with
`HttpTransport` exactly as with a raw socket. Also `parse_request`/`build_response`/
`serve_http_request` for the server side. Scope v0: request-line + headers +
Content-Length body (no chunked/keep-alive — those, plus HPACK/streams, are HTTP/2).

Verified: `schema_rpc_over_http1` drives a schema interface `call` through
`HttpTransport` → `serve_http_request` → `serve_one` and back, identical value.

## HTTP/2 and HTTP/3 — the honest ladder

- **HTTP/1.1** — done (shared adapter). Unary RPC maps cleanly here.
- **HTTP/2** — a real protocol project: binary framing, **HPACK** header compression,
  **streams/multiplexing**, flow control. Multiplexing *needs* concurrency — it maps
  onto Basalt's fibers (or a future async executor). Only here do server-stream /
  client-stream / bidi map to HTTP/2 streams (`net_idl` already classifies them).
  A dedicated milestone, not a header tweak.
- **HTTP/3 / QUIC** — a different class of problem: QUIC embeds reliable transport
  (loss detection, retransmit), congestion control (CUBIC/BBR), and TLS 1.3. Writing
  it from scratch is months-to-years. **We do not self-implement QUIC.** Realistic
  path: none on easyos; on Linux, possibly a vendored no_std-ized QUIC, or an
  external proxy. Documented as an explicit out-of-scope boundary, not a promise.

## What a family language provides

Each language writes only the driver:
- **Flint**: synchronous `serve()`/`connect()` loop (std/net.fl).
- **Basalt**: `go handle(conn)` per connection via the fiber scheduler.
- **future async language**: `await conn` via its executor.
The bytes, framing, HTTP framing, schema codec, and RPC shapes are shared.
