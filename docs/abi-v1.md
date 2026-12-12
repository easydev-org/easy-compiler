# Family ABI v1 — canonical data layout (frozen)

This is the **normative spec** for the family's canonical, cross-language data layout. It is the
single source of truth implemented by `src/abi.rs` and pinned by `tests/abi_v1.rs`. Change this
document and the snapshot test together, or not at all: the layout below is **frozen at v1 (layout 1.1)**.

The ABI has two layers. Only the **layout** layer is frozen here; the machine/call contract is
described but versioned separately (see "Not yet frozen").

| layer | what it fixes | status |
|---|---|---|
| **Data layout** (this doc) | byte size, alignment, field offsets of every type | **frozen v1** |
| **Machine contract** | calling convention, symbol/version handshake, free discipline, callback ABI | specified, evolving |
| **High-level semantics** | generics, async, closures, ownership | NOT here — each language *lowers* to this ABI |

## 0. The one rule

> High-level features are **never** expressed in the ABI. Generics, `async`, closures, ARC,
> ownership, nullability etc. are lowered by each frontend onto the plain types below (plus opaque
> **handles**). If a feature seems to need a new ABI concept, it gets an `u64` handle and boundary
> functions instead.

## 1. Primitive scalars

Little-endian. `ptr`/`len` are 8 bytes (64-bit targets).

| type | size | align | encoding |
|---|---|---|---|
| `i8` / `u8` | 1 | 1 | two's-complement / unsigned |
| `i16` / `u16` | 2 | 2 | LE |
| `i32` / `u32` | 4 | 4 | LE |
| `i64` / `u64` | 8 | 8 | LE |
| `bool` | 1 | 1 | `0` = false, `1` = true (any other byte is invalid on read) |

`i128`/`u128` are **not** in v1 (they need a two-register ABI). Use `u64` pairs or a handle.

## 2. Composite types

```
str          : { ptr: u64, len: u64 }           16 bytes, align 8   // UTF-8, len = byte count
[T]          : { ptr: u64, len: u64 }           16 bytes, align 8   // len = element count; element layout = layout(T)
T?           : { tag: u8, <pad>, payload: T }   align = max(1, align(T))
Result<O,E>  : { tag: u8, <pad>, payload: union(O,E) }  align = max(align(O), align(E))
struct S     : fields in declaration order, each aligned to layout(field)
enum E       : { tag: u32 }                      4 bytes, align 4    // variant index
```

Rules:
- **`str` and `[T]` are the same shape** `(ptr,len)`. `str.len` counts **bytes**; `[T].len` counts
  **elements**. Arrays of `T` are `ptr` + `len`, elements packed at `stride = layout(T).size`
  (already aligned because `size` is a multiple of `align` — see §3).
- **`T?`** is a 1-byte tag (`0` = none) followed by a payload at offset `align_up(1, align(T))`.
  `size = align_up(payload_off + size(T), align(T))`.
- **`Result<O,E>`** is a 1-byte tag (`0` = Ok, `1` = Err) followed by a payload that is the **union**
  of `O` and `E` at offset `align_up(1, align)`, sized to `max(size(O), size(E))`.
- **struct**: start offset 0; each field placed at the next offset aligned to its own align; total
  `size = align_up(end, struct_align)` where `struct_align = max(field aligns, 1)`. Trailing padding
  to `struct_align` is required (so arrays of the struct are correctly strided).
- **enum**: a bare `u32` variant index. (Payload enums are modeled as `struct { tag, ... }` — a
  language lowers a data-carrying enum into a tagged struct; the ABI only sees the struct.)

## 3. Alignment invariant

`layout(T).size` is always a multiple of `layout(T).align`. Consequences relied on by every backend:
- element `i` of `[T]` is at `ptr + i * size(T)` with no per-element padding;
- a struct's trailing pad guarantees `size % align == 0`;
- `align_up(off, align)` is the only alignment primitive needed anywhere.

## 4. Two boundary encodings (both valid; pick by path)

There are **two** legitimate ways to move these values across a boundary. They agree on types, not
on bytes; a consumer must know which path it is on.

1. **In-process FFI / static link** (`docs/library-abi.md`): pass the values **by the layout above**
   — `i64`/`bool` by value, `str`/`[T]` as `(ptr,len)`, structs by pointer (the struct's bytes are
   laid out exactly as §2). No serialization; this is a direct `call`.
2. **IPC / capability transport** (`src/stub.rs` + `src/marshal.rs`): encode into a **self-describing
   little-endian byte stream**: `str` = `u32 len + utf8 bytes`; `[T]` = `u32 count + elements`;
   `T?` = 1 tag byte + payload; `Result` = 1 tag byte. Used when the two sides are separate
   runtimes/processes that cannot share memory.

> The same type therefore has a **layout** (§2) shared by both paths, and an **IPC byte encoding**
> (path 2). The `str` in-process form is `(ptr,len)`; the `str` IPC form is `u32 len + bytes`. This
> is intentional: in-process shares memory, IPC cannot.

## 5. Machine contract (specified; version evolves independently of the layout)

- **Calling convention**: 64-bit SysV-style on x86-64 (reuse cranelift/the platform; do not invent a
  new one). Scalars (`iN`/`bool`/`f32`/`f64`), `str`/`[T]`, enums and **small scalar-only aggregates
  (size <= 16B)** are passed **by value**; larger structs, aggregate-containing structs, arrays and
  `ref T` are passed **by pointer**. Stack 16-byte aligned at call. The small-aggregate class
  (`abi::passing` / `SMALL_AGGREGATE_MAX = 16`) is **parity with the C ABI** and **additive**: it
  chooses the calling form only, never changes a data-layout byte (`tests/abi_small_aggregate.rs` —
  `Small{2×i64}` -> `by value`, `Big{3×i64}` & `ref Small` -> `by ptr`; the struct stays 16 bytes).
  **Verified** by `tests/abi_calling_convention.rs` (real multi-arg scalar call + struct-by-pointer
  call through the native backend; wrong convention would change the result).
- **Symbols**: no implicit name mangling. Exports are listed in the neutral descriptor
  (`src/library.rs`); a name maps to exactly one signature.
- **Error protocol**: **error-as-value**, never exceptions across the boundary. A fallible call
  returns `Result<O,E>` laid out per §2 (in-process) or encoded per §4 (IPC).
- **Ownership**: buffers crossing the boundary are **caller-owned** or come with a **paired free**
  (`free_bytes(ptr,len)`); no GC crosses. **Machine-enforced** by `LibraryAbi::check_ownership`
  (`easyc --abi-check-ownership`): every heap-buffer return needs a `free*` export AND every opaque
  `Handle` return needs a `release*` export.

## 6. Not yet frozen (honest v1 gaps)

These are **deliberately out of v1**; adding them later must not change any byte layout above:

- **Floating point** (`f32`/`f64`) — **IMPLEMENTED (additive)**: `Type::Float { bits }` in the IR;
  layout `f32 = 4 bytes/align 4`, `f64 = 8 bytes/align 8` (pinned in `tests/abi_v1.rs`); IPC codec
  is IEEE-754 little-endian (`tests/abi_float.rs`). Schemas may declare `f32`/`f64`; Faleth's value
  model still rejects float fields at the boundary (honest limit, like str).
- **Opaque handle** (`Handle`) — **IMPLEMENTED**: `Type::Handle` in the IR, layout u64 = 8/8, IPC
  codec copies 8 LE bytes (`tests/abi_handle.rs`). This is the ABI-safe way to pass closures / async
  tasks / class instances: a module-scoped `u64` id + boundary functions; the layout never sees the
  object. Schemas may declare `handle`. A handle return is machine-checked: it **must** have a paired
  release export (`release`/`handle_release`/`release_*`), else `check_ownership` flags it as a leak
  (`easyc --abi-check-ownership`, exit 6). Handles are released via `release_*`, NOT the raw buffer
  `free_bytes`.
- **`abi_version()` handshake** — **IMPLEMENTED (text descriptor + runtime export)**: the library descriptor
  (`src/library.rs`) emits `abi_version: MAJOR.MINOR` (data-layout version, now **1.1**: f32/f64 and
  Handle were added additively at minor 1). Return types are honored (not hard-coded to i64). A host
  verifies compatibility with `LibraryAbi::check_compatible` / `easyc --abi-check <descriptor>
  <host-major[.minor]>`:
  - **MAJOR must match exactly** (byte layouts may differ across majors -> `MajorMismatch`, hard reject);
  - **MINOR is additive (semver-style)**: a host at minor `h` can use a library at minor `l` only when
    `l <= h` (it must already understand every feature the library may use); a newer library is
    `MinorTooNew` and rejected, an older library is always fine (`tests/abi_version.rs`).
  - **Runtime self-description**: `easyc <file.fl> --emit-abi-version` appends a canonical
    `fn abi_version() -> i64 { return (major<<16)|minor; }` (currently `65537` = 1.1), so a compiled
    binary exposes its own ABI version as a **callable export** — a host reads it without parsing any
    text (`tests/abi_runtime_version.rs`). `library::packed_version()` is the same value.
  **Per-value `size_of` is now in the descriptor**: each param/return carries `@SIZE` (the canonical
  data-layout size of its VALUE), and a host runs `easyc --abi-check-sizes <descriptor> <lib.fl>` (or
  `library::check_size_drift`) to detect a struct-layout change (e.g. a field added) before linking.
- **Callback ABI** (`fnptr + user_data`) — **IMPLEMENTED as a spec + helper** (`src/callback.rs`): a
  callback is `{ code_ptr: u64, user_data: u64 }` = 16 bytes / align 8 — the same `(a,b)` shape as
  `str`/`[T]`, so it needs no new `Type` variant. Contract: the host calls `code_ptr(user_data, args)`
  on the caller's thread; callbacks MUST NOT re-enter the invoking export (use a `Handle` + poll
  export for async). Pinned by `callback::tests`.
- **Cross-process free pairing** — **IMPLEMENTED (static check)**: `src/library.rs` flags any export
  that returns a heap buffer by pointer (a struct value / fixed array — not `ref`, not a scalar
  handle) as `returns_buffer`, and `LibraryAbi::check_ownership` requires a paired free export
  (`free`/`free_bytes`/`free_*` taking a pointer, returning a scalar). `easyc --abi-check-ownership
  <lib.fl>` (exit 6 on leak) and the descriptor's `ownership:` line enforce it; `ref T` returns and
  scalar `i64` handles are caller-owned and exempt. (This is a *static* pairing check; per-allocation
  provenance is a runtime concern left to the allocator.)

## 7. Conformance

`tests/abi_v1.rs` snapshots the exact size/align/offset of every shape in §2. Any change to
`src/abi.rs` that alters a byte here fails CI and requires a v2 (with a migration story). Adding a
*new* type (§6) is additive and does not bump the layout version.
