# Shared managed runtime — what can be reused across Go/Kotlin/Dart-like languages

Question: if we build many languages, can a Go-like, a Kotlin-like and a Dart-like
language **share one embedded runtime** (each with its own GC choice) so their
exported libraries **natively interoperate**?

## Short answer

- **Yes, if** they share ONE **object model** (object header + layout) and ONE
  **trace protocol** (enumerate child references), and pick GC as a **pluggable
  policy over that shared model** — exactly how the JVM lets Java/Kotlin/Scala
  interoperate while swapping Serial/Parallel/G1/ZGC. (`src/managed.rs` sketches
  this: `ObjHeader`, `Trace`, `Gc`, `GcPolicy`, `can_native_interop`.)
- **But** a process has **ONE active collector** over a heap. "Each language its
  own GC" can only mean *different deployment choice* or *different policy over
  the same model* — **never** two collectors managing the same shared objects at
  once. And a **moving** GC forces cross-language references to be **handles**
  (JNI-`jobject`-style), not raw pointers.

## The layering (reuse by layer, same rule as atomics/fibers)

| layer | reusable across the managed languages? | notes |
|---|---|---|
| syscalls / I/O / event loop | ✅ | neutral byte plumbing |
| allocator | ✅ (behind the GC) | one heap owner |
| **object header + layout + `Trace` protocol** | ✅ **the crux** | share it ⇒ native interop; skip it ⇒ marshal only |
| **GC algorithm** | ✅ as a pluggable `Gc` policy | refcount / mark-sweep / generational |
| **GC semantics (moving? when?)** | ❌ must be ONE per heap | else A's pointers move under B |
| goroutine / isolate / thread model | ⚠️ only if the concurrency model is unified | Go M:N ≠ Dart isolates ≠ Loom |

## What this means concretely

- **Faleth (systems, manual+defer) is out** — no GC, value semantics; it only
  participates via ABI直链 or marshalling. It never uses the managed runtime.
- **Managed tier (Gorn=Go-like, Kael=Kotlin-like, a future Pelor/or Dart-like)**
  *could* share one runtime: one object model + selectable GC. Then a lib exported
  by one is directly callable by another (JVM-style).
- **Cost/risk**: this is CLR/JVM-scale work, and it *merges the memory model* of
  those languages — a deliberate tension with the charter's "one memory model per
  language". It is worth it **only** for frequent, zero-copy cross-language use.
  For occasional calls, the current "same-model → direct link; different-model →
  marshal" boundary is cheaper and simpler.
- **Pelor today** uses refcount+cycle (`GcPolicy::RefcountCycle`). It could join the
  shared runtime only by adopting the shared object model + one selected policy;
  otherwise it stays behind the boundary.

## `can_native_interop` (the gate)

Two managed languages may interop natively iff:
1. they select the **same** `GcPolicy` (one collector per heap), AND
2. if that policy is **moving**, references are **handle-based** (raw pointers move
   → dangle).

## Recommended path (low risk, paves the way)

Do **not** build "easyVM" now. Instead:
1. define the **family object ABI sketch** — `ObjHeader` + `Trace` + root-scan
   convention (`src/managed.rs`, done);
2. define **GC as a `Gc` trait** (a strategy), ship Pelor's refcount+cycle as one
   implementation, leave `MarkSweep`/`Generational` as future impls;
3. extract **allocator + I/O/event loop** into a shared layer;
4. **merge into one process only when a second managed language actually exists** —
   at which point "shared object model + pluggable GC" is already the interface.

This mirrors the whole project's rule: **backend-neutral primitives reuse freely;
the higher the memory/object model, the higher the reuse bar.** Sharing a heap is
the highest bar — it is a runtime decision, deferred until there is a second tenant.

## The foundation is now REAL (not just a spec) — `src/managed.rs`

Concrete, tested implementations proving GC is a pluggable strategy over one object
model:

- **`Heap`** — a non-moving slab of `Obj { header, data, children:[Handle] }`.
  `Handle` is an index, so a collection never invalidates references.
- **`Trace` protocol** — `trace_children(&self, out)` enumerates outgoing handles.
- **`Gc` trait** — `alloc / safepoint / collect / name / moving`.
- **Two working policies over the SAME heap** (this is the pluggability proof):
  - `MarkSweepGc` — mark from roots, sweep unmarked; frees unreachable objects and
    **cycles**; reuses freed slots; threshold-driven safepoint. Non-moving.
  - `RefcountGc` — refcount+cycle: recompute incoming-edge counts, then the same
    root-mark sweep reclaims refcount>0-but-unreachable cycles (CPython's model).
- **`can_native_interop(a,b,handle_refs)`** — the gate: same policy, and a moving
  policy requires handle-based refs.

Tests: frees unreachable, collects unreachable cycle, rooted cycle survives, freed
slots reused, threshold safepoints, both policies reclaim the same cycle, reachable
set, interop gate. So "different GC per managed language" is now concretely
"different `Gc` impl selected at deployment over one `Heap`" — exactly the JVM model.

What's intentionally NOT done: wiring this into Pelor (Pelor keeps its own
`Rc`-based cycle collector for now) or building a multi-language runtime. The bar
to merge runtimes is "a second managed language exists"; this foundation is ready
for that day.
