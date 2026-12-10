//! Family managed-object ABI + pluggable GC — the shared foundation a future
//! multi-language managed runtime would build on (docs/runtime-reuse.md).
//!
//! Why this exists: a future Go-like / Kotlin-like / Dart-like language could
//! share ONE object model and swap GC *strategies* (JVM-style) — but only if two
//! things are fixed and shared:
//!   1. an **object header / layout** every managed language agrees on, and
//!   2. a **trace protocol**: given an object, enumerate its child references.
//! Once those are shared, the GC algorithm is a *pluggable policy* (refcount,
//! tracing mark-sweep, generational, …), exactly as HotSpot swaps Serial/G1/ZGC
//! over one object model.
//!
//! Hard rule (charter §1): a process has **one active collector** over a heap.
//! "Different GC per language" can only mean *different deployment choice* or
//! *different policy over the same object model* — never two collectors managing
//! the same shared objects concurrently. Moving collectors additionally require
//! cross-language references to go through handles (not raw pointers).
//!
//! This module is a *specification-as-code*: the `Trace` protocol and the `Gc`
//! policy trait. Languages that opt into the shared runtime implement `Trace` for
//! their object types and pick a `Gc`. Languages outside it (e.g. Flint, manual
//! memory) never use this.

use alloc::vec::Vec;

/// Every managed object exposes its header via this. The header carries a
/// collector-defined word (refcount, mark bit, forwarding pointer, …) — its
/// meaning is the active `Gc`'s business, only its *presence* is shared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ObjHeader {
    /// Collector-private word (refcount / mark / forward). Opaque to languages.
    pub gc_word: u64,
    /// A stable type tag for tracing + reflective boundaries.
    pub type_tag: u32,
    /// Flag bits: ATOMIC / PINNED / FINALIZED reserved; low bit = MARKED.
    pub flags: u32,
}

impl ObjHeader {
    pub const MARKED: u32 = 1;
    pub fn is_marked(&self) -> bool { self.flags & Self::MARKED != 0 }
    pub fn set_marked(&mut self, b: bool) { if b { self.flags |= Self::MARKED } else { self.flags &= !Self::MARKED } }
}

/// The **trace protocol**: a managed object enumerates its child references so a
/// (tracing) collector can walk the graph. Refcount collectors don't need it, but
/// a *shared* object model must provide it so tracing policies are possible.
pub trait Trace {
    /// Visit each child reference. The collector decides what to do with them
    /// (mark, increment, evacuate, …) via the `Visitor`.
    fn trace(&self, v: &mut dyn Visitor);
}

/// What a collector does with a discovered child reference.
pub trait Visitor {
    /// Called once per child reference edge `obj -> child`.
    fn edge(&mut self, child: &dyn Trace, header_of_child: ObjHeader);
}

/// A pluggable GC policy over a shared object model. Exactly ONE is active per
/// heap at a time. Implement this for refcount+cycle, tracing mark-sweep,
/// generational, … — they become interchangeable deployments.
pub trait Gc {
    /// Allocate an object of `size` bytes with `tag`. Returns an opaque handle.
    fn alloc(&mut self, size: usize, tag: u32) -> usize;
    /// A safepoint: run a collection cycle if the policy wants to (threshold,
    /// generation, time). The caller passes the GC roots (stacks + statics).
    fn safepoint(&mut self, roots: &[&dyn Trace]);
    /// Force a full collection over the given roots.
    fn collect(&mut self, roots: &[&dyn Trace]);
    /// Human name + a note on whether this policy MOVES objects (moving policies
    /// require handle-based cross-language refs, not raw pointers).
    fn name(&self) -> &'static str;
    fn moving(&self) -> bool;
}

/// The family's policy catalog (as an enum of strategies the runtime can select).
/// A deployment picks one; languages don't each bring their own incompatible GC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcPolicy {
    /// Swift-style ARC: refcount + cycle collector (Opal uses this today).
    RefcountCycle,
    /// JVM-style tracing mark-sweep (non-moving).
    MarkSweep,
    /// Generational tracing (Dart/JVM-like), typically moving.
    Generational,
}

impl GcPolicy {
    pub fn moving(self) -> bool {
        matches!(self, GcPolicy::Generational)
    }
    pub fn name(self) -> &'static str {
        match self {
            GcPolicy::RefcountCycle => "refcount+cycle",
            GcPolicy::MarkSweep => "mark-sweep",
            GcPolicy::Generational => "generational",
        }
    }
}

/// Compatibility gate for two languages wanting NATIVE (non-marshalled) interop:
/// they must agree on the object model and the one active GC policy, and if the
/// policy moves objects, references must be handle-based.
pub fn can_native_interop(a: GcPolicy, b: GcPolicy, handle_based_refs: bool) -> bool {
    if a != b {
        return false; // two collectors cannot manage the same shared heap
    }
    if a.moving() && !handle_based_refs {
        return false; // moving GC + raw cross-language pointer = dangling
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_policy_nonmoving_allows_native_interop() {
        assert!(can_native_interop(GcPolicy::MarkSweep, GcPolicy::MarkSweep, false));
    }

    #[test]
    fn different_policies_cannot_share_a_heap() {
        assert!(!can_native_interop(GcPolicy::RefcountCycle, GcPolicy::MarkSweep, false));
        assert!(!can_native_interop(GcPolicy::Generational, GcPolicy::MarkSweep, true));
    }

    #[test]
    fn moving_policy_requires_handle_refs() {
        assert!(!can_native_interop(GcPolicy::Generational, GcPolicy::Generational, false));
        assert!(can_native_interop(GcPolicy::Generational, GcPolicy::Generational, true));
    }
}
