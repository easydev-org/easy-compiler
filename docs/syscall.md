# Faleth `syscall` intrinsic — talk to the OS directly

`syscall(n, a1, a2, a3, a4, a5, a6) -> i64` issues a raw `syscall` instruction.
This is the primitive a Faleth allocator/library uses to obtain real memory from
the OS (no fixed buffer).

- Signature: 7 args = syscall number `n` + up to 6 arguments (Linux/wasm-style).
- ABI: the compiler emits a small x86-64 trampoline that reshuffles the SystemV
  argument registers (rdi,rsi,rdx,rcx,r8,r9 + stack) into the syscall ABI
  (rax=nr, rdi,rsi,rdx,r10,r8,r9), executes `syscall`, returns rax.
- Verified: `mmap` (nr 9, PROT RW | MAP_ANON) then `munmap` (nr 11) from pure
  Faleth returns 0 (success) — examples/syscall.fl.

So a Faleth arena allocator can now do `syscall(9, 0, len, 3, 34, -1, 0)` to get
pages and `syscall(11, p, len, ...)` (typically via `defer`) to return them —
deterministic, GC-free, OS-backed.

## Pointer-as-array: using an OS address as memory

A raw address (e.g. the `i64` returned by `mmap`) becomes indexable memory with an
explicitly-typed local:

```flint
let p: ref [i64; 512] = addr;   // addr is the mmap result
p[i] = 42;                       // store through the mapping
let x = p[i];                    // load
```

`let name: T = expr;` lets an explicit type override inference; a `ref [T; N]`
binding treats the word as the array's base address (auto-deref on indexing), so
no raw `*p` deref is needed. Capacity is fixed by the declared `N` — it is the
codegen bound; the real length comes from the page size you mapped.

## OS-backed arena — `examples/os_arena.fl`

A real (non-fixed-buffer) allocator: `arena_new` maps pages with `syscall(9,...)`,
`arena_alloc` bump-allocates i64 cells, `arena_put/get` store/load through
`ref [i64; 512]`, and `defer arena_destroy(a)` calls `syscall(11,...)` (munmap) on
every exit path. Verified natively: 10 cells of squares sum to 385, `used==10`,
`cells==512`, and the exit code is 1 (mapping works + defer munmap runs).
