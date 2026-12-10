# easy multi-language interop — heterogeneous runtimes at a capability boundary

Question this answers: can different languages in the easy ecosystem have very
different characteristics (Go-like GC runtime, Python-like dynamic typing,
Zig-like no-runtime manual memory), and can libraries written in each call each
other?

## Two worlds: inside a runtime (free) vs at the boundary (constrained)

* **Inside a language's own runtime**: fully free. A Go-like server runs its own
  goroutine scheduler + GC; a Python-like server is dynamic + GC; a Zig-like
  server has no runtime and manages memory manually. On easyos each language is
  its **own server / own address space**, so they never corrupt each other — the
  capability kernel isolates them for free.

* **At a cross-language boundary**: constrained by *runtime* compatibility, not
  syntax. Two runtimes cannot directly share each other's objects:
  - a Python object (dynamic, GC-managed) **cannot** be handed as a raw pointer
    to Zig (Zig cannot interpret it; Python's GC cannot see Zig's reference and
    may collect it);
  - ownership of a GC'd value across runtimes is undefined without a protocol.

## So "can they call each other?" — yes, through a common boundary ABI

Cross-language calls go through a **shared representation**, never raw shared
objects (unless memory models are identical). Three strategies:

| Strategy | Mechanism | Works for | Cost |
|---|---|---|---|
| **Marshalling** | encode value to bytes at the boundary; peer decodes per schema | **any** pair | copy/encode overhead |
| **Handles** | pass an opaque handle into the owner runtime's table; peer calls via ABI | GC ↔ non-GC (JNI `jobject`, COM) | per-call indirection |
| **Shared memory (zero-copy)** | both sides agree on exact layout + ownership; share a region | only matching models (Zig ↔ Rust via C ABI) | zero, but strict |

Rule of thumb: **the more divergent the memory models, the more the boundary must
flatten through marshalling/handles.** GC'd ↔ GC'd still needs to negotiate which
GC owns the value → marshalling is usually simplest.

## The easyos architecture (capabilities make this clean)

```
 Python server (GC, dynamic)   ─┐
 Go server (goroutines + GC)    ─┼─ IPC over capability endpoints ─┐
 Zig server (no runtime, manual)─┘                                 │
        schema (shared Type IR) defines the boundary types ───────┘
```

* Each language runtime is independent (own library internals: GC / dynamic /
  manual — whatever it wants).
* Cross-language call = **IPC + marshal per schema**, or **pass a shared region
  capability for zero-copy** when layouts agree.
* **Comptime-generated stubs** (from the schema) make the call *look* local while
  the marshalling + IPC happen underneath — this is exactly the "no separate
  buf step, generate at compile time" goal.

This mirrors proven systems: **Genode** (multi-language components over
capability IPC), **WASM Component Model / WIT** (one interface, per-language
bindings), **COM** (interfaces + handles), **D-Bus** (schema'd messages).

## What this means concretely for libraries

* A Go-like library and a Zig-like library **can call each other** — via the
  schema-defined interface, marshalled at the boundary.
* They **cannot** pass raw internal object pointers to each other (barring
  identical memory models like Zig ↔ Rust over the C ABI).
* "Looks like a direct call" is achievable: generate stubs from the schema; the
  marshalling/IPC is hidden.

## Status / plan

- [x] shared Type IR + schema language (types defined once)
- [x] another frontend type-checks against the imported schema (prototype)
- [x] **boundary marshalling** prototype: encode/decode a schema value to a
      canonical byte layout (the concrete cross-runtime boundary)
- [ ] comptime stub generation from the schema (turn the boundary into callable
      functions per language)
- [ ] per-language runtime kinds registered with the compiler (gc / dynamic /
      manual) so codegen knows how a value crosses the boundary
