# easy language — memory-safety model candidates

Decision context: a Rust-like systems language that (a) writes easyos servers and
drivers, (b) is *self-hosting* — its compiler builds `no_std` and runs on easyos.
The single hardest axis is **how memory safety is guaranteed**. Options:

## Candidates

| Model | Mechanism | Self-host difficulty | Systems fit | Precedent |
|---|---|---|---|---|
| Borrow checking | lifetimes + alias analysis | **very high** | high | Rust |
| **Mutable value semantics** | values move/copy; borrows only in params/locals, never stored/escaped → no alias analysis | **low** | high | Hylo/Val, Swift |
| **Reference capabilities** | type-level caps (iso/val/ref/tag/box) prove data-race freedom | medium | high (concurrent servers) | Pony |
| Linear/unique types | each value used exactly once; ownership transferred | medium | high | Austral |
| Region inference | objects grouped into regions, freed wholesale | med-high | med-high | MLKit, Cyclone |
| Reference counting | runtime counts, free at zero | low (+runtime) | medium (nondeterministic) | Swift, ObjC |
| Capability sandbox only | OS isolation + bounds checks, language unconstrained | lowest | high (fits easyos) | WASM |

## Recommendation

**Primary: mutable value semantics + capability-kernel backstop.**
- Values are moved by default; `clone` explicit.
- Borrows (`&`/`&mut`) allowed only for parameters and locals — **never stored in
  a struct or returned to outlive the call**. This eliminates alias analysis and
  lifetime annotations entirely, which is the bulk of a borrow checker's
  complexity, making self-hosting tractable.
- `unsafe` / `with capability { }` blocks cover MMIO and raw capability ops; the
  easyos capability kernel enforces isolation there.

**Secondary (if concurrent data-race safety is a priority): Pony-style reference
capabilities** — type-annotated aliasing (`iso`/`val`/`ref`/`tag`) gives
data-race freedom at compile time, well suited to multi-core servers.

**Rejected:** full borrow checking (self-host killer); GC (conflicts with
no_std/realtime/drivers); ARC (runtime + nondeterministic release).

## Why the easyos angle matters

Because easyos is a **capability microkernel** with per-server address-space
isolation, much of "safety" is enforced *below* the language (capabilities +
isolation). The language therefore does not need to carry the full weight Rust
does — it can combine a lightweight in-language model (value semantics) with the
kernel's capability guarantees. This is a genuine design advantage, not a
compromise.

## Status
Awaiting the owner's decision on the memory model before replacing the
placeholder frontend in `src/frontend.rs`. Backend (cranelift no_std) and ELF
writer are language-independent and already verified.
