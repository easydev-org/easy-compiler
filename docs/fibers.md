# Fibers — cooperative stackful concurrency (the goroutine substrate)

This documents the working **fiber/context-switch** foundation, and how it maps to
the family's "reuse by layer" rule (see `docs/reuse.md`).

## The blocker that's now fixed: function addresses

`func_addr` (taking the address of a function) previously miscompiled: with
`is_pic=true` cranelift emitted `movq sym@GOTPCREL(%rip)` — a load from a GOT we
never build — yielding a garbage pointer. Since our image is a **fixed-base
ET_EXEC**, PIC is wrong. Fix:
- `make_isa` sets `is_pic=false`, so `func_addr` lowers to `movabs $sym, %reg`
  (an `Abs8` relocation);
- the linker now also fixes up `Abs8` relocs: `va = target.base() + 120 +
  body_offset` (the 120-byte ELF header precedes the code blob).
Result: `faddr_of(f)` returns a correct absolute address; `call_fn(addr)` calls
through it. (Verified: `call_fn(faddr_of(target)) == 55`.)

## Context switch primitive (`ctx_switch`)

A hand-written machine stub appended to the image (like the `syscall` trampoline):
`ctx_switch(&save_slot, next_sp)` pushes the 6 callee-saved regs + saves `rsp` into
`*save_slot`, loads `rsp = next_sp`, pops the 6 regs, and `ret`s into the other
fiber. Sequentially consistent with normal code; no OS involvement.

## Fibers (`examples/fiber.fl`, `examples/fibers_rr.fl`)

A fiber is: a function whose entry address is placed at the top of its own
`mmap`'d stack (so `ctx_switch` into it begins execution there), which yields by
`ctx_switch`ing back to the scheduler and finishes by switching back (never
`return`s — a fiber's stack has no real caller).

- `examples/fiber.fl`: main ⇄ one worker, interleaved steps → returns 3.
- `examples/fibers_rr.fl`: a round-robin **scheduler** driving two fibers, each
  yielding after each tick; both complete fully → returns 6.

Both are verified by `main.rs::fiber_context_switch_runs` (compiles + runs the ELF
and checks the exit code).

## Reuse rule (why `ctx_switch` is family-wide, but goroutines are not)

| layer | reused by |
|---|---|
| `ctx_switch` + stack allocation | **every** language (neutral machine primitive) |
| a full goroutine **scheduler** | only stackful-concurrency languages (Basalt, future green-thread langs) |

Stackless `async/await` languages (a future Rust-like / Kotlin-like frontend) do
**not** reuse the fiber scheduler — they compile `async fn` to state machines and
use their own executor; they only reuse the primitives (atomics, `ctx_switch` for
executor worker threads) and an I/O reactor. Conflating the two would be a design
error (cf. `docs/reuse.md`). This is exactly §3 of the charter: the backend gives
neutral primitives; the scheduler is a per-language paradigm choice.

## Honest status

The **substrate is real and tested** (context switch, function addresses, indirect
calls, multi-fiber round-robin). What is *not* yet built is a polished Basalt
`go f()` surface with automatic per-fiber yield identity and preemption — the
scheduler above is explicit (`ctx_switch` yield points), cooperative, and
single-core. That is the next increment on top of this foundation.

## Basalt `go` — goroutine surface (v0)

Basalt now has a `go f()` surface that lowers to the fiber runtime:
- `go f()` → `rt_go(faddr_of(f));` (spawn fiber `f`)
- `rt_yield()` — cooperate (hand control to the scheduler)
- `rt_finish()` — mark this fiber done and switch back to the scheduler
- `rt_init()` / `rt_run()` — set up stacks and drive fibers round-robin

The runtime (in the Basalt prelude, compiled into the binary) keeps a control block
at `0x10000000`: fiber count, current index, done-mask, scheduler SP, and per-fiber
SPs; stacks are `mmap`'d 64 KB regions. `examples/goroutines.bas`:

```basalt
func main() -> i64 {
  rt_init()
  go w0()      // two fibers, each yields twice then finishes
  go w1()
  rt_run()
  // each ran 3 ticks => 33
}
```
`easyc --basalt examples/goroutines.bas` → 33. Newlines are statement separators in
Basalt (the lowering inserts `;`), which also lets multi-statement function bodies
be written Go-style.

Status: cooperative, single-core, explicit yield points — a real goroutine-style
scheduler on the verified `ctx_switch` substrate, not preemptive/M:N (honest v0).
