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
