# SSA unification — status & plan

Goal: **every language lowers to the one canonical SSA IR** (`ssa::Program`) and runs on the
same three engines (interpreter / cranelift-native / wasm). This file is the scoreboard.

## Done (lowers to SSA, output matches evaluator)

| language | `lower_ssa` | value classes exercised |
|---|---|---|
| Spinel | `spinel::lower_ssa` | scalars (int/bool/str), calls, if/else, while, recursion, given-passing |
| Mica | `mica::lower_ssa` | records/objects, fields, structural typing |
| Jade | `jade::lower_ssa` | Result channel (`Ok`/`Err`/`?` propagation), scalars |
| Obsidian | `obsidian::lower_ssa` | lambda-lifted closures, modules→records, functors, lambda application |
| Diamond | `diamond::lower_ssa` | lazy `const`, type-class `show`/methods, lambdas, arith |
| Tourmaline | `tourmaline::lower_ssa` | n-dim arrays (zeros/index/set/sum), `.op` broadcast, vars-as-cells, if/while/for |
| Quartz | `quartz::lower_ssa` | identity objects + ARC (`live=`), struct value-copy, fields |
| Graphite | `graphite::lower_ssa` | ownership-checked; int/bool/str moves, borrow `&x` (copy) + `*r`, drop is static |
| Amber | `amber::lower_ssa` | event loop (microtask queue via Schedule), generational GC (`young=/old=` from minor collection) |
| Onyx | `onyx::lower_ssa` | actor mailbox (SendMsg/RecvTag/RecvAny, selective receive), supervision restart/escalate logs |
| Fluorite | `fluorite::lower_ssa` | algebraic effects: single-op handler, perform/resume (continue with value) and no-resume (discard continuation) |
| Slate | `slate::lower_ssa` | persistent maps (MapOp assoc/get/count), STM refs + commit/abort with invariant rollback + txn log |
| Basalt | `stack_to_ssa::convert` | reuses its stack `ir::Program` -> SSA (scalars, locals, control flow, calls) |
| Opal | `stack_to_ssa::convert` | reuses its stack `ir::Program` -> SSA |
| Flint | `flint_ssa::lower_ssa`/`lower_ssa_with_modules` | scalars, structs/refs, arrays, for/switch/break/continue, **imports/module linking**, string-expansion, generic monomorphisation, defer (block-scoped, exact), syscalls (Syscall op + host memory model) and str_* runtime over mmap; atomics/fibers still use backend.rs (18/40 examples lower) |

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
| Obsidian | ~~first-class closures~~ **DONE** | migrated to SSA via closure conversion |
| Diamond | ~~lazy thunks~~ **DONE** | `const` skips arg 2 (SSA MakeThunk/Force added too) |
| Quartz | ~~reference heap + RC~~ **DONE** | objects(NewObj/ObjGet/ObjSet/ObjRelease) + `live=` from live-object count |
| Amber | ~~event loop + generational GC~~ **DONE** | microtask queue (Schedule) runs after sync; minor GC promotes roots (`young=/old=`) |
| Fluorite | ~~algebraic effects~~ **DONE** | handler split at perform; resume continues inner with value, no-resume discards |
| Onyx | ~~actors + supervision~~ **DONE** | mailbox (SendMsg/RecvTag/RecvAny) + selective recv; supervision logs reproduced |
| Slate | ~~persistent maps + STM~~ **DONE** | MapOp + ref cells; dosync commit/abort-branch, invariant rollback, txn log |
| Tourmaline | arrays done; **multiple dispatch** remains | array/broadcast subset on SSA; dispatch-by-type needs runtime tags |
| Graphite | ~~AOT via Flint path~~ **runtime DONE** | runtime now lowers to SSA (check() still enforces ownership) |
| Basalt | ~~stack IR~~ **DONE via converter** | `stack_to_ssa::convert` maps its ir::Program to SSA |
| Flint | **scalar subset DONE**; structs/refs/arrays/switch/defer remain | `flint_ssa::lower_ssa` covers scalars; backend.rs retained for rich features until they lower too |
| Opal | ~~VM/stack IR~~ **DONE via converter (scalar subset)** | `stack_to_ssa::convert`; dynamic objects/dicts still fall back |

## What "unified" requires (ordered)

1. **Closures/thunks** in SSA (unlocks Obsidian, Diamond): add `Fn`/`Thunk` value type and
   `CallIndirect` / `Force`.
2. **Reference heap** in SSA (unlocks Quartz): `NewObj`/`LoadField`/`StoreField` with identity
   + an RC/GC pass in the runtime.
3. **Concurrency/effects** (unlocks Amber, Fluorite, Onyx, Slate): effect/scoped-continuation
   ops and an actor/STM runtime — these map onto `Nodule`/`EarthVm` domains.
4. **Arrays+dispatch** (unlocks Tourmaline): shape-carrying array value + multi-method.
5. **Retire legacy** (Flint `backend.rs`, `ir::Instr` stack VM, text-transpilation): after each
   language lowers to SSA, delete its parallel path so exactly ONE pipeline remains.

Each row is a self-contained increment: extend `ssa::Inst`, implement in the interpreter, add
native/wasm lowering or gate, then write the language's `lower_ssa` and a conformance test.
