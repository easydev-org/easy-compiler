# Faleth library ABI — typed, zero-overhead, static-link

`export fn` marks a Faleth function as part of a library's public ABI. Because the
only consumers are OUR languages (never foreign C/Go/Python), the ABI is **not the
C ABI** — it is derived from the same Faleth/schema Type IR, so types stay strong
and both sides agree exactly.

## ABI mapping (in-process, zero marshalling)
- `i64` / `bool`  -> by value (one i64 word)
- `ref T`         -> a pointer (u64); `T`'s layout is the canonical ABI layout
- struct `T`      -> by pointer (caller-owned or library-allocated)
Return follows the same rule.

## Zero overhead, static binary
A Faleth library is compiled with the same cranelift backend as its callers, so
linking the library into another program's binary is an **ordinary direct `call`**
(relocated `X86CallPCRel4`) — no marshalling, no IPC, no dynamic loading: a single
static binary. Proven: `counter_inc(ref Counter, i64)` exported and called directly
from `main` in one ELF returns the correct value (115).

Contrast:
| Path | Product |
|---|---|
| **export + static link (this)** | one static binary, direct call, zero marshalling |
| schema interface + IPC (`stub.rs`) | separate processes, marshalled boundary |

## Descriptor (language-independent)
`easyc --lib-abi <file.fl|.jad> [name]` prints the neutral typed-ABI descriptor that
other easy-language compilers consume to synthesize their own zero-cost bindings:
```
fn map_len(m: *Map@16 by ptr) -> i64@8
fn map_put(m: *Map@16 by ptr, k: i64@8 by value, v: i64@8 by value) -> i64@8
```

The `@N` suffix is the canonical data-layout **size in bytes** of each value (see `docs/abi-v1.md`).
A host runs `easyc --abi-check-sizes <descriptor> <lib.fl>` to detect a struct-layout change before
linking (exit 5 on drift).
Only `export fn`s appear; internal helpers are excluded.

## Ownership across the boundary
Returned buffers are caller-allocated or come with a paired free export — the
universal discipline, so no GC crosses and the library is safe with any runtime.

## One ABI, many languages (not Faleth-only)
The descriptor is derived from a language-independent `AbiSurface` (`src/library.rs`): any frontend
maps its own types to the shared `types::Type` and calls `library_abi_from_surface`, getting the same
`abi_version` + per-value `@size_of` + by-value/by-ptr + ownership checks. Faleth builds it from
`export fn`; **Kael (a GC language) builds it from `fun export_*`** (`jade::abi_surface`) — so the
canonical ABI is shared by systems AND managed languages (`tests/abi_multilang.rs`). GC objects cross
as opaque `Handle` ids (or `Result`); the ABI never sees a GC heap.

Cross-language consistency is verified in `tests/abi_cross_language.rs`: the same
`add(a: i64, b: i64) -> i64` exported from **Faleth, Kael, Ruven and Sylth** produces a
**byte-identical** `AbiFn` (two i64 by value in, i64 out), and all four agree on `abi_version` and
ownership. `--lib-abi` dispatches by extension (`.fl`/`.jad`/`.gra`/`.qtz`).
