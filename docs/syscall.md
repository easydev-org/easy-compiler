# Flint `syscall` intrinsic — talk to the OS directly

`syscall(n, a1, a2, a3, a4, a5, a6) -> i64` issues a raw `syscall` instruction.
This is the primitive a Flint allocator/library uses to obtain real memory from
the OS (no fixed buffer).

- Signature: 7 args = syscall number `n` + up to 6 arguments (Linux/wasm-style).
- ABI: the compiler emits a small x86-64 trampoline that reshuffles the SystemV
  argument registers (rdi,rsi,rdx,rcx,r8,r9 + stack) into the syscall ABI
  (rax=nr, rdi,rsi,rdx,r10,r8,r9), executes `syscall`, returns rax.
- Verified: `mmap` (nr 9, PROT RW | MAP_ANON) then `munmap` (nr 11) from pure
  Flint returns 0 (success) — examples/syscall.fl.

So a Flint arena allocator can now do `syscall(9, 0, len, 3, 34, -1, 0)` to get
pages and `syscall(11, p, len, ...)` (typically via `defer`) to return them —
deterministic, GC-free, OS-backed.
