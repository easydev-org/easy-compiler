# SSA unification — status & plan

Goal: **every language lowers to the one canonical SSA IR** (`ssa::Program`) and runs on the
same three engines (interpreter / cranelift-native / wasm). This file is the scoreboard.

## Done (lowers to SSA, output matches evaluator)

| language | `lower_ssa` | value classes exercised |
|---|---|---|
| Saren | `spinel::lower_ssa` | scalars (int/bool/str), calls, if/else, while, recursion, given-passing |
| Tir | `mica::lower_ssa` | records/objects, fields, structural typing |
| Kael | `jade::lower_ssa` | Result channel (`Ok`/`Err`/`?` propagation), scalars |
| Orin | `obsidian::lower_ssa` | lambda-lifted closures, modules→records, functors, lambda application |
| Halen | `diamond::lower_ssa` | lazy `const`, type-class `show`/methods, lambdas, arith |
| Jorath | `tourmaline::lower_ssa` | n-dim arrays (zeros/index/set/sum), `.op` broadcast, vars-as-cells, if/while/for |
| Sylth | `quartz::lower_ssa` | identity objects + ARC (`live=`), struct value-copy, fields |
| Ruven | `graphite::lower_ssa` | ownership-checked; int/bool/str moves, borrow `&x` (copy) + `*r`, drop is static |
| Dorn | `amber::lower_ssa` | event loop (microtask queue via Schedule), generational GC (`young=/old=` from minor collection) |
| Elvar | `onyx::lower_ssa` | actor mailbox (SendMsg/RecvTag/RecvAny, selective receive), supervision restart/escalate logs |
| Kelth | `fluorite::lower_ssa` | algebraic effects: single-op handler, perform/resume (continue with value) and no-resume (discard continuation) |
| Corin | `slate::lower_ssa` | persistent maps (MapOp assoc/get/count), STM refs + commit/abort with invariant rollback + txn log |
| Gorn | `stack_to_ssa::convert` | reuses its stack `ir::Program` -> SSA (scalars, locals, control flow, calls) |
| Pelor | `stack_to_ssa::convert` | reuses its stack `ir::Program` -> SSA |
| Faleth | `flint_ssa::lower_ssa`/`lower_ssa_with_modules` | scalars, structs/refs, arrays, for/switch/break/continue, **imports/module linking**, string-expansion, generic monomorphisation, defer (block-scoped, exact), syscalls (Syscall op + host memory model) and str_* runtime over mmap; atomics/fibers still use backend.rs (18/40 examples lower) |

SSA feature coverage: scalars, aggregates/arrays, named records, Result, first-class
closures, thunks (MakeThunk/Force), mutable cells (RefNew/RefGet/RefSet).

Proof: `tests/ssa_conformance.rs`, `tests/spinel_unified.rs`, `tests/mica_ssa.rs`,
`tests/jade_ssa.rs`, and the cross-engine proof (`tests/ssa_engines.rs`,
`tests/ssa_native_run.rs`, `tests/ssa_native_rec.rs` — interpreter == native == wasm on
`fib(10)=55`).

## Remaining (need an IR feature before they can lower faithfully)

The SSA IR today is **eager, value-semantic, statically-called**. Each remaining language
uses a feature SSA must gain first — this is the concrete migration queue:

| language | needs IR feature | notes |
|---|---|---|
| Orin | ~~first-class closures~~ **DONE** | migrated to SSA via closure conversion |
| Halen | ~~lazy thunks~~ **DONE** | `const` skips arg 2 (SSA MakeThunk/Force added too) |
| Sylth | ~~reference heap + RC~~ **DONE** | objects(NewObj/ObjGet/ObjSet/ObjRelease) + `live=` from live-object count |
| Dorn | ~~event loop + generational GC~~ **DONE** | microtask queue (Schedule) runs after sync; minor GC promotes roots (`young=/old=`) |
| Kelth | ~~algebraic effects~~ **DONE** | handler split at perform; resume continues inner with value, no-resume discards |
| Elvar | ~~actors + supervision~~ **DONE** | mailbox (SendMsg/RecvTag/RecvAny) + selective recv; supervision logs reproduced |
| Corin | ~~persistent maps + STM~~ **DONE** | MapOp + ref cells; dosync commit/abort-branch, invariant rollback, txn log |
| Jorath | arrays done; **multiple dispatch** remains | array/broadcast subset on SSA; dispatch-by-type needs runtime tags |
| Ruven | ~~AOT via Faleth path~~ **runtime DONE** | runtime now lowers to SSA (check() still enforces ownership) |
| Gorn | ~~stack IR~~ **DONE via converter** | `stack_to_ssa::convert` maps its ir::Program to SSA |
| Faleth | **scalar subset DONE**; structs/refs/arrays/switch/defer remain | `flint_ssa::lower_ssa` covers scalars; backend.rs retained for rich features until they lower too |
| Pelor | ~~VM/stack IR~~ **DONE via converter (scalar subset)** | `stack_to_ssa::convert`; dynamic objects/dicts still fall back |

## What "unified" requires (ordered)

1. **Closures/thunks** in SSA (unlocks Orin, Halen): add `Fn`/`Thunk` value type and
   `CallIndirect` / `Force`.
2. **Reference heap** in SSA (unlocks Sylth): `NewObj`/`LoadField`/`StoreField` with identity
   + an RC/GC pass in the runtime.
3. **Concurrency/effects** (unlocks Dorn, Kelth, Elvar, Corin): effect/scoped-continuation
   ops and an actor/STM runtime — these map onto `Nodule`/`EarthVm` domains.
4. **Arrays+dispatch** (unlocks Jorath): shape-carrying array value + multi-method.
5. **Retire legacy** (Faleth `backend.rs`, `ir::Instr` stack VM, text-transpilation): after each
   language lowers to SSA, delete its parallel path so exactly ONE pipeline remains.

Each row is a self-contained increment: extend `ssa::Inst`, implement in the interpreter, add
native/wasm lowering or gate, then write the language's `lower_ssa` and a conformance test.
