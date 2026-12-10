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

## Handler scaffold + server dispatch (`src/netserver.rs`)

From a network IDL `service`, the server side is two things:
- **Runtime dispatch (no codegen):** `serve_http(iface, handler, raw)` composes the
  shared pieces — parse HTTP (`http`), route the stub frame to `serve_one`, wrap the
  reply as HTTP. The server author only supplies a `Handler`. This is the same table
  every family language reuses; it is NOT generated code.
- **Scaffold generator:** `easyc --gen-handlers <proto> <service> [rust|flint]`
  emits a handler skeleton — one arm per RPC, with req/resp types and streaming
  flags — that the developer fills in. It's *source you implement*, which keeps the
  "no per-type codegen" rule (dispatch stays a runtime table).

```
$ easyc --gen-handlers examples/users.proto UserService rust
impl Handler for UserServiceServer {
    fn invoke(&mut self, method: u32, args: &[Value]) -> Option<Value> {
        match method {
            0 => { // get      req: u64, resp: User ... todo!() }
            1 => { // watch  // * streaming ... todo!() }
            ...
```

Verified end-to-end: `main.rs::netserver_serve_http_dispatches` drives
`Interface::call` → `HttpTransport` → `serve_http` → `serve_one` → handler and back
with an identical value; and a raw HTTP request through `serve_http` yields a 200.

So a full server is: `std/net.fl` (TCP) + request loop + `serve_http(iface, handler)`
+ a filled-in `Handler` from the scaffold. Unary over HTTP/1.1 today; streaming
methods are flagged and land with HTTP/2.

## Client side (`NetClient` + client scaffold)

The boundary is symmetric. `NetClient::new(&iface)` gives a **client by method
name** over any `Transport` (TCP/HTTP/in-memory): `client.call(&mut t, "echo",
&[value])` encodes args with the shared codec, sends, decodes the reply — the twin
of `serve_http`.

- `easyc --gen-handlers <proto> <service> client` emits a typed **client scaffold**
  (one method per RPC the developer wraps over a Transport).
- Full path verified end-to-end over a REAL socket:
  `main.rs::schema_rpc_over_real_tcp` — a `TcpHttp` Transport (HTTP POST over a fresh
  TCP connection) + `NetClient::call("echo", …)` → real server thread running
  `serve_http` + `Handler` → identical value back. (Content-Length-framed reads on
  both sides; no EOF race.)

So a complete client is: `std/net.fl` (TCP) + `HttpTransport`/`TcpHttp` +
`NetClient` + a filled-in client scaffold. Same schema, same codec, both directions:

```
server:  accept -> recv HTTP -> serve_http(iface, handler) -> send HTTP
client:  NetClient::call(t, "method", args) -> encode -> send -> decode -> Value
```

## Cross-language interop over one TCP protocol (`examples/interop/`)

Three DIFFERENT runtimes speak the same wire protocol:

| role | language | runtime |
|---|---|---|
| **server** | Flint `.fl` | compiled ELF, `std/net.fl` |
| **client** | Opal `.op` | bytecode VM + host TCP (CPython-`socket`-style) |
| **client** | Basalt `.bas` | Go-like, compiled ELF, `std/net.fl` |

Protocol: a line request; the Flint server replies with the request's byte length
as a decimal line. Verified:

```
Flint server  <-- "hello"  Opal client    => "5"
Flint server  <-- "hello"  Basalt client  => 53 ('5')
```

Opal reaches the network through its **host**: `opal::Host` trait
(`net_connect/net_send/net_recv_line/net_close`); the CLI supplies a real
`TcpHost` (std TCP), tests can supply a mock. This is the honest model for an
interpreted language — the runtime calls into its host stdlib, like Python's C
`socket` module. No syscalls in the VM.

Why this matters: it demonstrates the charter's core claim end-to-end — **one TCP
line protocol + one schema/codec story, driven by three unrelated runtimes**. The
schema boundary (for structured RPC) sits on the same transport via `stub`/`marshal`/
`NetClient`/`serve_http`; this demo uses a plain line protocol to keep the three
languages' drivers minimal, but the transport is identical.

Basalt gained `--import` and `.` in its token set to reuse `std/net.fl`;
`easyc --basalt <f>.bas --import std/net.fl` links the network module in-image.
