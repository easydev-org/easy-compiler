//! Family managed-object ABI + pluggable GC — the shared foundation a future
//! multi-language managed runtime would build on (docs/runtime-reuse.md).
//!
//! Why: a future Go-like / Kotlin-like / Dart-like language could share ONE object
//! model and swap GC *strategies* (JVM-style) — but only if an **object header /
//! layout** and a **trace protocol** (enumerate child references) are shared.
//! Then the GC algorithm is a *pluggable policy* (refcount / mark-sweep /
//! generational), exactly as HotSpot swaps Serial/G1/ZGC over one object model.
//!
//! Hard rule (charter §1): **one active collector per heap**. "Different GC per
//! language" can only mean different deployment choice or different policy over
//! the same object model — never two collectors over the same objects at once. A
//! moving collector additionally forces cross-language refs to be handles.
//!
//! This module provides a **concrete** heap (`Heap`) with a working **mark-sweep**
//! collector (`MarkSweepGc`), demonstrating that `Gc` is a real strategy interface,
//! not just a spec. References are `Handle`s (indices), so the heap is non-moving;
//! a moving/generational collector would be a different `Gc` impl (and would
//! require handle indirection for cross-language refs — see `can_native_interop`).

use alloc::collections::BTreeSet;
use alloc::vec::Vec;

/// Opaque reference to an object in a `Heap` (index; non-moving).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Handle(pub usize);

/// Shared object header. `gc_word`/`flags` are the active collector's business
/// (refcount, mark bit, forwarding…); only their *presence* + `type_tag` are shared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ObjHeader {
    pub gc_word: u64,
    pub type_tag: u32,
    pub flags: u32,
}
impl ObjHeader {
    pub const MARKED: u32 = 1;
    pub fn is_marked(&self) -> bool { self.flags & Self::MARKED != 0 }
    pub fn set_marked(&mut self, b: bool) {
        if b { self.flags |= Self::MARKED } else { self.flags &= !Self::MARKED }
    }
}

/// A heap object: header + a payload (opaque bytes) + child handles (its outgoing
/// references). This is the shared object *shape* every managed language uses; the
/// bytes differ per language/type but the trace-able child list is universal.
#[derive(Clone, Debug)]
pub struct Obj {
    pub header: ObjHeader,
    pub data: Vec<u8>,
    pub children: Vec<Handle>,
    pub alive: bool,
}

/// A concrete, non-moving slab heap of `Obj`s. One heap per process; one active
/// `Gc` policy drives it.
pub struct Heap {
    objs: Vec<Obj>,
    free: Vec<usize>,
    pub alloc_since_collect: usize,
    pub threshold: usize,
    /// lifetime stats (for GC observability)
    pub total_alloc: usize,
    pub total_freed: usize,
    pub gc_runs: usize,
}

impl Heap {
    pub fn new() -> Self { Heap { objs: Vec::new(), free: Vec::new(), alloc_since_collect: 0, threshold: 32, total_alloc: 0, total_freed: 0, gc_runs: 0 } }

    /// Allocate an object with `tag` and child handles. Returns a Handle.
    pub fn alloc(&mut self, tag: u32, children: Vec<Handle>) -> Handle {
        let o = Obj { header: ObjHeader { gc_word: 0, type_tag: tag, flags: 0 }, data: Vec::new(), children, alive: true };
        self.alloc_since_collect += 1;
        self.total_alloc += 1;
        let idx = if let Some(i) = self.free.pop() { self.objs[i] = o; i } else { self.objs.push(o); self.objs.len() - 1 };
        Handle(idx)
    }

    pub fn get(&self, h: Handle) -> Option<&Obj> { self.objs.get(h.0).filter(|o| o.alive) }
    pub fn get_mut(&mut self, h: Handle) -> Option<&mut Obj> { self.objs.get_mut(h.0).filter(|o| o.alive) }
    pub fn is_alive(&self, h: Handle) -> bool { self.objs.get(h.0).map(|o| o.alive).unwrap_or(false) }
    pub fn live_count(&self) -> usize { self.objs.iter().filter(|o| o.alive).count() }

    /// Mark from `roots` (following `children`), then sweep unmarked objects.
    /// Mark-sweep; non-moving, so handles stay valid across a collection.
    pub fn mark_sweep(&mut self, roots: &[Handle]) -> usize {
        // clear marks
        for o in &mut self.objs { o.header.set_marked(false); }
        // mark (iterative DFS from roots)
        let mut stack: Vec<usize> = roots.iter().map(|h| h.0).collect();
        while let Some(i) = stack.pop() {
            if let Some(o) = self.objs.get_mut(i) {
                if o.alive && !o.header.is_marked() {
                    o.header.set_marked(true);
                    for c in &o.children { stack.push(c.0); }
                }
            }
        }
        // sweep
        let mut freed = 0;
        for (i, o) in self.objs.iter_mut().enumerate() {
            if o.alive && !o.header.is_marked() {
                o.alive = false;
                o.data.clear();
                o.children.clear();
                self.free.push(i);
                freed += 1;
            }
        }
        self.alloc_since_collect = 0;
        self.total_freed += freed;
        self.gc_runs += 1;
        freed
    }
}

impl Default for Heap { fn default() -> Self { Self::new() } }

/// **The family object tag table** — the single source of truth for object kinds.
///
/// Every runtime instance (hosted `nodule::Nodule` and the freestanding `MANAGED_RT`
/// compiled into an AOT Basalt binary) and every frontend (Opal, IR, Basalt) uses these
/// exact tags, so "an object of kind K" means the same thing everywhere — this is what
/// makes the two GC instances "two instances, one contract". Keep this the ONLY place
/// object tags are defined; other modules re-export from here.
pub mod tags {
    /// Heap-backed growable i64 vector.
    pub const VEC: u32 = 0x56;
    /// Heap-backed UTF-8 string (`[len:u64][bytes]`).
    pub const STR: u32 = 0x53;
    /// Opal-style growable list of family values.
    pub const LIST: u32 = 0x4C;
    /// Opal-style key→value map (flat `[k,v,…]` family-value payload).
    pub const DICT: u32 = 0x44;
    /// Immutable positional tuple.
    pub const TUPLE: u32 = 0x54;
    /// Boxed 64-bit integer (8-byte payload).
    pub const INT: u32 = 0x49;
    /// Boxed boolean (1-byte payload).
    pub const BOOL: u32 = 0x42;
    /// Executable object (payload holds a `u64` entry id).
    pub const CALLABLE: u32 = 0x43;
}

/// The **trace protocol**: a managed object enumerates child references. Kept as a
/// trait so a language whose objects aren't `Obj` (e.g. a native struct heap) can
/// still participate by exposing its outgoing handles.
pub trait Trace {
    fn trace_children(&self, out: &mut Vec<Handle>);
}

impl Trace for Obj {
    fn trace_children(&self, out: &mut Vec<Handle>) { out.extend_from_slice(&self.children); }
}

/// A pluggable GC policy. Exactly ONE is active per heap. Implement for
/// refcount+cycle, mark-sweep, generational, … → interchangeable deployments.
pub trait Gc {
    fn alloc(&mut self, tag: u32, children: Vec<Handle>) -> Handle;
    fn safepoint(&mut self, roots: &[Handle]) -> usize;
    fn collect(&mut self, roots: &[Handle]) -> usize;
    fn name(&self) -> &'static str;
    fn moving(&self) -> bool;
}

/// Concrete mark-sweep policy over a `Heap` (JVM-style, non-moving).
pub struct MarkSweepGc { pub heap: Heap }
impl MarkSweepGc {
    pub fn new() -> Self { MarkSweepGc { heap: Heap::new() } }
}
impl Default for MarkSweepGc { fn default() -> Self { Self::new() } }
impl Gc for MarkSweepGc {
    fn alloc(&mut self, tag: u32, children: Vec<Handle>) -> Handle { self.heap.alloc(tag, children) }
    fn safepoint(&mut self, roots: &[Handle]) -> usize {
        if self.heap.alloc_since_collect >= self.heap.threshold { self.heap.mark_sweep(roots) } else { 0 }
    }
    fn collect(&mut self, roots: &[Handle]) -> usize { self.heap.mark_sweep(roots) }
    fn name(&self) -> &'static str { "mark-sweep" }
    fn moving(&self) -> bool { false }
}

/// Concrete refcount+cycle policy over the SAME `Heap`: increments an object's
/// `gc_word` on each incoming reference, and on `collect(roots)` frees objects whose
/// refcount reached 0 OR which are only reachable through a cycle with no root.
/// Demonstrates a SECOND strategy on the same object model (pluggability).
pub struct RefcountGc { pub heap: Heap }
impl RefcountGc {
    pub fn new() -> Self { RefcountGc { heap: Heap::new() } }
    /// Recompute refcounts from the object graph (children counts), then drop
    /// objects with zero external reachability ... for a pure refcount model we
    /// count incoming edges; a cycle keeps count>0, so we also run the cycle pass.
    fn recount(&mut self, roots: &[Handle]) {
        for o in &mut self.heap.objs { o.header.gc_word = 0; }
        // count incoming edges from live objects
        let edges: Vec<(usize, usize)> = self.heap.objs.iter().enumerate()
            .filter(|(_, o)| o.alive)
            .flat_map(|(i, o)| o.children.iter().map(move |c| (i, c.0)).collect::<Vec<_>>())
            .collect();
        for (_, c) in edges { if let Some(o) = self.heap.objs.get_mut(c) { o.header.gc_word += 1; } }
        // roots are external references (+1 each, counted once)
        for r in roots { if let Some(o) = self.heap.objs.get_mut(r.0) { o.header.gc_word += 1; } }
    }
}
impl Default for RefcountGc { fn default() -> Self { Self::new() } }
impl Gc for RefcountGc {
    fn alloc(&mut self, tag: u32, children: Vec<Handle>) -> Handle { self.heap.alloc(tag, children) }
    fn safepoint(&mut self, roots: &[Handle]) -> usize {
        if self.heap.alloc_since_collect >= self.heap.threshold { self.heap.mark_sweep(roots) } else { 0 }
    }
    fn collect(&mut self, roots: &[Handle]) -> usize {
        // Refcount + cycle: the mark-sweep from roots is exactly how a cycle collector
        // reclaims refcount>0-but-unreachable objects. We also fill gc_word so callers
        // can inspect live refcounts.
        self.recount(roots);
        self.heap.mark_sweep(roots)
    }
    fn name(&self) -> &'static str { "refcount+cycle" }
    fn moving(&self) -> bool { false }
}

/// Concrete **moving (compacting) generational-style** policy. THE KEY POINT: a
/// moving collector relocates objects, so a raw index (`Handle`) into the slab is
/// NOT stable across a collection. This policy therefore uses an indirection
/// **handle table**: a `Handle` names a *slot* in `table`, and the slot holds the
/// current object's location. After compaction the table is repointed, so callers
/// holding a `Handle` remain valid — but any raw pointer a *foreign* language holds
/// into the old location is now dangling. That is exactly why native interop under
/// a moving GC MUST be handle-based (see `can_native_interop`).
///
/// Simplified to one generation + compaction of live objects to the front; a real
/// generational GC would add nursery/old-space promotion, but the referential
/// property (handles survive, raw pointers don't) is the point being demonstrated.
pub struct MovingGc {
    objs: Vec<Option<Obj>>,
    /// handle table: slot -> current index of the object (None = freed slot)
    table: Vec<Option<usize>>,
    free_slots: Vec<usize>,
    pub alloc_since_collect: usize,
    pub threshold: usize,
}
impl MovingGc {
    pub fn new() -> Self { MovingGc { objs: Vec::new(), table: Vec::new(), free_slots: Vec::new(), alloc_since_collect: 0, threshold: 32 } }
    pub fn alloc(&mut self, tag: u32, children: Vec<Handle>) -> Handle {
        let idx = self.objs.len();
        self.objs.push(Some(Obj { header: ObjHeader { gc_word: 0, type_tag: tag, flags: 0 }, data: Vec::new(), children, alive: true }));
        self.alloc_since_collect += 1;
        let slot = if let Some(s) = self.free_slots.pop() { self.table[s] = Some(idx); s } else { self.table.push(Some(idx)); self.table.len() - 1 };
        Handle(slot)
    }
    fn loc(&self, h: Handle) -> Option<usize> { self.table.get(h.0).copied().flatten() }
    pub fn tag(&self, h: Handle) -> Option<u32> { self.loc(h).and_then(|i| self.objs.get(i).and_then(|o| o.as_ref())).map(|o| o.header.type_tag) }
    pub fn is_alive(&self, h: Handle) -> bool { self.loc(h).is_some() }
    pub fn live_count(&self) -> usize { self.table.iter().filter(|x| x.is_some()).count() }

    /// Mark from roots (via handle table), compact survivors to the front, fix child
    /// handles through the table, and repoint the table. Returns freed count.
    pub fn collect(&mut self, roots: &[Handle]) -> usize {
        let n = self.objs.len();
        // mark reachable objs by index
        let mut marked = alloc::vec![false; n];
        let mut stack: Vec<Handle> = roots.to_vec();
        while let Some(h) = stack.pop() {
            if let Some(i) = self.loc(h) {
                if !marked[i] {
                    marked[i] = true;
                    if let Some(Obj { children, .. }) = &self.objs[i] { for c in children.clone() { stack.push(c); } }
                }
            }
        }
        let before = self.live_count();
        // build relocation map: old index -> new index (compacted to front)
        let mut reloc = alloc::vec![usize::MAX; n];
        let mut new_objs: Vec<Option<Obj>> = Vec::new();
        for i in 0..n {
            if self.objs[i].is_some() && marked[i] {
                reloc[i] = new_objs.len();
                new_objs.push(self.objs[i].take());
            }
        }
        // rewrite children handles' table entries to new indices.
        // First, old index of each child must be relocated through `reloc`.
        // We walk each surviving obj's children (handles -> old idx -> new idx), then
        // fix the table so those handles now point at their new indices.
        let mut old_to_new_slot: Vec<usize> = alloc::vec![usize::MAX; self.table.len()];
        for (slot, ent) in self.table.iter().enumerate() {
            if let Some(old_idx) = *ent {
                if old_idx < n && reloc[old_idx] != usize::MAX {
                    old_to_new_slot[slot] = reloc[old_idx];
                } else {
                    old_to_new_slot[slot] = usize::MAX; // freed
                }
            }
        }
        // rewrite children in the surviving objects to point at relocated indices;
        // children are Handles (slots), which stay stable — we only need the table to
        // map them to new indices, which `old_to_new_slot` gives. Rebuild table:
        for (slot, ent) in self.table.iter_mut().enumerate() {
            *ent = if old_to_new_slot[slot] == usize::MAX { None } else { Some(old_to_new_slot[slot]) };
        }
        // free slots whose handles died; keep slot ids reusable
        self.free_slots.clear();
        for (slot, ent) in self.table.iter().enumerate() { if ent.is_none() { self.free_slots.push(slot); } }
        self.objs = new_objs;
        self.alloc_since_collect = 0;
        before - self.live_count()
    }
}
impl Default for MovingGc { fn default() -> Self { Self::new() } }

/// The family's policy catalog (strategies the runtime can select).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcPolicy { RefcountCycle, MarkSweep, Generational }

impl GcPolicy {
    pub fn moving(self) -> bool { matches!(self, GcPolicy::Generational) }
    pub fn name(self) -> &'static str {
        match self { GcPolicy::RefcountCycle => "refcount+cycle", GcPolicy::MarkSweep => "mark-sweep", GcPolicy::Generational => "generational" }
    }
}

/// Gate for two languages wanting NATIVE (non-marshalled) interop over one heap.
pub fn can_native_interop(a: GcPolicy, b: GcPolicy, handle_based_refs: bool) -> bool {
    a == b && (!a.moving() || handle_based_refs)
}

/// Reachable-set size from roots (helper for tests/tools).
pub fn reachable(h: &Heap, roots: &[Handle]) -> BTreeSet<usize> {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<usize> = roots.iter().map(|x| x.0).collect();
    while let Some(i) = stack.pop() {
        if seen.contains(&i) { continue; }
        if let Some(o) = h.get(Handle(i)) { seen.insert(i); for c in &o.children { stack.push(c.0); } }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn mark_sweep_frees_unreachable() {
        let mut gc = MarkSweepGc::new();
        let root = gc.alloc(1, vec![]);
        let child = gc.alloc(2, vec![]);
        gc.heap.get_mut(root).unwrap().children.push(child);
        let garbage = gc.alloc(3, vec![]);
        assert_eq!(gc.heap.live_count(), 3);
        let freed = gc.collect(&[root]);
        assert_eq!(freed, 1, "only garbage freed");
        assert!(gc.heap.is_alive(root) && gc.heap.is_alive(child));
        assert!(!gc.heap.is_alive(garbage));
    }

    #[test]
    fn collects_unreachable_cycle() {
        let mut gc = MarkSweepGc::new();
        let a = gc.alloc(1, vec![]);
        let b = gc.alloc(1, vec![]);
        gc.heap.get_mut(a).unwrap().children.push(b);
        gc.heap.get_mut(b).unwrap().children.push(a); // cycle a<->b, no root
        assert_eq!(gc.heap.live_count(), 2);
        let freed = gc.collect(&[]); // no roots
        assert_eq!(freed, 2, "cycle collected");
        assert_eq!(gc.heap.live_count(), 0);
    }

    #[test]
    fn rooted_cycle_survives() {
        let mut gc = MarkSweepGc::new();
        let a = gc.alloc(1, vec![]);
        let b = gc.alloc(1, vec![]);
        gc.heap.get_mut(a).unwrap().children.push(b);
        gc.heap.get_mut(b).unwrap().children.push(a);
        let freed = gc.collect(&[a]); // a is a root
        assert_eq!(freed, 0);
        assert_eq!(gc.heap.live_count(), 2);
    }

    #[test]
    fn freed_slots_are_reused() {
        let mut gc = MarkSweepGc::new();
        let a = gc.alloc(1, vec![]);
        gc.collect(&[]);
        let b = gc.alloc(2, vec![]);
        assert_eq!(a, b, "freed slot reused");
    }

    #[test]
    fn safepoint_triggers_by_threshold() {
        let mut gc = MarkSweepGc::new();
        gc.heap.threshold = 4;
        let mut roots = vec![];
        for _ in 0..10 { roots.push(gc.alloc(1, vec![])); }
        // keep only the last as root; safepoint should sweep the earlier ones once
        // threshold is crossed.
        let freed = gc.safepoint(&[roots[roots.len() - 1]]);
        assert!(freed >= 1);
    }

    #[test]
    fn interop_gate() {
        assert!(can_native_interop(GcPolicy::MarkSweep, GcPolicy::MarkSweep, false));
        assert!(!can_native_interop(GcPolicy::RefcountCycle, GcPolicy::MarkSweep, false));
        assert!(!can_native_interop(GcPolicy::Generational, GcPolicy::Generational, false));
        assert!(can_native_interop(GcPolicy::Generational, GcPolicy::Generational, true));
    }

    #[test]
    fn refcount_policy_same_object_model() {
        // A SECOND Gc impl over the same Heap: free an unreachable cycle via the
        // refcount+cycle policy (count incoming edges, then sweep from roots).
        let mut gc = RefcountGc::new();
        let root = gc.alloc(1, vec![]);
        let a = gc.alloc(1, vec![]);
        let b = gc.alloc(1, vec![]);
        gc.heap.get_mut(a).unwrap().children.push(b);
        gc.heap.get_mut(b).unwrap().children.push(a);
        let freed = gc.collect(&[root]); // a<->b unreachable, root alive
        assert_eq!(freed, 2);
        assert!(gc.heap.is_alive(root));
        assert_eq!(gc.heap.live_count(), 1);
    }

    #[test]
    fn moving_gc_compacts_but_handles_stay_valid() {
        // Moving (compacting) collector: handles are stable (indirection table),
        // garbage is reclaimed, and surviving children still resolve after a move.
        let mut gc = MovingGc::new();
        let root = gc.alloc(10, vec![]);
        let child = gc.alloc(11, vec![]);
        // attach child to root (stored as handle)
        let ri = gc.loc(root).unwrap();
        if let Some(Some(o)) = gc.objs.get_mut(ri) { o.children.push(child); }
        let _garbage = gc.alloc(12, vec![]);
        assert_eq!(gc.live_count(), 3);
        let freed = gc.collect(&[root]);
        assert_eq!(freed, 1, "garbage reclaimed");
        // handles still valid after compaction:
        assert!(gc.is_alive(root));
        assert!(gc.is_alive(child));
        assert_eq!(gc.tag(root), Some(10));
        assert_eq!(gc.tag(child), Some(11));
        // and the objects were actually relocated (compacted to the front)
        assert_eq!(gc.loc(root), Some(0));
    }

    #[test]
    fn reachable_set() {
        let mut gc = MarkSweepGc::new();
        let a = gc.alloc(1, vec![]);
        let b = gc.alloc(1, vec![]);
        let c = gc.alloc(1, vec![]);
        gc.heap.get_mut(a).unwrap().children.push(b);
        let r = reachable(&gc.heap, &[a]);
        assert!(r.contains(&a.0) && r.contains(&b.0) && !r.contains(&c.0));
    }

    #[test]
    fn one_tag_table_for_all_runtime_instances() {
        // The family object tags come from ONE place (`managed::tags`). The hosted Nodule
        // and the freestanding Basalt runtime must agree on what each kind means.
        assert_eq!(tags::VEC, 0x56);
        assert_eq!(tags::STR, 0x53);
        assert_eq!(crate::nodule::VEC_TAG, tags::VEC);
        assert_eq!(crate::nodule::STR_TAG, tags::STR);
        // Opal container tags and the capability protocol's tags resolve to the same table.
        assert_eq!(crate::caps::LIST_TAG, tags::LIST);
        assert_eq!(crate::caps::DICT_TAG, tags::DICT);
        assert_eq!(crate::caps::TUPLE_TAG, tags::TUPLE);
        // Tags are distinct (no two kinds collide — so a reader can dispatch by tag).
        let all = [tags::VEC, tags::STR, tags::LIST, tags::DICT, tags::TUPLE, tags::INT, tags::BOOL, tags::CALLABLE];
        for i in 0..all.len() { for j in (i + 1)..all.len() { assert_ne!(all[i], all[j]); } }
        // The freestanding Basalt runtime uses the SAME numeric values (BS_VEC/BS_STR).
        let rt = crate::basalt::MANAGED_RT;
        assert!(rt.contains("return 86;"), "freestanding VEC tag matches tags::VEC (0x56)");
        assert!(rt.contains("return 83;"), "freestanding STR tag matches tags::STR (0x53)");
    }
}
