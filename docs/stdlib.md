# Atomics and the standard library

## Atomics: one reusable machine primitive, per-language wrappers

Atomic operations are **neutral machine primitives**, like pointer loads/stores —
not a paradigm — so they live in the **shared backend** (`src/backend.rs`) and are
reused by every family language. Faleth exposes them as intrinsics:

```flint
atomic_load(p)            // p: &i64  -> i64 (current value)
atomic_store(p, x)        // store x
atomic_add(p, x)          // returns OLD value   (atomic_sub / and / or / xor too)
atomic_xchg(p, x)         // swap, returns OLD
atomic_cas(p, expected, new)  // if *p==expected { *p=new }; returns OLD
fence()                   // full memory barrier
```

All are **sequentially consistent** (cranelift's atomic ops are SeqCst by default),
lowering to real `lock xadd` / `lock cmpxchg` / `mfence` — verified by disassembly
and by a two-process race test (`examples/atomic_race.fl`: 2×200000 increments on a
shared `mmap` counter lose none → exit 77).

**This is why "every language reuses atomics" holds** (see chat): the *primitive*
is backend-shared; the *surface* is per-language. A future Rust-like frontend wraps
`atomic_cas` as `AtomicU64::compare_exchange(Ordering)`, a Swift-like one as
`ManagedAtomic`, etc. The ABI is trivial (`AtomicU64` = an 8-byte `i64`), so it also
crosses module/FFI boundaries cleanly. Note: a Python-like runtime with a GIL may
not *expose* atomics at all — but its runtime can still use the same instructions.

## std library — plain Faleth, layered on primitives

`std/` contains ordinary `.fl` modules (not compiler built-ins), proving the
language can express real library code:

- `std/atomic.fl` — `AtomicU64` (new/load/store/add/sub/swap/cas) and `SpinLock`
  (built on `atomic_cas`), the family-idiomatic wrappers over the intrinsics.
- `std/arena.fl` — `Arena`: deterministic bump allocator over `mmap` pages
  (`arena_new` / `arena_alloc` / `arena_get` / `arena_put` / `arena_reset` /
  `arena_destroy`), released with `defer arena_destroy`.

Use them as modules:

```
easyc prog.fl --import std/atomic.fl --import std/arena.fl --target linux
```

with qualified calls (`atomic.atomic_u64_add(a, 1)`, `arena.arena_alloc(a)`).
Intra-module calls are auto-qualified when a module is linked into the image.

`examples/std_use.fl` combines them (AtomicU64 + SpinLock + Arena) → 15.

## What this proves

- **Deterministic memory** (Arena via `mmap` + `defer`) and **concurrency
  primitives** (atomics, spinlock) are expressible in Faleth itself — no compiler
  magic beyond the neutral intrinsics.
- The backend stayed paradigm-neutral: atomics are a machine primitive, the
  `AtomicU64`/`SpinLock`/`Arena` surfaces are library choices. Other family
  languages reuse the primitives and choose their own surfaces.
