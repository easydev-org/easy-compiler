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
core (Flint is the natural provider — no GC to fight), export it over the **family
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
`std/` modules prove plain-Flint libraries compose.
