# Code-generation backends

The compiler is **multi-backend by design**. Every language lowers to the shared,
stack-based IR ([`ir::Instr`](../src/ir.rs) — 49 ops, dynamic `V` values, `Obj` heap
handles, domains, generators). That IR is **ours**, not cranelift's: cranelift is only one
backend's internal representation, never the surface.

```
source ──front-end──▶ ir::Program (our stack IR)
                          │
              ┌───────────┴────────────┐
              ▼                         ▼
   CraneliftBackend              WasmBackend
   (IR → cranelift SSA →         (IR → .wasm stack machine)
    x86-64 machine code)         portable: browser / edge / WASI
              │                         │
              ▼                         ▼
        native bytes               .wasm module
```

The seam is the [`target::Backend`](../src/target.rs) trait and the
[`target::Backends`](../src/target.rs) registry:

```rust
pub trait Backend {
    fn id(&self) -> &'static str;
    fn output(&self) -> Output;             // Native | Wasm
    fn tier(&self) -> Tier;                  // Jit | Aot
    fn supports(&self, instr: &Instr) -> bool;
    fn supports_program(&self, p: &Program) -> bool;   // default: all instrs
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String>;
}
```

Adding a target = implement `Backend` (codegen) for a new `Output`. Runtime services
(GC, strings, vectors, domains, builtins) live in `Nodule`/`Services`, so a backend only
emits code that *calls* them — it never re-implements language semantics.

## Backends

| id | output | tier | wraps |
|---|---|---|---|
| `cranelift-x86_64` | `Native` | AOT | `jit::compile_program` (IR → cranelift → x86-64) |
| `wasm32` | `Wasm` | AOT | hand-emitted `.wasm` (no new crates) |

`target::compile_to(&program, Output::Wasm)` picks the first backend that
`supports_program` and compiles it; if none supports the program it returns an error
(and the caller falls back to the interpreter).

## WASM backend

The wasm backend (`src/backend_wasm.rs`) proves the IR is portable — the *same* IR that
becomes x86-64 also becomes a runnable `.wasm` module. Our IR and wasm are both stack
machines, so arithmetic/compare/logic/locals map 1:1. Arbitrary `Jmp`/`Jz`/`Jnz` targets
(flat program counters) are bridged with a **dispatch loop** (`br_table` over a `pc`
local), the IR operand stack lives in linear memory (`sp` global, 8-byte `i64` slots),
and `Print` becomes a host import `env.print(i64)`.

Supported subset: integers/bools, arithmetic/logic/compare, locals (`Stash`/`Load`),
`Dup`/`Pop`, `Jmp`/`Jz`/`Jnz`, `Call`/`Return`, `Print`, `Halt`. Objects, strings,
vectors, domains, generators and actors stay on the native/interpreter path for now.

Try it:

```
easyc --wasm flint examples/answer.fl -o answer.wasm   # CLI
# or in a real engine (Node):
node -e "WebAssembly.instantiate(require('fs').readFileSync('answer.wasm'),
  {env:{print:console.log}}).then(({instance})=>console.log(instance.exports.main()))"
```

## Adding a new backend (e.g. aarch64 native, or a second wasm path)

1. Add an `Output` variant if the artifact kind is new.
2. Implement `Backend`: advertise `supports`, encode `ir::Instr` → target bytes.
3. Register it in `Backends::default_set()` (or build a custom set).
4. Nothing else changes — front-ends and IR are untouched.
