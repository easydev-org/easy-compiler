# Family module system — one mechanism for every easy language

The module system is **shared across the whole easy language family** (Faleth now;
Java-like / Kotlin-like / Scala-like later), not Faleth-specific. Its purpose is
that code written in one family language can be **used natively by another** when
their runtimes are compatible — no bespoke bridge per pair.

## The core idea: one neutral module IR

A module's public surface — its exported **types** and **function signatures** —
is lowered to a single, language-neutral IR (`src/module.rs`, `ModuleIr`). Every
family language:

* **exports** by lowering its exported surface to `ModuleIr`, and
* **imports** by parsing another module's `ModuleIr` and resolving calls against it.

Because the *type model* (`types::Type` / `flint_ty::Ty`) and the *calling
convention* (`library.rs` family ABI) are also shared, a cross-module call is a
**direct, typed call with zero marshalling** whenever the runtimes agree (same
value/pointer model). When they do not agree (e.g. a future GC'd runtime vs a
manual one), the *same* `ModuleIr` drives the marshalled/stub path
(`marshal.rs`, `stub.rs`) instead — the interface does not change, only the
transport (see `docs/multi-runtime.md`).

```
   Faleth module        Java-like module      Kotlin-like module
        │                     │                     │
        └────── export ───────┴────── export ───────┘
                              ▼
                    ModuleIr (neutral: structs + fn sigs [+ body])
                              ▼
                     import into any family language
                              ▼
        direct typed call (compatible runtime)  |  marshal over schema (differing runtime)
```

## The IR (stable text form)

```text
module vec
  lang flint
  struct Pair
    field a i64
    field b i64
  fn sum
    param p ref Pair
    ret i64
```

`lang` is informational; the rest is identical regardless of the source language
— that equality is the guarantee. `ModuleIr::parse`/`render` round-trip it.

## What this repo implements (Faleth as the first client)

- **Export:** `easyc --module-abi <file.fl> [name] [lang]` prints the module IR.
  `ModuleIr::from_program` builds it from a parsed program (structs + all
  functions; bodies retained for same-image linking).
- **Import:** `easyc <main.fl> --import <mod.fl>` (any number) parses each module,
  merges its structs into the type/layout context, resolves `module.func(...)`
  calls, and **links the module's native body into the same image** — a direct
  typed call (zero marshalling), valid because both sides share the family ABI.
- **Surface syntax:** `import name;` (top-level or in-body) plus `name.func(args)`.
- **Checks:** the type checker resolves `name.func` against imported signatures
  (arity + argument types) and rejects calls to modules that were not imported;
  imported structs are available for layout and field access.

Example: `examples/modules.fl` imports `examples/mods/geometry.fl`
(`geometry.manhattan(p)`), builds with
`easyc examples/modules.fl --import examples/mods/geometry.fl --target linux`,
and returns 7.

## Why "native use" works, and when it doesn't

- **Same runtime family (no-GC, value/pointer, family ABI):** a module's body is
  compiled into the caller's image; calls are exactly like local calls. This is
  what Faleth↔Faleth (and future no-GC family languages) get.
- **Different runtimes (GC/dynamic vs manual):** do **not** share an address
  space. The same `ModuleIr` instead generates client/server **stubs** and the
  call crosses via **marshalling / IPC** (the capability boundary). The module
  *interface* is still the single source of truth; only `stub::Transport` differs.

So "module" is the family's one interop unit: it is the same description whether
the peer is linked in-image or reached over IPC.

## Adding a new family language

1. Lower its exported declarations to `ModuleIr` (reuse `types`/`flint_ty`).
2. Consume other modules' `ModuleIr` to type-check `module.func` calls.
3. Emit the family ABI call (direct link if runtime-compatible; else stubs).
No change to the IR or to existing languages is required.
