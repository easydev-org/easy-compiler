# The Faleth language family — full design

Three surface languages + one shared core, all lowering to the same **Type IR**
and the same backend (cranelift, no_std). Types are defined ONCE (schema) and
every language imports them; cross-language calls go through a schema'd ABI that
can be realized as **FFI (same process)** or **IPC (marshalled, cross process)**.

```
        schema (types + interfaces)  ◄── single source of truth
         │            │            │
   easy DB-DDL   easy proto     zig-like system lang   (surface languages)
         └────────────┴────────────┘
                      ▼
              shared Type IR + Interface IR
                      ▼
     ┌────────────────┴────────────────┐
   FFI ABI (C-ABI, same process)     IPC ABI (marshalled, cross process)
   for no-runtime languages          for any pair
```

-----------------------------------------------------------------------------
## 1. Schema language (already implemented; extend it)

The canonical type language. Minimal, stable, machine-readable.

```
struct User {
  id: i64,
  name: str,
  email: str?,           // optional  (bridges SQL NULL / proto optional)
  roles: [Role],         // list      (bridges repeated / array column)
}
enum Role { Admin, Member, Guest }

interface KvStore {
  get(key: str) -> str?;
  put(key: str, val: str) -> bool;
}
```

Planned extensions (tags + richer kinds), all lowering to the same IR:
```
struct Row {
  id: i64 @tag(1),        // wire field number (proto / db column id)
  amount: decimal(18,4),  // fixed-point (SQL DECIMAL) — new primitive
  ts: timestamp,          // new primitive
  kind: i64,
  note: str?,             // nullable
}
interface Rpc { ... }     // services map to proto `service` / db ops
```

-----------------------------------------------------------------------------
## 2. Database-definition language (DDL surface)

SQL-ish, but *typed* and lowering to the SAME Type IR. It is a **surface** that
adds DB semantics (keys, indexes, nullability, decimal) as annotations on schema
types — it does not invent a separate type system.

```
table User {
  id: i64 primary key,
  email: str? unique,        // nullable  because str?
  balance: decimal(18,4) not null,
}
index User(email)
```
Lowering: `table T {…}` ⇒ `struct T {…}` in the IR +
`TableMeta { pk, uniques, indexes }`. So the SAME `User` is importable from the
system language and the proto language. `str?` ⇒ Optional ⇒ SQL `NULL`.
`decimal(p,s)` ⇒ a fixed-point primitive (new). `timestamp` ⇒ i64-epoch wrapper.

The DB *server* (our easyos server) consumes the DDL once; the same type appears
in code with no redefinition.

-----------------------------------------------------------------------------
## 3. Web-protocol language (message/service surface)

Protobuf/WIT-like. Field *numbers* matter for wire compatibility, so they are
carried as tags.

```
message User {
  id: i64 = 1,
  name: str = 2,
  email: str? = 3,          // optional
  roles: [Role] = 4,        // repeated
  contact: oneof { email: str, phone: str },   // new: oneof → enum<sum>
}
service Kv {
  get(key: str) -> str?;
  put(key: str, val: str) -> bool;
}
```
Lowering: `message` ⇒ IR struct with per-field tag; `repeated` ⇒ List;
`oneof` ⇒ an enum whose variants carry payloads (sum type);
`service` ⇒ IR interface. Wire format reuses the same `marshal` codec, with the
tags giving field-numbered (forward-compatible) encoding.

-----------------------------------------------------------------------------
## 4. Zig-like system language (the one you asked "how long")

Design goal: **no runtime, manual memory, C-ABI-family exports** so libraries are
directly FFI-callable by go-like / python-like. Syntax borrows Zig's clarity and
Rust's `struct/enum`.

Surface (proposed):
```
struct Vec { ptr: *u8, len: usize, cap: usize }
fn push(v: *Vec, x: u8) void { ... }           // manual memory
export fn easy_vec_new() *Vec { ... }          // `export` = C-ABI family export
export fn easy_vec_free(v: *Vec) void { ... }
```

**Timeline estimate (honest).** A frontend that parses + type-checks + lowers to
cranelift IR for a *usable subset*:

| Milestone | Scope | Estimate |
|---|---|---|
| M0 (have) | single `fn`, i64 arithmetic, -> ELF | done |
| M1 | `let`, variables, locals, `return`, calls, integer/bool types | **2–3 weeks** |
| M2 | `if`/`while`/`loop`, pointers, structs, arrays, extern/export | **3–4 weeks** |
| M3 | a real stdlib-shape (allocator, span, basic io via capabilities) | **4–6 weeks** |
| M4 | type-checking (value semantics), modules | **4–6 weeks** |

So **M1 (enough to write small libraries + tests): ~2–3 weeks**; a "feels usable"
M2/M3 system language: **~2–3 months of focused work**. (Matches the earlier
"5–10k LOC for a self-hosting-capable frontend" estimate.) The backend and ELF
writer are done, which removes the hardest-underestimated part.

-----------------------------------------------------------------------------
## 5. Crucially: Zig-like library used by go-like / python-like

Two realizations of the SAME schema interface:

### Decision: NOT the C ABI — a schema-defined typed ABI
Because the exported libraries are only used by OUR OWN languages (never foreign
C/Go/Python), we are free to use a **schema-typed ABI** instead of the C ABI. This
keeps the type system strong across the boundary:

* The schema (Type IR) is the single contract; the compiler derives a canonical
  layout for every type (`src/abi.rs`): sizes, alignment, field offsets, nullable
  tags, enum tags, and list/str as `(ptr,len)` pairs — deterministically, so both
  ends agree byte-for-byte.
* `optional` / `enum` / `oneof` are first-class in the ABI (tagged), not "null
  pointer conventions" or bare integers.
* Ownership can be expressed in the type system later (`owned<T>` / `borrow<T>`),
  instead of C's documentation discipline.
* We still define ONE concrete calling convention from that layout — but it is
  *ours*, and the type info is complete (no `void*` guessing). This is the
  "canonical ABI" approach (cf. WIT / Component Model), specialized to our closed
  family.

Trade-off (accepted): foreign C/Go/Python FFI cannot call it directly — not needed.

### (a) Same process, zero marshalling (typed direct call)
The Zig-like library exports functions whose params/returns use the canonical
layout above. Any of OUR languages (go-like, python-like) calls it directly with
that layout — strong types, no byte marshalling. (Replaces "C-ABI FFI".)

### (b) IPC — cross process, marshalled (works for ANY runtime pair)
The same interface over `marshal` + `Transport` (our existing stub layer). Use
this when the caller has a GC/dynamic runtime that cannot share an address space.

**The point**: the *interface description is identical*; only the transport
differs (`FfiTransport` = direct call, `IpcTransport` = IPC). `stub::Transport`
already abstracts exactly this, so one generated stub serves both.

### Ownership across FFI (the C-ABI discipline)
- Returned buffers are either **caller-allocated** (caller passes ptr+len) or come
  with a paired `free` export — the universal C-library rule. No GC crosses.
- This is why a no-runtime language is the right *provider*: it has no GC to fight.

-----------------------------------------------------------------------------
## Status / plan
- [x] schema (types + interfaces), shared Type IR, marshal, stub, neutral manifest,
      call-site type check, cross-language test doubles
- [x] same compiler emits easyos ELF and runnable Linux ELF
- [ ] DB-DDL + proto surface parsers lowering to the Type IR (design above)
- [ ] `library`/`export` in schema → C-ABI family descriptor
- [ ] `FfiTransport` vs `IpcTransport` behind the existing `Transport` trait,
      proving one stub drives a direct call and a marshalled call
- [ ] zig-like frontend M1
