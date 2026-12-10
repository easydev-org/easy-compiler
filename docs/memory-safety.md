# Flint memory safety — deterministic, defer-based (no GC)

Flint uses **manual memory + `defer` for deterministic cleanup** — the Zig-style
model, which guarantees memory safety WITHOUT a garbage collector:

- **`defer`** runs at block exit AND on early `return`, LIFO. So a resource
  acquired in a scope is released exactly when the scope ends — on every path.
- **Allocators are ordinary Flint libraries** (e.g. an arena / free-list over a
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

## Next
- a `syscall`/intrinsic so the allocator can obtain pages from the OS (Linux
  mmap / easyos region capability) instead of a fixed buffer.
- optional ownership annotations (`owned<T>`) to statically reject use-after-free.
