# Faleth memory safety — deterministic, defer-based (no GC)

Faleth uses **manual memory + `defer` for deterministic cleanup** — the Zig-style
model, which guarantees memory safety WITHOUT a garbage collector:

- **`defer`** runs at block exit AND on early `return`, LIFO. So a resource
  acquired in a scope is released exactly when the scope ends — on every path.
- **Allocators are ordinary Faleth libraries** (e.g. an arena / free-list over a
  buffer). No runtime magic; the allocator is compiled by the same backend.
- **No leak, structurally**: `defer free(x)` binds release to the syntactic scope,
  so it is impossible to "forget" on a return path.

## Verified (native, examples/)
- `arena.fl`: alloc 5 per round × 10 rounds, each released via `defer free`;
  leak detector reads used==0 every round → **0 leaks**.
- `arena_reuse.fl`: alloc 2, free 2, alloc again reuses a freed cell (free-list)
  → used returns to 0 and cells are recycled.
- `arena_leak.fl`: the SAME code WITHOUT defer → used stays 2 (leak is visible),
  proving the leak check is real, not vacuous.

## Why this is safe
| hazard | handled by |
|---|---|
| use-after-scope | value semantics + `ref` only for params/locals (no escaping refs) |
| leak on early return | `defer` runs on `return` (verified) |
| double free / use-after-free | allocator's free-list discipline; `free(-1)` ignored |
| GC pauses / nondeterminism | none — no GC |


## Static escape checks (compile time) — `src/borrow.rs`

Not a borrow checker (Faleth stays Zig-like), but a *sound, cheap* check of the one
hazard `ref` introduces: **a reference to a function-local must not outlive the
frame.** The compiler rejects:

- `return <ref-to-local>` / `return &local` (and taint `let r = &s; return r;`);
- storing a ref-to-local **into caller-owned memory** (`p.field = &local`).

Correct code passes untouched: writes to integer fields through a `ref` param,
returning a caller-owned `ref` param, and a local struct keeping a ref to another
local of the same frame. Provenance from struct fields / call results is treated
as *unknown* and never flagged (no false positives). Tests: `src/borrow.rs`.

## Debug-hardened allocator (runtime) — `examples/allocator_hardened.fl`

The Zig-`GeneralPurposeAllocator` equivalent, in plain Faleth: per-cell
`status` (free / allocated / freed-poison) + `magic`. It **detects the discipline
bugs a static pass can't prove**:

| detector | triggers on | verified |
|---|---|---|
| `double_frees` | freeing an already-freed cell | fires exactly once |
| `use_after_free` | load/store through a freed cell (payload poisoned with 0xAA..) | fires exactly once |
| `bad_frees` | free of a never-allocated cell (or negative) | fires exactly once |
| `live` | leak accounting: must return to 0 | 0 after all frees |

The demo packs its verdict into exit code `1` = every detector fired exactly as
expected **and** `live == 0` (no leak). So the checks are real, not vacuous.

## Where the safety comes from (layered)
1. **compile time** — value semantics + `ref` escape checks (reject dangling refs);
2. **structural** — `defer` frees on every exit path (no leak on early return);
3. **runtime (debug)** — hardened allocator catches double-free / UAF / bad-free.

## Next
- a `syscall`/intrinsic so the allocator can obtain pages from the OS (Linux
  mmap / easyos region capability) instead of a fixed buffer.
- optional ownership annotations (`owned<T>`) to statically reject use-after-free.
