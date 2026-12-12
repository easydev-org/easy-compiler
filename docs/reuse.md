# Reusable capabilities — implement once, reuse family-wide (by layer)

"Can a std-library-grade capability (JSON, atomic, hashmap…) be written once and
reused by every downstream language?" — **Yes, but the reuse point depends on the
capability's *essence*. Putting it in the wrong layer gives fake reuse (each
language re-writes it anyway).**

| capability | essence | reused at | every language? |
|---|---|---|---|
| atomic, memcpy, syscall, fp | machine primitive | **backend intrinsic** | yes |
| JSON, protobuf, DB row codec | schema-driven encode/decode | **Type IR + marshal layer** | yes, all schema types |
| hashmap / btree / arena / string builder | value algorithm over words/bytes/handles | **one canonical module over the family ABI** | runtime-compatible languages |
| `HashMap<K,V>`, `json::from<User>()` surface | language idiom | **each language's std wrapper** | per language (thin) |

## 1. Backend intrinsics (implemented) — atomic
`atomic_load/store/add/sub/xchg/cas/fence` live in `src/backend.rs` (cranelift
`atomic_*`/`fence`), sequentially consistent, real `lock xadd`/`lock cmpxchg`/
`mfence`. **The primitive is shared**; `AtomicU64`/`SpinLock` are per-language
surfaces (`std/atomic.fl`). A Rust-like frontend wraps the SAME intrinsics as
`AtomicU64::compare_exchange(Ordering)`.

## 2. Schema-driven codecs (implemented) — JSON
JSON is *not* a language feature — it is a mapping `(Value, Type) -> text`. Since
every language shares the Type IR, the STRUCTURE is written **once** in
`src/json.rs` and serves every language and every schema type:
`--json-roundtrip <schema> <type>` proves a full encode→decode round-trip for any
schema type (structs, `str?`, lists, enums, `Result`, Unicode + escapes). A
language only supplies a thin binding to move its native values to/from
`marshal::Value`; the JSON shape is decided here, identically for all. The binary
twin of this is `src/marshal.rs` — same `Value`, same `Type`, different surface.

## 3. Value algorithms over the ABI (the hashmap pattern)
Hashmap/btree/etc. are algorithms over words/bytes/handles. Write ONE canonical
core (Faleth is the natural provider — no GC to fight), export it over the **family
ABI**, and each language's `HashMap<K,V>` is a thin generic shell (monomorphized in
that language) calling the core. Honest limit: this only pays off for
**runtime-compatible** languages (link in-image); a GC/dynamic runtime either uses
handles/marshalling (too slow per lookup) or its own native map.

## Discipline (so "reuse" is real)
1. Layer by **essence**, not convenience (JSON→schema layer, hashmap→ABI module,
   atomic→backend).
2. Shared cores assume **runtime compatibility** and **clear ownership**
   (caller-allocated or paired-free return buffers; never hand a raw pointer to a
   GC runtime).
3. Generics are each language's sugar; the shared core stays monomorphic
   (words/bytes/handles).

All three mechanisms already exist here: backend intrinsics (atomic), Type
IR/marshal (json), Module IR + in-image linking + family ABI (hashmap cores), and
`std/` modules prove plain-Faleth libraries compose.

## Case 3 in practice: std/hashmap.fl (one algorithm, thin typed shell)

`std/hashmap.fl` contains the hash-map **algorithm once**, monomorphic over words
(`HMap: i64 -> i64`, open addressing + linear probing, capacity 64). `MapI64` is a
**thin typed shell** over it — in Faleth values are words so the shell is nearly a
pass-through; a GC/dynamic language writes its own `HashMap<K,V>` shell (with hash/
eq callbacks and its own storage) that calls the *same core discipline*. So:
"algorithm written once, typed surface per language." `examples/hashmap_std.fl`
→ 249 (values 149 + size 3). Honest limit (docs/reuse.md §3): this directly links
only for runtime-compatible languages.

## Case 2 end-to-end: JSON across the stub boundary

`main.rs::json_over_stub_cross_language_roundtrip` proves the shared JSON codec and
the marshalled boundary cooperate: a `User { id:u64, name:str, email:str?, roles:
[str] }` is client-encoded through the interface stub, the server decodes it, re-
emits/re-parses it as JSON with the **shared** codec (`src/json.rs`), and the reply
decodes back to the identical value — over both the raw stub and a full `Transport`
call. One schema type, one JSON structure, any pair of family languages.

## Scheme 1 realised: serialization happens AT the boundary (no codegen, no bindings)

Decision: do **not** generate per-type JSON code and do **not** hand-write local
`to_value/from_value` bindings. Instead the boundary itself is the serialization
point. `src/stub.rs` now speaks both wires for the SAME interface:

- binary layout (`client_encode`/`server_decode`/…), and
- **JSON** (`client_encode_json`/`server_decode_json`/`server_encode_reply_json`/
  `client_decode_reply_json`, plus `call_json` over a `TextTransport`).

Both are **runtime tables** driven by the schema `Method` list and the shared
`Type IR`/`json.rs` codec — no code generation, no per-type source. A program never
calls a JSON codec directly: values cross as schema types, and the *boundary*
chooses the wire (binary for in-process/IPC, JSON for HTTP/log/pipe/foreign peer).

Wire form: `{"m":<id>,"args":[<arg>,...]}`; reply is the return value as JSON
(`null` for an optional/void). Verified end-to-end
(`main.rs::json_boundary_stub_roundtrip`): user struct with `str?` encoded→decoded
as JSON, optional return `null`, full text-transport call, and an unknown field is
rejected (schema-driven strictness).

So the two wires share ONE interface description, ONE codec, ZERO generated code —
exactly the "implement once, reuse" rule applied to serialization.
