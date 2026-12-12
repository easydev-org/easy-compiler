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
  identical memory models).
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

## ABI vs runtime semantics — two different things

A common confusion: "can these languages share one binary?" is NOT an ABI
question. Separate the layers:

| Layer | Who handles it | Effect on single-binary |
|---|---|---|
| Object-passing rule ("don't hand a GC object to a manual language") | **compile-time** type/ownership check | decides direct/copy/handle — same in single- and multi-binary. NOT a blocker. |
| **Runtime coexistence** (two GCs, two allocators, two schedulers, TLS, panic/unwind, init) | **link-time + run-time** | **this is the real single-binary gate** |

So:
* **Unifying the calling convention / struct layout (a family ABI) is entirely
  yours to define** — all Faleth-family languages share the cranelift backend, so define
  one family ABI. That is *not* the obstacle (and "waiting for C-ABI" was an
  inaccurate way to say it — the right phrase is "waiting for the runtimes to
  coexist").
* **The compile-time check does not make single-binary feasible or infeasible.**
  It only makes *data* safe across the boundary (copy/handle), which holds in
  both forms. Single-binary additionally requires the **runtimes** to fit in one
  address space: two GC heaps, two allocators, two schedulers, TLS, panic/unwind
  and init must not collide — a link/runtime problem, not a type-check problem.
* **When are they compatible enough for one binary?** Only when their memory
  ownership models agree (all no-GC/manual sharing one allocator; or all using
  the *same* GC). A no-GC ↔ GC pair must go through copy/handle even inside one
  address space — because they disagree on *who owns / may move* a value.

### Deployment forms
* **Form A (default): multiple processes.** Each language is its own server ELF
  in its own address space — isolation *is* how differing runtimes avoid
  conflict. Cross-language calls = capability IPC + marshalling.
* **Form B: single binary.** Only for runtime-compatible languages. The
  compile-time contract is unchanged; only the `Transport` changes from IPC to a
  direct call (zero marshalling). `stub::Transport` already abstracts this.

## "Using language A to write tests for language B" — yes, without runtime compat

Runtimes (Go-like GC vs Python-like GC) will never share an address space, so
single-binary is out for them. But that never blocks *testing*, because a test is
one process driving/verifying another over the boundary:

```
python-like test process ──schema interface + IPC──► go-like code (own process/runtime)
```

Two test forms work:
* **Contract / black-box tests**: drive B's server via its interface and check
  outputs — over the same marshalled boundary production uses.
* **Test doubles / mocks** (`src/mock.rs`'s `RecordingMock`): language A stands up
  a mock implementing an interface that B's code depends on; the mock records
  every call (order, args, counts), returns scripted replies, and can inject
  failures. This is the classic DI test-double pattern, fully valid cross-process.

**Only impossible part**: white-box peeking at B's private memory/objects (needs a
shared address space). Unit tests mostly assert *behavior and contracts*, which is
exactly what this enables — and testing across the boundary also proves the
interop path itself.
