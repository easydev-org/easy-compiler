# Compiler architecture: one SSA mid-end IR

The family has **one canonical intermediate representation** — an SSA mid-end IR — and
every language lowers to it. This is the "clean, unified" architecture (chosen as option A).

```
 language source
   │  parse        (per language: its surface syntax)
   │  check        (per language: types / ownership / effects / …)
   ▼
 lower() ─────────▶  ssa::Program     ◀── THE canonical IR (virtual registers + basic
                       │                  blocks + block parameters, i.e. phi)
          ┌────────────┼─────────────────────────┐
          ▼            ▼                          ▼
   ssa::Interp   ssa_native (cranelift)     ssa_wasm
   (interpret)   (x86-64 machine code,      (portable .wasm)
                  optimizable SSA→SSA)
```

## Why SSA (not a stack machine)

The IR is **virtual-register + basic-block + block-parameter SSA** — every instruction names
its operands and its result (`r3 = add r1, r2`), each register is assigned once, and
control-flow joins use block parameters (a phi). This is exactly Cranelift's / LLVM's model,
which is why:

* **optimization is possible** — constant folding, CSE, DCE, inline, escape analysis need
  explicit dataflow, not an implicit operand stack;
* **lowering is 1:1** — SSA→cranelift and SSA→wasm need *no* "reconstruct registers from a
  stack" guesswork (the weakness of the old stack IR's JIT);
* static-typed frontends can carry types on registers and optimize strongly.

The old stack/bytecode IR (`ir::Instr`) is retained only as a legacy interpreter format and
is being retired; new work targets `ssa`.

## The three engines (same program, one semantics)

Given one `ssa::Program`, all three run it and must agree (verified in tests):

| engine | file | what it is |
|---|---|---|
| `ssa::Interp` | `src/ssa.rs` | reference semantics (tree/block interpreter) |
| `ssa_native` | `src/ssa_native.rs` | SSA → cranelift → x86-64 machine code / ELF |
| `ssa_wasm` | `src/ssa_wasm.rs` | SSA → `.wasm` (each SSA block → a wasm block; regs → locals) |

Verified end-to-end: `fib(10)` = **55** on the interpreter, on real native machine code
(`ssa_native`, executed via mmap), and in Node's WebAssembly engine (`ssa_wasm`).

## How a language plugs in

A language keeps only its parser + checker, then implements `lower_ssa(src) -> ssa::Program`
using the shared `ssa::FnBuilder` (straight-line `const`/`bin`/`load`/`define`/`call`, and
structured `if_else` / `while_loop` that thread live variables through block parameters).
That's it — it immediately runs on all three engines and compiles to native and wasm.

Reference implementation: `src/spinel.rs::lower_ssa`.

## Migration status

* **Done:** SSA IR + interpreter + cranelift backend + wasm backend (all proven).
* **Done:** Spinel lowers to SSA (template for the rest).
* **In progress:** migrating the remaining languages from the legacy stack IR
  (`ir::Instr`) / bespoke evaluators to `lower_ssa`, and retiring the parallel
  Flint-AST backend (`backend.rs`) and text-transpilation paths so there is exactly ONE
  pipeline.
