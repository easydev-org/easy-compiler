## Naming (runtime names, mineral theme)

- **Nodule** — the *embedded* runtime (`src/nodule.rs`): baked into the user binary,
  one process one config. Named for the small mineral body *inside* host rock.
- **EarthVm** — the future *external heavy* VM (JVM-like tier): a big crystal-lined
  cavity you connect to, hosting many languages with a JIT. Reserved name.

This doc describes the multi-domain model that BOTH share; the concrete v0 in
`src/nodule.rs` is the Nodule (embedded) instance. EarthVm (external, JIT-served)
reuses the same Domain/IR model.

# A multi-domain heavy VM — one runtime for JVM-like, CLR-like, BEAM-like, Dart-like

This document pins down the architecture of the family's **heavy (外置) runtime**
(R3 in `docs/languages.md`): a single VM that must cover JVM/CLR/Kotlin/Scala-like
*and* BEAM-like *and* Dart-like workloads. The core decision: **the VM's unit is a
DOMAIN, not the whole process.**

## Why domains (the crux)

The real difference between JVM/CLR and BEAM is **not** JIT or GC algorithm. It is
**where the heap boundary is**:

| | JVM / CLR model | BEAM model |
|---|---|---|
| heaps | **one shared heap** for all threads | **one heap per process/actor** |
| inter-entity refs | plain shared objects | **message passing** (copy / immutable) |
| GC | one global tracing GC | **per-entity small GC** (tiny pauses, isolated) |
| scheduling | thread pool | **reduction-count preemption** (soft real-time) |
| failure | exceptions | **let-it-crash + supervision trees** |

If the VM is "one process = one shared heap", BEAM cannot fit (it would lose
isolation, soft-real-time preemption, crash isolation). But if the VM's minimum unit
is a **domain** — heap + GC + scheduler + error boundary — then both models are just
**two domain configurations of the same VM**:

| | JVM-like config | BEAM-like config |
|---|---|---|
| #domains | **1 big domain** | **many small domains** |
| heap / GC | domain-wide tracing GC | **per-domain small GC** |
| inter-domain refs | none (same heap) | **message passing** (copy or shared-immutable) |
| scheduling | thread pool | **reduction-count preemption** |
| failure | exceptions | **let-it-crash + supervisors** |

So the earlier hard rule "one active collector per heap" becomes **"one active
collector per domain"** — you simply have *many heaps*. This is exactly what
`src/managed.rs` already models: a `Heap` with one pluggable `Gc`. A multi-domain VM
is **N `Heap`s, each with its own `Gc`, scheduler, and error boundary.**

## This is not hypothetical — Dart proved it

**The Dart VM is a heavy JIT+AOT runtime whose isolate IS "independent heap +
independent GC + message passing"** (the BEAM model). One runtime, both worlds.
GraalVM/Truffle extends the idea (one VM hosts many languages with differing memory
behavior). So "BEAM-style isolation inside a heavy VM" is a shipped design, not a
theory.

## Consequences (what must be true from day one)

1. **Design the VM domain-first, before any JIT.** A single-heap JVM that later has
   BEAM "bolted on" fails. Domain = the primitive: `Domain { heap, gc, scheduler,
   error_boundary, mailbox }`.
2. **Per-domain pluggable GC** over `managed::Heap` (`Gc` trait: MarkSweep /
   RefcountCycle / Generational / MovingGc). Each domain picks its policy.
3. **Inter-domain communication is message passing** — copy, or share only
   *immutable* data. No cross-domain mutable pointers (that would break isolation and
   per-domain GC). This is a *feature*: GC and crashes never cross a domain boundary.
4. **Per-domain pluggable scheduler**:
   - JVM-like: a thread pool over the big domain;
   - BEAM-like: reduction-count preemptive scheduling within/across domains;
   - Dart-like: an event loop per isolate.
5. **Error boundaries per domain**: exceptions (JVM-like) or let-it-crash +
   supervision trees (BEAM-like) — chosen per domain config.
6. **JIT strategy is orthogonal to domains**: interpreter → baseline → optimizing
   tier (C1→C2→C3), or AOT. Same domain model regardless of execution engine
   (`docs/languages.md` execution-engine axis).

## What still cannot be unified (and why that's fine)

- **Cross-domain shared *mutable* objects** — impossible by construction; use
  messages or shared **immutable** regions. This is the price (and the point) of
  isolation.
- **Two GC algorithms on one heap at once** — not needed: different domains have
  different heaps, each with one collector.

## Language placement on this VM

- **JVM-like / CLR-like / Kotlin-like / Scala-like** → one shared big domain,
  tiered JIT, tracing GC. (.NET and the JVM are siblings: ONE implementation, not
  two.)
- **BEAM-like** → many small domains, per-domain GC, reduction preemption,
  supervision trees.
- **Dart-like** → isolates (independent heaps) + JIT/AOT — the middle case.
- **Pure-interpreted (Python/PHP/Ruby-like)** → NOT this VM; each is a light
  interpreter (R4). They *may* embed the same object model if they wish, but they
  do not need the heavy VM.

## Reuse summary (why one VM, not four)

One multi-domain heavy VM covers JVM-like + CLR-like + BEAM-like + Dart-like **by
selecting domain configuration at deploy time**, reusing:
- the same `managed::Heap` + pluggable `Gc`,
- one JIT/interpreter tier stack,
- one message-passing layer for the isolated configs.

The only non-negotiable: **build it domain-first.** Then "heavy runtime" is one
implementation with several configurations — matching the family rule that the
*higher* the memory/object model, the *higher* the reuse bar and the more the
architecture must be designed for it up front.

## v0 is real: `src/nodule.rs` — one multi-domain VM, three language frontends

Concrete, tested implementation of the model above (the shared *embedded* tier;
the heavy JIT tier reuses the same Domain/IR and is future work):

- **Domain** = { own `managed::Heap`, own `GcPolicy`, own mailbox, own program,
  own stack, own output }. The VM runs domains **round-robin**, interleaving them.
- **Shared core IR** (`Instr`): a small typed stack machine (arith/compare/jumps,
  `Alloc`/`Collect`/`HeapCount`, `Send`/`Recv`, `Print`).
- **Cross-domain messaging**: `send v to N` / `recv x` — a recipient with an empty
  mailbox **blocks** and is woken when a message arrives. No shared mutable
  pointers between domains (the isolation the JVM-config vs BEAM-config difference
  hinges on).
- **Per-domain GC**: each domain allocates into its own heap and collects with its
  own policy (`MarkSweep` / `RefcountCycle` / `Generational` selectable per domain),
  proving policy pluggability and heap isolation.
- **Three DISTINCT language frontends compile to the same IR and run on the same
  VM**: `compile_golike` (prints via `print`), `compile_kotlinlike` (`println`),
  `compile_dartlike` (`write`). Different surfaces; one runtime.

Verified (`easyc --Nodule-demo`):
```
golike: 42          # received 41 from kotlinlike, added 1
kotlinlike: 121     # 100 + 21
dartlike: 42        # 6 * 7
```
Tests: one-program run; three languages on one VM; cross-domain message passing
(go domain computes 42 from a Kotlin-like domain's message); per-domain GC isolation
(A collects to 0, B untouched at 1).

This is the "one runtime per category" thesis made concrete: many languages, one
Domain-based VM. The dialects are deliberately shallow — the deliverable is the
**shared runtime + multi-frontend + messaging + per-domain GC**, not the language
breadth.

## JIT tier — `src/jit.rs` (Nodule becomes a heavy runtime)

The same Nodule `Instr` IR now has a **native code path**, not just interpretation:

- `jit::compile(program)` lowers the **numeric subset** (int/arith/compare/jump) to
  x86-64 via cranelift — the SAME backend machinery as the Faleth/Gorn compiler.
  Result is a `fn() -> i64` returning the value at `Halt`.
- `jit::is_jittable` gates it; heap/IO/`Send`/`Recv` fall back to the interpreter
  (a real runtime *tiers*: cold/IO code interpreted, hot numeric loops jitted).
- Operand stack is modeled through **cranelift block params** with a forward
  stack-height dataflow (`stack_heights`) so loops and branches compile correctly.
- Execution (mmap PROT_EXEC + call) lives in the std test/host (needs OS memory).

Verified: `main.rs::jit_matches_interpreter` (1+2)*3-4 == **5** native, equal to the
interpreter; `jit_loop_matches` 10*10-5 == **95**. Codegen is `no_std` (cranelift);
only the mmap+call glue is std.

This is the R3 "heavy runtime" foundation: one Domain/IR model, two execution
tiers (bytecode interpreter + native JIT). The multi-domain/messaging/per-domain-GC
work already done sits underneath, unchanged.

## Two runtimes, one model: Nodule (embedded) vs EarthVm (external) — `src/earthvm.rs`

The naming now maps to deployment:

- **Nodule** (`src/nodule.rs`) — *embedded*: the multi-domain engine (interpreter +
  JIT tier) compiled into a user binary. One process, one configuration.
- **EarthVm** (`src/earthvm.rs`) — *external heavy service*: a persistent host you
  connect to that **registers many language frontends**, compiles their source to
  the shared `nodule::Instr` IR, runs them as isolated domains in one VM, and reports
  JIT eligibility. It **reuses Nodule's Domain/IR verbatim** — the difference is role
  (multi-tenant service) and lifecycle, not the object model.

EarthVm v0 API:
```
let mut g = default_earthvm(max_steps);   // registers golike/kotlinlike/dartlike
g.languages();                            // ["dartlike","golike","kotlinlike"]
let id = g.submit("golike", "job", src)?; // compile + spawn a domain; records a Job
g.run()?;                                 // run all hosted domains (messaging works)
g.vm.domains[id].out                      // per-domain output
```
- `submit` picks the language's **default GC policy** (MarkSweep / RefcountCycle /
  Generational), so one EarthVm hosts languages with *different* GC choices — each in
  its own domain/heap.
- `Job.jitted` reports whether the program is in the numeric JIT subset.
- Verified (`easyc --earthvm-demo`): three languages hosted, ran in one VM, and a
  Kotlin-like job sends 41 to a Go-like job which prints 42 — **cross-language
  service messaging on the shared hosted VM**.

So the inner/outer split is real and shares one Domain/IR core:
- pick **Nodule** to bake the runtime into your binary;
- pick **EarthVm** to centralize many languages/services behind one VM.

## Final allocation: Nodule = services (tiny), EarthVm = toolchain (full)

The right split is **"what ships in the user's binary" vs "what lives in the tool"**,
i.e. Dart's `dart compile exe` vs `dart run`, Go's `go build` (runtime linked) vs a
debug tool.

| mechanism | Nodule (linked INTO user binary, tiny) | EarthVm (the tool / host, full) |
|---|---|---|
| Heap + GC policies (`managed.rs`) | ✅ core | uses it |
| Domain resources (heap, GC, mailbox, output) | ✅ core | drives it |
| service API `spawn/alloc/collect/send/recv/emit` | ✅ **entire surface** | calls it |
| `Instr` IR | ❌ | ✅ (`src/ir.rs`) |
| bytecode interpreter | ❌ | ✅ (dev mode) |
| JIT / AOT codegen | ❌ (build-time) | ✅ (`src/jit.rs`) |
| language frontends / parsers | ❌ (build-time) | ✅ (`src/ir.rs` mini) |
| language registry / hosting | ❌ | ✅ (`src/earthvm.rs`) |

- **Nodule** (`src/nodule.rs`) is now ONLY runtime services (~140 lines): per-domain
  heap+GC, mailbox, output, and the `alloc/collect/send/recv/emit` API. **No IR, no
  interpreter, no parser, no JIT.** It links into the AOT-produced binary; native
  code calls these service functions.
- **EarthVm** owns everything dev-facing: the `Instr` IR, the interpreter (`ir::Interp`,
  which *drives* Nodule services), the frontends, the JIT/AOT codegen, and the
  registry/hosting (`earthvm::EarthVm`).
- **Dual mode** (`earthvm::Mode`): `Jit` (dev — interpret + jit the numeric subset) vs
  `Aot` (release — lower to native now). Same codegen under both.

So the answer to "Nodule 轻量、EarthVm 全面": **Nodule keeps only the runtime services
(nothing dev-facing); EarthVm keeps the whole toolchain (IR/interp/JIT/AOT/frontends/
registry).** They share one runtime-service core — EarthVm *drives* Nodule.

## AOT native code calls Nodule services (release path, end-to-end)

The release path is now real: JIT/AOT-produced machine code **calls back into
Nodule's runtime services** through a flat C-ABI function-pointer table.

- `nodule::Services` (`src/nodule.rs`) — a `#[repr(C)]` table of `extern "C"` thunks
  bound to a Nodule pointer: `alloc / collect / emit_int / live_count / send`, each
  with the uniform shape `fn(ctx, a, b) -> i64`. Native code never touches Rust
  `&mut self`; it loads a fn pointer from the table and `call_indirect`s it.
- `jit::compile_services` (`src/jit.rs`) compiles a service-capable program to
  `extern "C" fn(ctx, svc_table, dom) -> i64`, lowering
  `Alloc/Collect/HeapCount/Send/Print` to indirect calls through the table at fixed
  byte offsets (8/16/24/32/40). Numeric ops stay inline.
- Verified end-to-end (`main.rs::aot_calls_nodule_services`): native code allocates 2
  objects into a real `Nodule` domain heap and emits "1","2" — i.e. **AOT code drove
  Nodule's allocator/GC/emit**, exactly the "release links Nodule services" model.

So the full picture:
- **EarthVm (dev, JIT)**: interpret + JIT, in-process, drives Nodule services.
- **AOT/release**: `jit::compile_services` → native code that calls Nodule services.
- **Nodule**: unchanged — just the services (heap/GC/mailbox/emit), ~services only.

## AOT runs REAL frontend programs (locals supported in the JIT)

The JIT/AOT path now compiles actual frontend output, not just hand-written numeric
IR: `jit::compile_services` supports `Stash`/`Load`/`Pop` via a machine-stack locals
array (per-slot addressing), alongside `Alloc/Collect/HeapCount/Send/Print` service
calls and inline numerics. So a real `golike` program like
`let x = 5; print(x * 2)` lowers to IR → native code → runs against Nodule and
captures "10" (`main.rs::aot_runs_real_frontend_program`).

Also: cranelift's (vendored, no_std) timing profiler uses a global `RefCell` that is
**not safe under concurrent compiles**, so parallel test threads could race. We now
serialize compiler/JIT runs behind a global spin lock (`backend::CompileGuard`,
`jit::JitGuard`) — deterministic, and harmless for a single-threaded AOT build.

## Frontends gain control flow; AOT runs loops natively

The mini frontends now support `if/else`, `while`, comparisons (`== != < > <= >=`),
and bare assignment (`x = expr`), not just straight-line `let`/`print`. Because the
JIT already lowers `Jz/Jmp`/comparisons and the new `Stash`/`Load`, a real program
with a loop compiles to native code and runs against Nodule:

`let s = 0  let i = 1  while i <= 5 { s = s + i  i = i + 1 }  print(s)` →
IR → native → Nodule services → prints **15**
(`main.rs::aot_runs_control_flow`).

(Note: the frontend emits `Pop` after each `Stash` so the operand stack stays
balanced — required for the JIT's stack-height dataflow to converge across loop
back-edges.)

## User functions + recursion (IR, interpreter, frontends)

The IR gained `Call(func_idx, argc)` / `Return`, and a `Program { funcs: Vec<Func> }`
where `Func` carries `nparams/nlocals/code`. The interpreter is now **frame-based**:
each call pushes a frame `{func, pc, base}`; frame locals live on the value stack at
`base+slot`; `Return` truncates to `base` and pushes the result.

The mini frontends parse `func name(params) { body }` and **call expressions**
(`name(args)` → `Call`), plus `return`. Entry is the `main` function (index 0).

Verified: `func fact(n) { if n <= 1 { return 1 } return n * fact(n-1) }
func main() { print(fact(5)) }` → **120** (recursion works, `ir::tests::functions_and_recursion`);
EarthVm hosts a multi-func program `sq(7)+sq(3)` → **58** (`earthvm::hosts_multifunc_program`).

(The JIT still covers the numeric/service subset; whole multi-func programs run on
the interpreter, with the JIT available for jittable inner code. A function-call JIT
is a further step.)

## A usable entry point: `easyc --run <lang> <file>`

Compile and run a source file in a registered language on the shared runtime:

```
easyc --run golike      examples/fact.golike      # recursion -> 720
easyc --run kotlinlike  examples/math.kotlinlike  # sq(3)+sq(4) -> 25
```

It compiles functions/loops/calls to the shared IR and runs them on the interpreter
over Nodule services (heaps/GC/mailbox/emit). Multi-function + recursion supported.

### `--run` is AOT-first

`easyc --run <lang> <file>` tries the **AOT path first**: if every function is in the
service-jittable subset, the entry is compiled to native code (`jit::compile_services`)
and run against a Nodule domain — printed with `[aot] <n> bytes native`. Otherwise it
falls back to the interpreter (`[interp]`). So the release-first behavior is visible
and exercised: a loop program runs as ~153 bytes of native code, while a multi-function
recursive program currently uses the interpreter (whole-program `Call` JIT is the next
step).

## Whole-program JIT (functions + Call/Return)

`jit::compile_program(&Program)` compiles a **multi-function** program to native code:
each function becomes `extern "C" fn(ctx, svc, dom, a0, a1, a2) -> i64` (params in
registers, frame locals in a machine-stack array), functions are laid out contiguously,
and inter-function `Call` relocations are patched to their code offsets (same linking
idea as the Faleth backend). `is_jittable_program` gates it (service-jittable bodies,
≤3 params).

So recursion runs native: `fact(6)` → **720** as ~220 bytes of machine code
(`main.rs::whole_program_jit_recursion`). `easyc --run` now uses this first, so
**multi-function/recursive programs go AOT** — a loop is 153 B, `fact` 220 B, both
`[aot]`. The interpreter is the fallback (strings, >3 params, non-jittable ops).

## Pelor converges onto the shared runtime

`opal::run_on_nodule(src, max_steps)` runs an Pelor program **as a domain on Nodule**:
its `print` output is written into a real Nodule domain's output buffer (via the
`emit` service), with `GcPolicy::RefcountCycle` (matching Pelor's refcount+cycle
model). `easyc --opal-on-runtime <file.op>` demonstrates it — e.g. a sum loop → 15.
This is the first step of interpreter convergence: Pelor keeps its own bytecode VM but
its runtime state (output, GC policy, and analogue of heap) is expressed through the
shared Nodule services instead of a private buffer.

## Parallel domains (multi-threaded)

Domains are isolated (each own Nodule heap/mailbox), and Nodule/Interp carry no
`Rc`/`RefCell`, so they are `Send`. Distinct domains therefore run on **separate OS
threads concurrently** with no shared mutable state:
- `main.rs::parallel_domains_run_concurrently` — four different programs (a 5050 sum,
  42, 55, 999) each on their own thread → correct results.
- `main.rs::nodule_parallel_isolated_heaps` — four threads, each a fresh Nodule with
  its own domain, alloc+collect independently → per-thread counts correct (heaps fully
  isolated).

This is BEAM-style isolation realized with OS threads instead of green threads; a
future scheduler could run many domains cooperatively per thread. (JIT *compiles* are
still serialized by the compile lock; *execution* is parallel.)

## Standard library — written IN the language (plus a shared primitive layer)

Design (per the general principle): a stdlib has layers with different homes.
- **Primitives** (alloc/GC/mailbox/IO syscalls/atomic) → **shared Nodule runtime**;
  languages *call* them, never reimplement them.
- **Core library** (algorithms, containers, formatting) → **written in the target
  language itself** — this is the self-hosting proof; if the language can't express
  its own `sort`, it isn't ready.
- **Boundary libraries** (JSON/proto/net/HTTP) → **schema-driven, shared** (codec in
  `src/json.rs` etc.), thin per-language bindings.
- **Surface sugar** (`print` vs `println`) → per-language.

Implemented: `ir::CORE_STDLIB` is a real core stdlib **written in the easyvm source
language** — `abs, min, max, gcd, pow, fib, clamp` — using only `func`/`while`/`if`/
`return`/arithmetic. Users call them as normal functions; `compile_golike_with_std`
prepends it. `easyc --run golike prog` → e.g. `fib(10)=55, gcd(48,36)=12, pow(3,4)=81,
clamp(200,0,99)=99`, and these run through the whole-program **JIT** (native code).
So the stdlib is genuinely language-written and AOT-compiled — no builtins, no runtime
magic beyond the primitive layer.

## Standard-library strategy: write once in Faleth, thin-wrap per language

A stdlib has three homes (not one):

| content | where | why |
|---|---|---|
| **algorithms over words/bytes** (sort, hash, encode, mem ops, number fmt) | **Faleth, once** — the family's libc | no GC/runtime; closest to the machine; exported via family ABI |
| **containers/strings** (`Vec<T>`, `String`, `HashMap<K,V>`) | per-language (or same-GC-model shared) | a GC language's Vec must allocate on *its* heap; Faleth (no GC) can't own GC objects |
| **primitives** (alloc/GC/mailbox/syscall/atomic) | shared runtime (Nodule services) | language calls, never reimplements |
| **boundary codecs** (JSON/proto/net/HTTP) | schema-driven, shared | one codec, thin bindings |

So the answer to "must every language reimplement its stdlib?": **No — most of it
is a thin wrapper over Faleth.** Algorithmic stdlib (the bulk) is written ONCE in Faleth
(`std/hashmap.fl`, `std/atomic.fl`, `std/net.fl`, `std/arena.fl`) and **reused by any
runtime-compatible language** via `--import`. Only containers/strings need each
language's own heap, and only primitives/boundary need the shared runtime/codec.

Concretely, **Faleth and Gorn both use the SAME `std/hashmap.fl`**:
- `examples/hashmap_std.fl` (Faleth) — insert/lookup/overwrite/size → 249
- `examples/basalt_uses_flint_std.bas` (Gorn) — same module, `map_lookup` etc → 167
No reimplementation; Gorn's stdlib here is a thin wrapper over Faleth's.

## Arrays and array-based stdlib (in-language)

The easyvm core language now has **fixed-size local arrays**: `let a: [i64; N]`
declares N consecutive local slots (zero-initialized), `a[i]` loads and `a[i] = v`
stores. New IR ops `LoadIdx(base)` / `StoreIdx(base)` index `base + idx`; implemented
in the **interpreter** and lowered in the **whole-program JIT** (address = locals base
+ idx*8), so array code runs as native `[aot]` code, not just interpreted.

With arrays available, real algorithmic stdlib is written in-language and lives in
`ir::CORE_STDLIB` alongside the scalar helpers:
- `sum_squares(n)` — fill `a[i]=i*i`, sum → e.g. 30 for n=5
- `sort_demo()` — selection sort of 8 elements in-language → returns checksum 109

`easyc --run golike` compiles `sum_squares(5)`/`sort_demo()` through the JIT:
`[aot] 2982 bytes native → 30, 109`. This closes the loop: the language expresses
its own containers/loops, and the stdlib that uses them is plain language code.

## Heap-backed dynamic arrays (`vec<T>`)

Fixed-size arrays (`[i64; N]`) live in local slots, but real containers need to grow.
We added a **heap-backed growable vector of i64** owned by the domain heap, so the
**shared GC** traces and frees it like any other heap object.

- **Runtime (`Nodule`)**: `vec_new / vec_push / vec_len / vec_get / vec_set`. The
  payload layout is `[len:u64][cap*8 bytes of i64]` inside `Obj.data`; push doubles
  capacity on demand. Objects carry `VEC_TAG`; because they hold raw i64s (no handles)
  the GC trace child list is empty, yet the object itself is a normal heap node —
  rooted vectors survive a collection, unrooted ones are swept (tested).
- **Services ABI**: five new entries in the `Services` fn-pointer table
  (`vec_new/push/len/get/set`), all `extern "C" fn(ctx, dom, a, b, c) -> i64`, so both
  AOT native code and (future) JIT call them without a Rust borrow.
- **IR + frontend**: `VecNew/VecPush/VecLen/VecGet/VecSet` instructions; language
  surface `let v = vec_new(0)`, `v.push(x)`, `v.len()`, `v.get(i)`, `v.set(i, x)`.
- **Interpreter** handles all five; **whole-program JIT** lowers them to
  `call_indirect` through the wide service signature, so vectors run as native `[aot]`
  code too (verified: `vec_sum(10)=45`, in-place selection sort = 109, all AOT).
- **Stdlib**: `vec_sum(n)` and `vec_sort_check()` are written in-language on top of the
  vec API and live in `ir::CORE_STDLIB`.

This is the base for containers/strings: everything above (maps, strings, lists) can
now be built on a GC-managed growable buffer instead of fixed local slots.

## Pelor object model on the shared heap (no private Rc graph)

Pelor used to keep its lists/dicts in a private `Rc<RefCell<..>>` graph with its own
CPython-style cycle collector. That duplicated the collector and broke the "one
collector per heap" rule. Pelor containers are now **handles into the domain's
`managed::Heap`** — the SAME slab heap + `GcPolicy` collector every managed language
uses.

- **`Val::List(Handle)` / `Val::Dict(Handle)`**: containers are heap handles, so
  `b = a` aliases (tests unchanged) but storage is one shared heap.
- **Encoding**: `Obj.data` serializes `Vec<Val>` (tag+payload per value; Str as
  `[len][utf8]`, nested containers as their child handle); `Obj.children` lists the
  referenced container handles so the collector **traces** them. Nested
  `outer=[inner]` keeps `inner` alive under mark-sweep (tested).
- **VM**: `Vm` owns a `Nodule` + domain (`GcPolicy::RefcountCycle`); `print` is
  captured into the domain's output buffer; `collect()` now just gathers live roots
  (task stacks) and calls `Nodule::collect` — the private cycle collector is gone.
- **`run_on_domain`**: Pelor genuinely executes as a domain on a caller-supplied
  runtime; `run_on_nodule` returns that Nodule, so `live_count(dom)` shows the real
  managed objects Pelor allocated (list + dict = ≥2 heap objects, verified).

Result: Pelor, the vec/array runtime, and the AOT languages all sit on ONE managed-heap
implementation with one collector, exactly as the family charter requires.

## Heap-backed strings (UTF-8) on the shared runtime

The vector work generalizes to strings: a string is a heap object (`STR_TAG`) whose
`Obj.data` is `[len:u64][utf8 bytes]`, so the **same domain heap + GC** owns and frees
it. Services (`extern "C" fn(ctx, dom, a, b, c) -> i64`):
`str_len / str_char_count / str_concat / str_cmp / str_eq / str_new / emit_str`.

- **IR + surface**: `StrLit` builds a fresh heap string from a literal; `StrLen`,
  `StrCharCount`, `StrConcat`, `StrCmp`, `StrEq` are explicit ops. The language surface
  is `a + b` (concat), `s.len()` (char count for strings, element count for vecs —
  dispatched on the object tag), `s.chars()`, `==`/`<` comparisons.
- **Interpreter**: `Add`/`Eq`/`Lt`… detect two `STR_TAG` operands and delegate to
  byte-order compare / concat; `Print` renders string handles (checked by tag, not by
  guessing from bytes).
- **UTF-8 aware**: `len()` counts code points, `str_len()` counts bytes (both tested:
  `"héllo"` = 6 bytes, 5 chars).
- **Stdlib**: `greet(name)` = `"Hello, " + name + "!"`, `repeat_str(s, n)`,
  `str_len_of(s)` written in-language on top of the string ops.

Byte/char distinction and code-point-aware length are the pieces higher layers
(formatting, JSON escaping, net line framing) need, and they now sit on the same
managed heap as vecs and Pelor containers.

Note: string values are currently executed by the interpreter (over the shared heap);
the current whole-program JIT uses untagged i64 values, so string programs fall back
to the interpreter rather than miscompile. A tagged-value JIT is the follow-up.

## Tagged-value JIT (int63) — strings & containers now run AOT

The whole-program JIT originally used raw `i64` stack values, so strings/containers
(closures over heap handles) couldn't AOT without colliding with integer values. It
now uses **int63 tagging**:

- **int**: `(v << 1) | 1`  (low bit 1 carries the value, range ±2^62)
- **ref**: `(tag << 48) | (handle << 1)`  (low bit 0; tag = STR/VEC/BOOL)
- Add/Sub/Mul/Div/Neg untag their operands then re-tag; comparisons test the low bit
  and either call the runtime string compare or do integer compare.
- `StrLit`, `StrConcat`, `StrLen`, `StrCharCount`, `StrCmp`, `StrEq`, `VecNew`,
  `VecPush`, `VecGet`, `VecSet` are lowered: they pass the raw handle to the shared
  runtime services and re-tag the result.
- `Print` selects (via `bitselect`) between "print int payload" and "print string/bool
  via the emit-str service" based on the tag.
- `Jz` treats an int-0 as falsey and a bool-ref with handle 0 as false — matching the
  interpreter.

Why int63 rather than "tag in the high 32 bits": large ints (`5000000000`) and
negatives would collide with a high-bit tag. int63 keeps all arithmetic valid with a
shift/mask and costs nothing at the boundary (the ABI stays a single `i64` word).
String/vector bytes live on the same managed heap as before; the JIT just carries
their handles as tagged refs. Verified natively: `"hel"+"lo"="hello"`,
`len=5`, `==`/`<`, `greet("X")="Hello, X!"`, and `5000000000` — all `[aot]`.

## EarthVm hosting many languages on ONE shared runtime

EarthVm is the external heavy VM; the remaining gap was that Pelor (the script VM) ran on
its own private `Nodule`. Now Pelor executes as a **domain on EarthVm's shared runtime**:

- `opal::run_in_nodule(&mut Nodule, dom, ...)` / `run_source_in_nodule(...)` run an
  Pelor program on a caller-supplied runtime — allocating lists/dicts on that domain's
  managed heap and emitting into that domain's output buffer.
- `EarthVm::submit_opal(name, src)` spawns an Pelor domain on `vm.rt` (the same `Nodule`
  the compiled languages use) and runs it there.
- `EarthVm::output(dom)` / `EarthVm::live_objects(dom)` read any domain — compiled or
  script — because they share one runtime.

`easyc --earthvm-all` demonstrates it: ONE EarthVm / one `Nodule` hosting four domains —
golike (`6*7=42`), kotlinlike (`(1+2)*(3+4)=21`), dartlike (`2+3=5`), and Pelor
(`len([1,2,3])+[0]=13`, with its list living on the shared heap). Each domain keeps its
own `GcPolicy` (MarkSweep / RefcountCycle / Generational). So the family's claim "one
runtime, many languages, one collector per heap" is exercised end to end: AOT-compiled
frontends and the bytecode VM are peers on the same runtime.

## Gorn managed String, auto-GC, and cross-domain object messaging

Three follow-ons on the shared runtime:

1. **Gorn managed String** (`str(cap)` + `.push(byte)`/`.append(other)`/`.len()`/
   `.bytes()`): a `STR_TAG` heap object holding UTF-8 bytes packed 8-per-i64-cell, with
   growth. `.len()` is tag-dispatched (char count for strings, element count for vecs);
   `.push` likewise routes to `bs_str_push_byte` or `bs_vec_push`. Bytes/growth/append
   verified end-to-end in `basalt_managed_str.bas`.

2. **Automatic GC** in the Gorn runtime: `bs_alloc` calls `bs_collect_stack()` when
   the allocation budget (`bs_set_threshold`) is exhausted, collecting against an
   explicit root stack the program maintains with `bs_root_push`/`bs_root_pop`. Rooted
   Vec/Strings survive; unrooted temporaries are swept. (The bump cursor is *not* reset
   on sweep — live objects still occupy that space; reclamation needs a free-list, a
   later step — but the heap stays consistent.) Verified: 50 throwaway strings later,
   a rooted vec+string are intact.

3. **Cross-domain object messaging**: heaps are isolated per domain, so an object can't
   be shared by raw handle. `Nodule::send_value(from, to, v)` **deep-copies** the object
   graph into the receiver's heap (`copy_obj` recurses children); `Instr::Send` uses it.
   A domain can now send a string/vec to another domain and the receiver gets an
   independent copy on its own heap (verified `cross_domain_object_message`,
   `cross_domain_object_deep_copy`).

Also fixed a real concurrency bug: the AOT backend and the JIT each had their *own*
global compile lock, but both drive cranelift's process-global timing RefCell. Unified
them onto one lock (`backend::CompileGuard`), so parallel test compilation is now
race-free (was intermittently failing 7 tests under `cargo test`).

## Gorn GC free-list, Pelor cross-domain messaging, Gorn on the shared JIT

Three more steps toward tier maturity:

1. **Gorn GC free-list** — sweeping now pushes reclaimed blocks onto a size-class
   free list (heads at control-block words 64..98, ≤34-word classes); `bs_alloc` pops
   a matching freed block before bump-allocating. So reclaimed bump space is actually
   **reused**: a stress test does 200,000 string allocations in the 16 MiB heap with a
   tiny GC threshold and never OOMs (`examples/basalt_gc_stress.bas`), while a rooted
   vec stays intact.

2. **Pelor cross-domain object messaging** — Pelor gains `send(value, domain)` and
   `recv()` builtins. Values marshal to `nodule::V` (containers as Obj handles); the
   receiver gets a **deep copy on its own domain heap** via `send_value`. Verified: an
   Pelor list `[10,20,30]` sent from domain A to domain B; B prints `len=3`, `[1]=20`,
   and the copy lives on B's heap independent of A.

3. **Gorn on the shared int63 JIT** — `basalt::to_ir_src` lowers the **IR-compatible
   subset** of Gorn (func/let/var/for/while/if/return/arithmetic/calls/print) to the
   `mini` IR language; `easyc --basalt-jit prog.bas` then runs it on the SAME int63
   tagged-value JIT as the compiled frontends (native code), not the Faleth AOT backend.
   Programs that need structs/refs/arrays still use the Faleth backend (`--basalt`).
   Verified: a summing loop reports `[aot] ... 45`.

So Gorn has two honest paths — the Faleth AOT backend for its full surface (structs,
managed Vec/String, GC) and the shared int63 JIT for its IR subset — both native.

## Pelor heap strings, growable HashMap, Result channel

Three more reductions of duplication and gaps:

1. **Pelor strings are now heap objects** (`Val::Str(Handle)`, STR_TAG payload
   `[len:u64][utf8]`), consistent with lists/dicts: created via `Nodule::str_new`,
   read via `heap_str`, stored as handles inside container encodings (so GC traces them),
   and carried across domains by the same deep-copy path. `display`/`repr`/`len`/`+`/
   indexing all go through the heap; `.chars()` counts code points. This removes the last
   value in Pelor that bypassed the shared managed heap.

2. **Growable open-addressing HashMap** in `std/hashmap.fl` (`GMap`): mmap-backed
   key/val/used arrays that **rehash at 70% load**, doubling capacity — the
   capacity-unbounded counterpart to the tiny fixed `HMap`. Same
   open-addressing/linear-probing discipline; `examples/growable_hashmap.fl` inserts 100
   keys and looks them up correctly.

3. **Result as a first-class value** in the no-GC tier (`std/result.fl`): a `Result<i64>`
   is encoded in one word `(payload<<1)|ok_bit`, so it flows through the normal return
   path with **no exceptions** (`result_ok/err/is_ok/is_err/ok_val/err_val/unwrap_or/
   map_ok`, plus `safe_div`/`safe_parse_nonneg` demos). This makes the family's
   "Result-not-throw" rule usable in Faleth/Gorn call signatures, not just Pelor.
   `examples/result_flint.fl` checks Ok/Err, negative payloads, and unwrap-or-default.

## Gorn Result, Faleth Vec<String>, unified GC observability

1. **Result channel in Gorn** — `std/result.fl` now ships short, Gorn-idiomatic
   aliases (`ok/err/is_ok/is_err/unwrap/unwrap_err`) over the one-word encoding. Gorn
   lowers to Faleth and links it with `--import std/result.fl`, so `let r = result.ok(42);
   if result.is_ok(r) { ... }` works with the same no-throw discipline
   (`examples/basalt_result.bas`). No exceptions anywhere; a Result word flows through
   the normal return path.

2. **Faleth `Vec<String>`** (`std/strvec.fl`) — strings live in an mmap'd **byte arena**;
   a parallel `(offset,len)` table indexes them. `sv_new/sv_push/sv_len/sv_byte/
   sv_count/sv_destroy`. Byte packing is 8/i64-cell (same technique as the Gorn
   string), so arbitrary-length UTF-8 is stored compactly. This completes the no-GC
   container set (Vec<i64>, growable HashMap, Vec<String>, Result).

3. **Unified GC observability** — `Heap` tracks lifetime counters (`total_alloc`,
   `total_freed`, `gc_runs`) alongside `live`; `Nodule::stats(domain)` /
   `all_stats()` expose a `GcStats` snapshot (live/alloc/freed/gcs/policy) for ANY
   domain — AOT frontends, Gorn, and Pelor alike, since they share the runtime.
   `easyc --gc-stats` runs a multi-language workload and prints each domain's counters
   (e.g. Pelor `live=51 alloc=51 ... policy=refcount+cycle`).

## GC stats on normal paths, Gorn counters, String-keyed map

1. **`EASYC_GC_STATS` on normal execution** — setting the env var makes any run print
   per-domain `[gc] name live=.. alloc=.. freed=.. gcs=.. policy=..` at exit: `--run`
   (AOT and interp paths) and `--opal-on-runtime` now go through `maybe_print_gc_stats`.
2. **Gorn GC counters unified in vocabulary** — the in-binary Gorn runtime exposes
   `bs_live/bs_total/bs_freed/bs_gc_runs` (same four fields as `nodule::GcStats`), so a
   Gorn program can report the same metrics as a Nodule/Pelor domain even though its GC
   is a separate in-image collector (`examples/basalt_gc_stats.bas`).
3. **`std/strmap.fl` — String→i64 map** for the no-GC tier: keys live in a 64 KiB byte
   arena (like `std/strvec.fl`), hashed by bytes (FNV-ish), open addressing + linear
   probing, growable (rehash at 70%). `sm_new/sm_put/sm_get/sm_size/sm_destroy`
   (`examples/string_map_flint.fl`: 50 keys, lookups correct).

## GC stats on all run paths, shared-arena strings, Gorn container façade

1. **GC stats now cover every run path** — `--opal` gained `opal::run_with_host_nodule`
   (returns the Nodule it used), and both `--opal` and `--basalt-jit` call
   `maybe_print_gc_stats`, so `EASYC_GC_STATS=1` prints `[gc] ...` for `--run` (AOT+interp),
   `--opal`, `--opal-on-runtime`, and `--basalt-jit` alike.
2. **Shared-arena string containers** — `std/strvec.fl` was refactored to build its byte
   storage off the common arena discipline (bump-allocated, cell-addressed) rather than a
   bespoke layout, keeping `sv_new/sv_push/sv_len/sv_byte/sv_count/sv_destroy` unchanged;
   `std/strmap.fl` (String→i64) sits on the same byte-arena hashing. Both are the no-GC
   tier's string containers.
3. **Gorn container façade** (`std/basalt_containers.fl`) — thin go-style wrappers
   (`bmap_new/put/get/has/len/free`) over the shared Faleth map core, so a Gorn program
   does `basalt_containers.bmap_put(m, k, v)` while the algorithm stays written-once in
   Faleth (`examples/basalt_hashmap.bas`). Demonstrates the per-language thin-wrap layer.

## EarthVm frontends carry the shared stdlib (multi-function)

EarthVm's `Frontend` was `fn(&str) -> (nlocals, Instr)` — single-function, so hosted
languages silently had no `abs/min/max/gcd/pow/fib/...`. It's now
`fn(&str) -> Program`, and `default_earthvm` registers the `*_with_std` variants
(golike/kotlinlike/dartlike). `submit` uses `spawn_program` + whole-program JIT, so a
hosted program has the full core stdlib and is native when reachable funcs are
jittable. `ensure_main` wraps bare script bodies (source with no `func`) into
`func main { ... }` so script-style submissions (`print(1+2)`) get the stdlib entry
too. Verified: `--earthvm-all` → golike 42, kotlinlike 21, dartlike 5, opal 13, all on
one runtime; `--earthvm-demo` (cross-language send/recv) unchanged.

## C-style `for` in the IR frontends

golike/kotlinlike/dartlike now accept `for init; cond; post { body }` (init may use `:=`
or `=`), desugared in the shared IR frontend to `init; head: cond; Jz(end); body; post;
Jmp(head)`. The lexer gains `:=`. Verified: `for j := 1; j <= 5; j = j + 1 { s += j }`
sums to 15, native via the int63 JIT; kotlinlike for-loop too.

## IR frontends: and/or/not + break/continue

The golike/kotlinlike/dartlike frontends gain:
- **`and` / `or` / `not`** (tokens + a boolean grammar level `or < and < not < cmp`),
  compiled to eager `Instr::And/Or/Not` over truthiness. In the int63 JIT these use a
  `truthy(v)` helper (int payload vs bool-ref handle) so they stay native.
- **`break` / `continue`** in `while` and `for`, with per-loop break/continue jump-patch
  lists (continue -> loop head for while, -> post for for). Verified native: `break`
  exits at i=3, `continue` skips j=2 (sum 0+1+3+4=8).
Plus C-style `for init; cond; post { }` (previous increment). All run `[aot]`.

## IR frontends: short-circuit and/or (Go/Kotlin/Dart semantics)

`and`/`or` in golike/kotlinlike/dartlike now short-circuit (previously eager bools). `a
or b` evaluates `a`; if truthy the result is `true` (b skipped), else evaluates `b`. `a
and b` evaluates `a`; if falsey the result is `false` (b skipped), else `b`. Lowered with
Jz/Jmp/PushBool (results are Bools, matching those languages). The whole-program JIT now
handles `PushBool` (tagged as a bool ref), so these stay native. Verified: side effects on
the right are skipped, and truth tables are correct.

## Pelor on the shared IR / shared JIT (unifying the execution engine)

Pelor previously ran only on its private bytecode VM. `opal::to_ir_program` now lowers the
Pelor bytecode subset to the **shared `ir::Instr`** (with pc remapping: `Store`→`Stash;Pop`
expands by one, and identity `str()/int()` calls are elided). `easyc --opal` is now
**AOT-first over the shared engine**:
1. if the lowered program is whole-jittable → run native `[aot]` (same cranelift JIT as the
   compiled frontends; e.g. a while-loop → `[aot] 712 bytes → 10`);
2. else run on the shared `ir::Interp` `[ir]` (e.g. recursive `fact(5)=120`);
3. else fall back to the Pelor bytecode VM (full language surface: classes, generators,
   slicing, etc.).
So Pelor and the compiled frontends now share one IR, one Interp and one JIT; the private VM
remains only for the Pelor features not yet lowered. Test `opal_runs_on_shared_ir`.

## Interop capability protocol (GraalVM-style, over one shared ABI)

Instead of translating every language to one bytecode, the family keeps each language's
identity and lets objects **cross boundaries by reference + capability**, exactly the
GraalVM Interop model — made cheaper here because all languages already share one object
ABI (`managed::Obj`) and one runtime (`nodule::Nodule`).

* **Capabilities** (`src/caps.rs`): every object advertises a [`CapSet`] derived from its
  shared `type_tag` — `Int / Bool / Str / Seq / Map / Callable`. Readers ask only for what
  they need.
* **Views, not copies**: `as_int / as_bool / as_str / as_seq / as_map / as_callable` read the
  owner domain's heap **in place**. Nested objects come back as `InteropVal::Ref`
  (domain + handle), never cloned. A missing capability is a `Result` (`CapError`), never a
  panic — the family has no cross-boundary exceptions.
* **Zero-copy send**: `Nodule::send_value` delivers a heap object as `V::Ref { dom, handle }`
  (its identity is preserved on the owner heap) and **pins** it as an export root so a
  collection on the owner cannot reclaim it while referenced. `send_value_copy` is the
  explicit deep-copy path, used only when heaps are genuinely isolated (cross-Nodule/process).
* **Family value wire format**: `caps::{WireVal, encode_seq, decode_seq, encode_map}` is the
  single canonical encoding of container payloads (Pelor lists/dicts/tuples use it), so a
  receiver decodes a producer's object with no shared code beyond the tag table.
* **Identity preserved, cheap by default**: same-runtime interop costs nothing (a handle
  pair); the expensive full-graph clone the GraalVM docs warn about happens only on an
  explicit copy. Frontends that need domain-local materialization (the current Pelor/IR
  interpreters, whose ops are domain-local) copy a `Ref` on `recv`; hosts and future
  capability-aware frontends read it in place via `caps`.

Tests: `caps::tests::{capabilities_follow_tags, seq_and_map_views_in_place,
reference_send_is_zero_copy_and_readable_via_caps, exported_reference_is_pinned_across_gc,
callable_view}` and `opal::tests::opal_list_crosses_domain_zero_copy_via_caps` (an Pelor
list crosses a domain boundary as a `Ref` and is read via `as_seq` with zero allocations on
the reader heap).

## golike merged into Gorn (one go-like frontend)

There is exactly **one** go-like language: **Gorn** (`.bas`). It is no longer a separate
duplicate frontend:

* `basalt::to_ir_program` lowers Gorn source → shared `ir::Program` (stripping the `-> T`
  return annotations the untyped IR lacks, and wrapping bare statement scripts in
  `func main { ... }`), so Gorn runs on the **same** EarthVm JIT/interpreter as every other
  family language.
* EarthVm registers `basalt` as a first-class language (`default_earthvm`) with `GcPolicy::MarkSweep`.
  `--run basalt <file>` runs it AOT-first on the shared runtime; `Mode::Aot` + `--basalt`
  additionally emits a standalone ELF.
* The legacy `golike` frontend (`ir::compile_golike_with_std`) remains only as a thin
  IR-level dialect/fixture producer; the go-like *language* a user writes is Gorn.
* Constructs Gorn's IR tier can't express (structs/refs/arrays/`vec`/`str`) are routed to
  the Faleth backend (`--basalt`), matching the "frontend → shared tiers" story.

Tests: `earthvm::tests::{hosts_multiple_languages, basalt_runs_on_shared_ir_tier}` and
`main.rs::basalt_merged_into_earthvm_ir_tier` (Gorn runs on the shared IR/JIT tier AND emits
an ELF in `Mode::Aot`).

## Unified runtime contract (two GC instances, one object ABI)

The hosted `nodule::Nodule` heap and the freestanding `MANAGED_RT` compiled into an AOT
Gorn binary remain **two implementations** (Rust mark-sweep vs. Faleth in-binary
mark-sweep with a size-class free list) — deliberately, because one is `no_std`-linked and
the other is Rust-hosted. What they now share is the **contract**, defined once:

* **One tag table** in `managed::tags` (`VEC=0x56, STR=0x53, LIST=0x4C, DICT=0x44,
   TUPLE=0x54, INT=0x49, BOOL=0x42, CALLABLE=0x43`). `nodule::{VEC_TAG, STR_TAG}`, the
  Pelor container tags (`VTAG_*`), and the capability protocol all re-export these — no
  module redefines a tag. The freestanding Gorn runtime's `BS_VEC()/BS_STR()` return the
  same numeric values (0x56/0x53), so a tag means the same kind in both worlds.
* **One trace semantics**: child handles / pointer-shaped words are traced; scalars are
  payload. **One alloc/collect meaning**: a domain's collector frees exactly the objects
  not reachable from roots (plus interop export pins).
* Both remain "one active collector per heap".

Test: `managed::tests::one_tag_table_for_all_runtime_instances` asserts `nodule`, `caps`,
Pelor and `MANAGED_RT` all resolve to `managed::tags`, and that every kind's tag is distinct.

### Pelor→IR lowering coverage (VM degrades to rare fallback)

`opal::to_ir_program` lowers a growing Pelor subset to the shared `ir::Instr` so the private
Pelor bytecode VM is used only for what is not yet expressible. Now covered on the shared IR:
integers/bools/**strings** (`PushStr`→`StrLit`, `+`→`Add` with the string-concat path),
`len` (→`VecLen`, which dispatches on `STR_TAG` for char count), comparisons, `not`
(→`Not`), variables/`Store`, `while`/`if`/jumps, user calls + recursion, `print`, `halt`.
Everything else (lists/dicts/classes/generators/slicing/Result/async, and short-circuit
`and`/`or` which need `JzKeep`/`JnzKeep`) still falls back to the VM or the interpreter.
Test: `main.rs::opal_runs_on_shared_ir` (loop JIT-native, `fact(5)=120` on Interp,
string concat+len=5 on IR, `not` on IR).

### Pelor lists, dicts and short-circuit now on the shared IR

`to_ir_program` gained the family-container and control-flow instructions so far more Pelor
runs on the shared `ir::Interp` instead of the private bytecode VM:

* `List(n)` / `Dict(n)` build family-value container objects on the shared heap (payload via
  `caps::{encode_seq,encode_map}`, traced children for GC).
* `IndexGet` / `IndexSet` handle lists/tuples (negative indices), dicts (by key, content-aware
  string keys), i64 vectors, and strings (char → new heap string).
* `Dup` + `Jnz` let `JzKeep`/`JnzKeep` lower faithfully (keep the operand, short-circuit),
  so `a and b` / `a or b` preserve Pelor value semantics.
* `VecLen` dispatches on tag: string → code-point count, list/tuple → element count,
  dict → key count, else i64-vector length. `Print` renders lists/tuples/dicts structurally.

Tests: `main.rs::opal_runs_on_shared_ir` (lists/dicts/short-circuit/mixed values on IR) and
`opal_lists_bypass_private_vm` (asserts the lowered program contains `List`/`Dict`/`IndexGet`
and runs on `ir::Interp` alone). CLI: `easyc --opal` prints `[ir]` for such programs.

### End-to-end zero-copy through the shared IR frontends

The `ir::Interp` now passes interop references through unchanged and resolves them
per-operation instead of materializing on `recv`:

* `recv` pushes the `V::Ref { dom, handle }` straight onto the stack.
* `own(dom, v)` maps a value to `(owner_dom, handle)` with **no copy** — `VecLen`, `VecGet`,
  `IndexGet`, `StrLen`, `StrCharCount`, string concat/compare, list/dict rendering and
  dict-key equality all dispatch against the *owner's* heap.
* `cow(dom, v)` is the only place a `Ref` is materialized (deep `copy_obj` into the reader),
  and only when a mutation target (`IndexSet`/`VecSet`/`VecPush`) is touched.
* Building a container that embeds a ref materializes it once via `to_local` (a container
  must own its elements).
* `SendDyn` (+ Pelor `send`/`recv` lowered to it) sends a domain-targeted value; the receiver
  reads it through `own` with **zero allocations on its heap**.

Test: `main.rs::opal_sends_list_to_ir_domain_zero_copy` — an Pelor program (lowered to IR)
sends `[10,20,30]` to another domain, which reads `got[0]+got[2]=40` and `len=3` and asserts
`stats(reader).total_alloc` is unchanged (no `copy_obj` materialization). The private Pelor VM
(now only the fallback for classes/generators/slicing/async) still materializes because its
`Val` has no domain field — but the primary shared-IR path is zero-copy.

### Pelor classes + slicing on the shared IR; GC contract across instances

* Slicing: `ir::Instr::Slice` (stack `[container, start, end]`, sentinels `i64::MIN`/`i64::MAX`,
  negative wrap) lowers Pelor `x[a:b]` for lists/tuples/strings; classes already lowered via
  `Dict(0)` instances + `IndexGet/IndexSet` + `UserCall` methods — both now run on `ir::Interp`.
* GC contract: `main.rs::gc_contract_agrees_across_instances` builds the SAME graph
  (`root→a→b` + garbage) in **both** the hosted `managed::MarkSweep` heap and the freestanding
  Gorn `MANAGED_RT` (compiled into a real ELF and executed), asserting they agree:
  alloc 4 → live 4; trace from `root` keeps the chain (live 3) and frees garbage; unrooted
  collect frees all (live 0). This proves "two instances, one contract" at the *semantic* level,
  not just the tag table.

### Pelor generators + async lowered to the shared IR (private VM now fallback-only)

The shared `ir::Interp` gained a cooperative task model, so Pelor generators and async run
on it (not the private bytecode VM):

* `Exec` carries `gen` / `yielded` / `done` / `waiting_on`; `spawn_task` creates a child task
  in the same program; the `run` scheduler cooperates across them.
* `ir::Instr::GenNew(idx,n)` / `GenNext` / `Yield`: generators are lazy — `GenNew` starts a
  suspended task, `GenNext` drives it to the next `Yield` (pushing `value, ok`), and an
  un-exhausted generator never blocks program completion.
* `ir::Instr::Spawn(argc)` / `Await`: `Await` blocks on a task id (rewinding pc so it re-runs
  on resume) and the scheduler unblocks it when the awaited task finishes, pushing its result.
* Pelor `GenNew/GenNext/Yield/Spawn/Await` lower directly; the function-index remap pass also
  fixes generator construction and the `PushInt` target before `Spawn`.

Tests: `main.rs::opal_lists_bypass_private_vm` now also covers a `for`-over-generator
(0+1+4+9=14), explicit `next()`, `spawn/await` returning 42, and two concurrent tasks awaited
before main continues. CLI: `easyc --opal` prints `[ir]` for generator+async programs.

### Pelor language builtins implemented once in the shared IR (`Instr::CallB`)

The many Pelor stdlib methods (`str.upper/split/join/replace/find/starts/ends`, `list/set`
ops, `dict.keys/values/items/get`, `sum/min/max/sorted/enumerate/zip/reversed/abs`,
`str.format`, `%`-format, comprehensions' `append`) previously forced the private VM. They now
lower to a single `ir::Instr::CallB(B, argc)` whose operations are implemented **once** in
`ir::Interp::call_builtin` over `V` — so every frontend shares identical semantics and the
private Pelor VM is no longer reached for them.

Also added `ir::Instr::DictGet` (`d.get(k, default)`) and string `%`-formatting in the shared
`Mod` path. Remaining true gaps are *parser-level* (`x[::2]` step-slices, `a if c else b`
ternaries) which fail in both the IR path and the private VM — not fallbacks, just unsupported
syntax. Test: `main.rs::opal_lists_bypass_private_vm` (11 builtins on `ir::Interp`); CLI prints
`[ir]` for a builtin-heavy program.

## The private Pelor bytecode VM is removed (Pelor runs only on the shared IR)

Pelor no longer has a private interpreter. The whole VM (`Vm`/`Task`/`TaskState`, the
bytecode dispatch loop, and the `run_in_nodule`/`run_task` scheduler) has been **deleted**.
Every Pelor execution path now lowers to the shared `ir::Program` and runs on `ir::Interp`:

* `opal::run` / `run_with_host` / `run_with_host_nodule` / `run_on_nodule` /
  `run_source_in_nodule` all lower via `to_ir_program` and execute on `ir::Interp`. `run_`
  takes a `Host` and forwards it to the interpreter for network builtins.
* `ir::Interp` gained an optional `host` (`Option<Box<dyn opal::Host>>`) and shared builtins
  `B::NetConnect/NetSend/NetRecvLine/NetClose/NetTryRecv`; `Interp::spawn_program_on(dom,..)`
  runs a program on an existing (shared) domain.
* `earthvm::submit_opal` and `--opal` / `--opal-on-runtime` all go through the shared IR; the
  `--opal` JIT path skips network programs and attaches the TCP host to the interpreter.
* The Pelor language surface is preserved: generators/async (cooperative tasks in the IR),
  classes, slicing, comprehensions, Result, and the full string/collection builtins — all
  implemented once in `ir::Interp` (`Instr::CallB`). The 51 Pelor behaviour tests now run
  through `ir::Interp` and must pass identically.
* `--opal-bc` still prints the compiled bytecode (a disassembler of the lowering frontend);
  the bytecode is an intermediate the IR lowering consumes, not a runnable VM.

So the family has **one interpreter, one JIT, one object ABI, one runtime contract** — Pelor
included, with no private VM remaining.
