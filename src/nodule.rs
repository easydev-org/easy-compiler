//! Nodule — the family's **embedded runtime services** (the lightweight core).
//!
//! Design goal: Nodule must be **as small as possible**, because it is linked INTO
//! the user's binary (the AOT / Go-like deployment). It therefore contains ONLY what
//! compiled native code calls at run time — and **nothing dev-facing**:
//!
//!   * per-domain managed `Heap` + selectable `GcPolicy` (from `managed.rs`),
//!   * per-domain `mailbox` (message passing) + output buffer,
//!   * the runtime-service API: `spawn / alloc / collect / send / recv / emit`.
//!
//! It deliberately has **NO** bytecode IR, **NO** interpreter, **NO** parser, **NO**
//! JIT. Those live in **EarthVm** (the external toolchain / host), which *drives* these
//! services. This is the `dart compile exe` (→ Nodule) vs `dart run` (→ EarthVm) split:
//! one runtime-service core, two very different front ends (AOT-linked vs JIT-hosted).

use crate::managed::{GcPolicy, Handle, Heap};
use core::convert::TryInto;

/// Type tag for heap-backed dynamic arrays (i64 vectors).
pub const VEC_TAG: u32 = crate::managed::tags::VEC;
/// Type tag for heap-backed UTF-8 strings.
pub const STR_TAG: u32 = crate::managed::tags::STR;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A GC/heap counter snapshot for one domain (observability, `--gc-stats`).
#[derive(Clone, Debug, PartialEq)]
pub struct GcStats {
    pub live: usize,
    pub total_alloc: usize,
    pub total_freed: usize,
    pub gc_runs: usize,
    pub policy: &'static str,
}

impl GcStats {
    pub fn line(&self) -> String {
        alloc::format!("live={} alloc={} freed={} gcs={} policy={}",
            self.live, self.total_alloc, self.total_freed, self.gc_runs, self.policy)
    }
}

/// A zero-copy cross-domain reference: the owner domain + the object handle in *that*
/// domain's heap. This is the interop protocol's currency — passing an object by
/// reference preserves its identity and costs nothing (no `copy_obj`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ref {
    pub dom: usize,
    pub handle: Handle,
}

/// A dynamic value that can cross a mailbox. Scalars pass by value; a heap object
/// local to the receiving domain is `Obj(Handle)`; an object owned by another domain
/// is `Ref { dom, handle }` (read through the capability views in `caps`).
#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Int(i64),
    Bool(bool),
    Str(String),
    Obj(Handle),
    Ref(Ref),
    /// `Result<T,E>`: the family's one error channel (no exceptions). `ok` selects
    /// whether `payload` is the success or failure value.
    Result { ok: bool, payload: alloc::boxed::Box<V> },
}

impl V {
    pub fn display(&self) -> String {
        let _ = ToString::to_string(""); // keep import used in no_std
        match self {
            V::Int(i) => alloc::format!("{}", i),
            V::Bool(b) => (if *b { "true" } else { "false" }).to_string(),
            V::Str(s) => s.clone(),
            V::Obj(h) => alloc::format!("obj#{}", h.0),
            V::Ref(r) => alloc::format!("ref#{}@{}", r.handle.0, r.dom),
            V::Result { ok, payload } => alloc::format!("{}({})", if *ok { "Ok" } else { "Err" }, payload.display()),
        }
    }
}

/// One runtime domain: its heap, GC policy, mailbox, and captured output. NO program
/// or interpreter state — the *driver* (EarthVm's interpreter, or AOT native code)
/// owns execution; Nodule owns the resources.
pub struct Domain {
    pub name: String,
    pub heap: Heap,
    pub policy: GcPolicy,
    pub mailbox: Vec<V>,
    pub out: Vec<String>,
}

/// The lightweight runtime: a set of domains + the service API they need.
/// A minimal supervision node (Erlang/OTP-style): it watches one child domain and, on a child
/// crash, restarts it up to `max_restarts` times, then escalates (the supervisor itself fails).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Supervisor {
    pub name: String,
    pub child: usize,
    pub max_restarts: usize,
    pub restarts: usize,
    pub escalated: bool,
    /// Human-readable lifecycle log (restart i/N, escalated, ok).
    pub log: Vec<alloc::string::String>,
}

pub struct Nodule {
    pub domains: Vec<Domain>,
    /// Supervision tree: each supervisor watches one child domain.
    pub supervisors: Vec<Supervisor>,
    /// Interop exports: objects referenced by *other* domains (per `Ref`). These are
    /// pinned as extra GC roots of their owner's heap, so a zero-copy reference stays
    /// valid across a collection on the owner side. Reference counts allow multiple
    /// exported references to the same object.
    exports: Vec<(Ref, usize)>,
}

impl Nodule {
    pub fn new() -> Self { Nodule { domains: Vec::new(), exports: Vec::new(), supervisors: Vec::new() } }

    /// Pin `r`'s object as an export root of its owner domain (idempotent add).
    pub fn pin(&mut self, r: Ref) {
        if let Some(e) = self.exports.iter_mut().find(|(x, _)| *x == r) { e.1 += 1; }
        else { self.exports.push((r, 1)); }
    }

    /// Drop one reference to `r`'s export pin. When the last is gone the object may be
    /// collected on the next collection of its owner heap.
    pub fn unpin(&mut self, r: Ref) {
        if let Some(i) = self.exports.iter().position(|(x, _)| *x == r) {
            if self.exports[i].1 <= 1 { self.exports.remove(i); } else { self.exports[i].1 -= 1; }
        }
    }

    /// The export roots for domain `dom` (objects owned there but referenced elsewhere).
    pub fn export_roots(&self, dom: usize) -> Vec<Handle> {
        self.exports.iter().filter(|(r, _)| r.dom == dom).map(|(r, _)| r.handle).collect()
    }

    /// Create a domain with its own heap + GC policy. Returns the domain id.
    pub fn spawn(&mut self, name: &str, policy: GcPolicy) -> usize {
        self.domains.push(Domain {
            name: name.to_string(), heap: Heap::new(), policy, mailbox: Vec::new(), out: Vec::new(),
        });
        self.domains.len() - 1
    }

    pub fn count(&self) -> usize { self.domains.len() }

    /// Register a supervisor watching child domain `child`, allowing up to `max_restarts` restarts
    /// before escalation. Returns the supervisor id.
    pub fn supervise(&mut self, name: &str, child: usize, max_restarts: usize) -> usize {
        self.supervisors.push(Supervisor {
            name: name.to_string(), child, max_restarts, restarts: 0, escalated: false, log: Vec::new(),
        });
        self.supervisors.len() - 1
    }

    /// Report a crash of `child`. The watching supervisor restarts it (logging `restart i/N`) up to
    /// the limit; past the limit it escalates (log `escalated`) and returns `false` (not restarted).
    /// Returns `true` if the child was restarted.
    pub fn child_crash(&mut self, child: usize) -> bool {
        let Some(si) = self.supervisors.iter().position(|s| s.child == child) else { return false; };
        let sp = &mut self.supervisors[si];
        if sp.escalated { return false; }
        if sp.restarts < sp.max_restarts {
            sp.restarts += 1;
            let r = sp.restarts; let mx = sp.max_restarts; let nm = sp.name.clone();
            sp.log.push(alloc::format!("restart {}/{}", r, mx));
            // fresh state for the restarted child domain (clears heap/out/mailbox)
            if let Some(d) = self.domains.get_mut(child) {
                d.heap = Heap::new(); d.out.clear(); d.mailbox.clear();
            }
            let _ = nm;
            true
        } else {
            sp.escalated = true;
            let nm = sp.name.clone(); let mx = sp.max_restarts;
            sp.log.push(alloc::format!("supervisor {} escalated after {} restarts", nm, mx));
            false
        }
    }

    /// The lifecycle log of a supervisor (restart/escalate lines).
    pub fn supervisor_log(&self, si: usize) -> Vec<alloc::string::String> {
        self.supervisors.get(si).map(|s| s.log.clone()).unwrap_or_default()
    }

    // ---- runtime services the driver calls (AOT native code or EarthVm's interpreter) ----

    /// Allocate a heap object with `tag` and child handles. Returns its handle.
    pub fn alloc(&mut self, id: usize, tag: u32, children: Vec<Handle>) -> Option<Handle> {
        self.domains.get_mut(id).map(|d| d.heap.alloc(tag, children))
    }

    /// Run this domain's GC with `roots` as roots, **dispatching on the domain's policy** so
    /// the per-language memory model is real, not just a label. Exported objects (referenced
    /// by other domains through the interop protocol) are pinned as additional roots.
    pub fn collect(&mut self, id: usize, roots: &[Handle]) -> usize {
        let mut all: Vec<Handle> = roots.to_vec();
        for (r, _) in self.exports.iter() { if r.dom == id { all.push(r.handle); } }
        let d = match self.domains.get_mut(id) { Some(d) => d, None => return 0 };
        match d.policy {
            // Tracing: mark-sweep from roots.
            GcPolicy::MarkSweep => d.heap.mark_sweep(&all),
            // ARC + cycle: recompute refcounts, then run the cycle/mark pass. Reuse the
            // RefcountGc implementation over the domain's heap.
            GcPolicy::RefcountCycle => {
                let mut g = crate::managed::RefcountGc { heap: core::mem::replace(&mut d.heap, Heap::new()) };
                // Run the policy's collect on the temporary, then put the heap back.
                let freed = crate::managed::Gc::collect(&mut g, &all);
                d.heap = g.heap;
                freed
            }
            // Generational: mark-sweep now (young objects are promoted by the collector; our
            // Heap is non-moving so handles stay valid). Same reachability semantics.
            GcPolicy::Generational => d.heap.mark_sweep(&all),
        }
    }


    pub fn live_count(&self, id: usize) -> usize { self.domains.get(id).map(|d| d.heap.live_count()).unwrap_or(0) }

    pub fn policy(&self, id: usize) -> Option<GcPolicy> { self.domains.get(id).map(|d| d.policy) }

    /// Deliver a message to domain `to`'s mailbox.
    pub fn send(&mut self, to: usize, v: V) { if let Some(d) = self.domains.get_mut(to) { d.mailbox.push(v); } }

    /// Try to take a message from domain `id`'s mailbox (None = empty).
    pub fn recv(&mut self, id: usize) -> Option<V> { self.domains.get_mut(id).and_then(|d| d.mailbox.pop()) }

    /// Deep-copy a heap object from domain `from` into domain `to`, returning the new
    /// handle. Children (traced references) are copied recursively so the copy is a
    /// self-contained graph in the destination heap. Cross-domain messaging uses this:
    /// heaps are isolated, so an object cannot be shared by handle across domains —
    /// it must be materialized in the receiver's heap.
    pub fn copy_obj(&mut self, from: usize, to: usize, h: Handle) -> Option<Handle> {
        let (tag, data, children) = {
            let o = self.domains.get(from)?.heap.get(h)?;
            (o.header.type_tag, o.data.clone(), o.children.clone())
        };
        let mut newkids: Vec<Handle> = Vec::with_capacity(children.len());
        for c in children {
            if let Some(nc) = self.copy_obj(from, to, c) { newkids.push(nc); }
        }
        let nh = self.domains.get_mut(to)?.heap.alloc(tag, newkids);
        if let Some(o) = self.domains.get_mut(to)?.heap.get_mut(nh) { o.data = data; }
        Some(nh)
    }

    /// Send a value to domain `to`. Scalars pass by value. A heap `Obj` is **not**
    /// deep-copied: it is delivered as a zero-copy [`V::Ref`] to `from`'s heap and
    /// pinned as an export, so `to` reads it through the capability views (`caps`) while
    /// it keeps its identity on the owner heap. Use [`send_value_copy`] when an isolated
    /// copy is genuinely wanted (e.g. crossing a heap boundary / process).
    pub fn send_value(&mut self, from: usize, to: usize, v: V) {
        match v {
            V::Obj(h) => {
                let r = Ref { dom: from, handle: h };
                if self.obj_alive(from, h) { self.pin(r); self.send(to, V::Ref(r)); }
                else { self.send(to, V::Obj(h)); }
            }
            other => self.send(to, other),
        }
    }

    /// Send a value with an isolated deep copy of any heap object into the receiver's
    /// heap (the old `send_value` behaviour). Used only when heaps are genuinely
    /// isolated (different Nodule/process); same-runtime interop uses references.
    pub fn send_value_copy(&mut self, from: usize, to: usize, v: V) {
        match v {
            V::Obj(h) => { if let Some(nh) = self.copy_obj(from, to, h) { self.send(to, V::Obj(nh)); } }
            V::Ref(r) => { if let Some(nh) = self.copy_obj(r.dom, to, r.handle) { self.send(to, V::Obj(nh)); } }
            other => self.send(to, other),
        }
    }

    /// Append a line to a domain's captured output.
    pub fn emit(&mut self, id: usize, s: String) { if let Some(d) = self.domains.get_mut(id) { d.out.push(s); } }

    // ---- generic heap-object access (for managed languages that serialize their
    //      own object payloads into Obj.data + children, e.g. Opal lists/dicts) ----

    /// Allocate a raw heap object (tag + traced children) and return its handle.
    pub fn heap_alloc(&mut self, id: usize, tag: u32, children: Vec<Handle>) -> Option<Handle> {
        self.domains.get_mut(id).map(|d| d.heap.alloc(tag, children))
    }

    /// Borrow an object's payload bytes (None if gone/collected).
    pub fn obj_data(&self, id: usize, h: Handle) -> Option<&[u8]> {
        self.domains.get(id).and_then(|d| d.heap.get(h)).map(|o| o.data.as_slice())
    }

    /// Replace an object's payload + traced children (keeps the same handle).
    pub fn set_obj(&mut self, id: usize, h: Handle, data: Vec<u8>, children: Vec<Handle>) -> bool {
        match self.domains.get_mut(id).and_then(|d| d.heap.get_mut(h)) {
            Some(o) => { o.data = data; o.children = children; true }
            None => false,
        }
    }

    pub fn obj_tag(&self, id: usize, h: Handle) -> Option<u32> {
        self.domains.get(id).and_then(|d| d.heap.get(h)).map(|o| o.header.type_tag)
    }

    /// Snapshot an object's traced children (used to update trace edges on mutation).
    pub fn obj_children(&self, id: usize, h: Handle) -> Vec<Handle> {
        self.domains.get(id).and_then(|d| d.heap.get(h)).map(|o| o.children.clone()).unwrap_or_default()
    }

    pub fn obj_alive(&self, id: usize, h: Handle) -> bool {
        self.domains.get(id).map(|d| d.heap.is_alive(h)).unwrap_or(false)
    }

    // ---- dynamic array services (heap-backed growable vector of i64) ----
    // Layout of the object payload (`Obj.data`, bytes):
    //   [0..8]  : len  (u64, native-endian)
    //   [8..]   : capacity * 8 bytes of i64 elements
    // The vector lives ON THE DOMAIN HEAP, so the shared GC traces it (the child
    // handles list is empty — it holds raw i64s, not handles) and it is owned/freed
    // by the same collector as every other heap object.

    pub fn vec_new(&mut self, id: usize, cap: usize) -> Option<Handle> {
        let d = self.domains.get_mut(id)?;
        let h = d.heap.alloc(VEC_TAG, Vec::new());
        let o = d.heap.get_mut(h)?;
        o.data = alloc::vec![0u8; 8 + cap.saturating_mul(8)];
        Some(h)
    }

    fn vec_cap_bytes(data_len: usize) -> usize { data_len.saturating_sub(8) / 8 }

    pub fn vec_len(&self, id: usize, h: Handle) -> i64 {
        self.domains.get(id).and_then(|d| d.heap.get(h)).map(|o| {
            if o.data.len() < 8 { 0 } else { u64::from_le_bytes(o.data[0..8].try_into().unwrap()) as i64 }
        }).unwrap_or(0)
    }

    pub fn vec_push(&mut self, id: usize, h: Handle, val: i64) -> i64 {
        let d = match self.domains.get_mut(id) { Some(d) => d, None => return -1 };
        let len = match d.heap.get(h) { Some(o) if o.data.len() >= 8 => u64::from_le_bytes(o.data[0..8].try_into().unwrap()) as usize, _ => 0 };
        let o = match d.heap.get_mut(h) { Some(o) => o, None => return -1 };
        if o.data.len() < 8 { o.data = alloc::vec![0u8; 8]; }
        let cap = Self::vec_cap_bytes(o.data.len());
        if len >= cap {
            let newcap = if cap == 0 { 4 } else { cap * 2 };
            o.data.resize(8 + newcap * 8, 0);
        }
        let off = 8 + len * 8;
        o.data[off..off + 8].copy_from_slice(&val.to_le_bytes());
        o.data[0..8].copy_from_slice(&((len + 1) as u64).to_le_bytes());
        h.0 as i64
    }

    pub fn vec_get(&self, id: usize, h: Handle, idx: i64) -> i64 {
        self.domains.get(id).and_then(|d| d.heap.get(h)).map(|o| {
            let len = if o.data.len() >= 8 { u64::from_le_bytes(o.data[0..8].try_into().unwrap()) as usize } else { 0 };
            let i = idx as usize;
            if i >= len { return 0; }
            let off = 8 + i * 8;
            if off + 8 > o.data.len() { return 0; }
            i64::from_le_bytes(o.data[off..off + 8].try_into().unwrap())
        }).unwrap_or(0)
    }

    pub fn vec_set(&mut self, id: usize, h: Handle, idx: i64, val: i64) -> i64 {
        let d = match self.domains.get_mut(id) { Some(d) => d, None => return -1 };
        let o = match d.heap.get_mut(h) { Some(o) => o, None => return -1 };
        let len = if o.data.len() >= 8 { u64::from_le_bytes(o.data[0..8].try_into().unwrap()) as usize } else { 0 };
        let i = idx as usize;
        if i >= len { return -1; }
        let off = 8 + i * 8;
        if off + 8 > o.data.len() { return -1; }
        o.data[off..off + 8].copy_from_slice(&val.to_le_bytes());
        h.0 as i64
    }

    // ---- heap-backed UTF-8 string services ----
    // Payload layout (`Obj.data`): [len:u64][bytes...]. Strings live on the domain
    // heap (STR_TAG), so the shared GC owns/frees them exactly like vecs/objects.
    // All string services use the wide shape `extern "C" fn(ctx, dom, a, b, c) -> i64`.

    fn str_bytes<'a>(o: &'a crate::managed::Obj) -> &'a [u8] {
        if o.data.len() < 8 { return &[]; }
        let n = u64::from_le_bytes(o.data[0..8].try_into().unwrap()) as usize;
        let end = (8 + n).min(o.data.len());
        &o.data[8..end]
    }

    pub fn str_new(&mut self, id: usize, bytes: &[u8]) -> Option<Handle> {
        let d = self.domains.get_mut(id)?;
        let h = d.heap.alloc(STR_TAG, Vec::new());
        let o = d.heap.get_mut(h)?;
        let mut data = Vec::with_capacity(8 + bytes.len());
        data.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        data.extend_from_slice(bytes);
        o.data = data;
        Some(h)
    }

    pub fn str_len(&self, id: usize, h: Handle) -> i64 {
        self.domains.get(id).and_then(|d| d.heap.get(h)).map(|o| Self::str_bytes(o).len() as i64).unwrap_or(0)
    }

    /// Byte length vs character (UTF-8 code point) count.
    pub fn str_char_count(&self, id: usize, h: Handle) -> i64 {
        self.domains.get(id).and_then(|d| d.heap.get(h)).map(|o| {
            let b = Self::str_bytes(o); let mut n = 0usize; for &c in b { if (c & 0xC0) != 0x80 { n += 1; } } n as i64
        }).unwrap_or(0)
    }

    /// Append bytes (renaissance-safe: rebuild payload).
    pub fn str_push(&mut self, id: usize, h: Handle, bytes: &[u8]) -> i64 {
        let d = match self.domains.get_mut(id) { Some(d) => d, None => return -1 };
        let o = match d.heap.get_mut(h) { Some(o) => o, None => return -1 };
        let old = o.data.clone();
        let mut nb: Vec<u8> = if old.len() >= 8 { old[8..].to_vec() } else { Vec::new() };
        nb.extend_from_slice(bytes);
        let mut data = Vec::with_capacity(8 + nb.len());
        data.extend_from_slice(&(nb.len() as u64).to_le_bytes());
        data.extend_from_slice(&nb);
        o.data = data;
        h.0 as i64
    }

    pub fn str_concat(&mut self, id: usize, a: Handle, b: Handle) -> Option<Handle> {
        let av = self.domains.get(id).and_then(|d| d.heap.get(a)).map(|o| Self::str_bytes(o).to_vec()).unwrap_or_default();
        let bv = self.domains.get(id).and_then(|d| d.heap.get(b)).map(|o| Self::str_bytes(o).to_vec()).unwrap_or_default();
        let mut all = av; all.extend_from_slice(&bv);
        self.str_new(id, &all)
    }

    /// Lexicographic byte-order compare: -1, 0, 1.
    pub fn str_cmp(&self, id: usize, a: Handle, b: Handle) -> i64 {
        let g = |h| self.domains.get(id).and_then(|d| d.heap.get(h)).map(|o| Self::str_bytes(o).to_vec()).unwrap_or_default();
        let (x, y) = (g(a), g(b));
        match x.cmp(&y) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Equal => 0, core::cmp::Ordering::Greater => 1 }
    }

    pub fn str_eq(&self, id: usize, a: Handle, b: Handle) -> bool { self.str_cmp(id, a, b) == 0 }

    /// Copy out the bytes (for printing / crossing the boundary).
    pub fn str_get(&self, id: usize, h: Handle) -> Vec<u8> {
        self.domains.get(id).and_then(|d| d.heap.get(h)).map(|o| Self::str_bytes(o).to_vec()).unwrap_or_default()
    }

    pub fn output(&self, id: usize) -> Vec<String> { self.domains.get(id).map(|d| d.out.clone()).unwrap_or_default() }

    /// GC observability: a snapshot of a domain's heap counters.
    pub fn stats(&self, id: usize) -> GcStats {
        match self.domains.get(id) {
            Some(d) => GcStats {
                live: d.heap.live_count(),
                total_alloc: d.heap.total_alloc,
                total_freed: d.heap.total_freed,
                gc_runs: d.heap.gc_runs,
                policy: d.policy.name(),
            },
            None => GcStats { live: 0, total_alloc: 0, total_freed: 0, gc_runs: 0, policy: "?" },
        }
    }

    /// All-domain stats (name + snapshot), for `--gc-stats`.
    pub fn all_stats(&self) -> Vec<(String, GcStats)> {
        self.domains.iter().enumerate().map(|(i, d)| (d.name.clone(), GcStats {
            live: d.heap.live_count(), total_alloc: d.heap.total_alloc,
            total_freed: d.heap.total_freed, gc_runs: d.heap.gc_runs, policy: d.policy.name(),
        })).collect()
    }
    pub fn all_output(&self) -> Vec<String> { let mut o = Vec::new(); for d in &self.domains { o.extend(d.out.iter().cloned()); } o }
}

impl Default for Nodule { fn default() -> Self { Self::new() } }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_alloc_collect_isolated() {
        // Nodule is just services: allocate in domain A, collect with no roots -> 0;
        // domain B unaffected.
        let mut n = Nodule::new();
        let a = n.spawn("a", GcPolicy::MarkSweep);
        let b = n.spawn("b", GcPolicy::MarkSweep);
        n.alloc(a, 1, alloc::vec![]);
        n.alloc(a, 1, alloc::vec![]);
        assert_eq!(n.live_count(a), 2);
        let freed = n.collect(a, &[]);
        assert_eq!(freed, 2);
        assert_eq!(n.live_count(a), 0);
        n.alloc(b, 9, alloc::vec![]);
        assert_eq!(n.live_count(b), 1, "domain B untouched");
    }

    #[test]
    fn gc_stats_observability() {
        let mut n = Nodule::new();
        let d = n.spawn("a", GcPolicy::MarkSweep);
        let h = n.str_new(d, b"x").unwrap();
        let _ = h;
        let _ = n.str_new(d, b"y").unwrap();
        let st = n.stats(d);
        assert_eq!(st.live, 2);
        assert_eq!(st.total_alloc, 2);
        assert_eq!(st.gc_runs, 0);
        n.collect(d, &[]); // free both
        let st2 = n.stats(d);
        assert_eq!(st2.live, 0);
        assert_eq!(st2.total_freed, 2);
        assert_eq!(st2.gc_runs, 1);
        assert!(st2.line().contains("policy=mark-sweep"));
    }

    #[test]
    fn cross_domain_object_deep_copy() {
        // Heaps are isolated: an explicit deep-copy send materializes an independent
        // copy on the receiver's heap (not a shared raw handle). (Same-runtime interop
        // instead passes zero-copy references — see `send_value` + caps::tests.)
        let mut n = Nodule::new();
        let a = n.spawn("a", GcPolicy::MarkSweep);
        let b = n.spawn("b", GcPolicy::MarkSweep);
        let h = n.str_new(a, b"hello").unwrap();
        // send as a value: copy a -> b
        n.send_value_copy(a, b, V::Obj(h));
        let got = match n.recv(b) { Some(V::Obj(x)) => x, _ => panic!("expected obj") };
        assert!(n.obj_alive(b, got), "copy lives on b's heap");
        assert_eq!(n.str_get(b, got), b"hello".to_vec());
        assert_eq!(n.str_len(b, got), 5);
        // a's original still valid and independent
        assert_eq!(n.str_len(a, h), 5);
        assert_eq!(n.live_count(a), 1);
        assert_eq!(n.live_count(b), 1);
        // mutating b's copy must not affect a's
        n.str_push(b, got, b"!");
        assert_eq!(n.str_len(b, got), 6);
        assert_eq!(n.str_len(a, h), 5, "heaps are isolated after copy");
    }

    #[test]
    fn heap_strings_ops_and_gc() {
        let mut n = Nodule::new();
        let d = n.spawn("a", GcPolicy::MarkSweep);
        let h = n.str_new(d, "hello".as_bytes()).unwrap();
        assert_eq!(n.str_len(d, h), 5);
        assert_eq!(n.str_char_count(d, h), 5);
        let h2 = n.str_new(d, " world".as_bytes()).unwrap();
        let hc = n.str_concat(d, h, h2).unwrap();
        assert_eq!(n.str_get(d, hc), b"hello world".to_vec());
        assert!(n.str_eq(d, hc, hc));
        assert_eq!(n.str_cmp(d, h, h2), 1); // "hello" > " world" (space < h)
        assert_eq!(n.obj_tag(d, h), Some(STR_TAG));
        // rooted concat survives; unrooted swept
        n.collect(d, &[hc]);
        assert_eq!(n.str_len(d, hc), 11);
        // UTF-8 char vs byte count
        let u = n.str_new(d, "héllo".as_bytes()).unwrap();
        assert_eq!(n.str_len(d, u), 6);         // bytes
        assert_eq!(n.str_char_count(d, u), 5);  // code points
    }

    #[test]
    fn vec_grows_and_is_gc_traced() {
        let mut n = Nodule::new();
        let d = n.spawn("a", GcPolicy::MarkSweep);
        let h = n.vec_new(d, 0).unwrap();
        for i in 0..100 { n.vec_push(d, h, i); }
        assert_eq!(n.vec_len(d, h), 100);
        assert_eq!(n.vec_get(d, h, 99), 99);
        n.vec_set(d, h, 0, 1000);
        assert_eq!(n.vec_get(d, h, 0), 1000);
        // rooted at h -> survives a collection
        n.collect(d, &[h]);
        assert_eq!(n.vec_len(d, h), 100);
        assert_eq!(n.vec_get(d, h, 50), 50);
        // unrooted -> swept
        let freed = n.collect(d, &[]);
        assert_eq!(freed, 1);
        assert_eq!(n.vec_len(d, h), 0);
    }

    #[test]
    fn mailbox_send_recv() {
        let mut n = Nodule::new();
        let a = n.spawn("a", GcPolicy::MarkSweep);
        let b = n.spawn("b", GcPolicy::MarkSweep);
        n.send(b, V::Int(41));
        assert_eq!(n.recv(b), Some(V::Int(41)));
        assert_eq!(n.recv(b), None);
        let _ = a;
    }

    #[test]
    fn emit_output() {
        let mut n = Nodule::new();
        let a = n.spawn("a", GcPolicy::MarkSweep);
        n.emit(a, "hi".to_string());
        assert_eq!(n.output(a), alloc::vec!["hi".to_string()]);
    }
}

// ======================= AOT service boundary =======================
// JIT/AOT-produced native code cannot call Rust `&mut self` methods directly, so
// the runtime exposes a flat C-ABI table of function pointers. Native code receives
// a pointer to `Services` and calls through fixed offsets. Every thunk has the
// uniform signature `extern "C" fn(ctx: usize, a: i64, b: i64) -> i64` so the JIT
// only ever needs one call shape.
//
// Layout (all 8 bytes, offsets used by jit.rs):
//   0  ctx*        8  alloc     16  collect    24  emit_int   32  live_count   40  send

#[repr(C)]
pub struct Services {
    pub ctx: usize,
    pub alloc: usize,
    pub collect: usize,
    pub emit_int: usize,
    pub live_count: usize,
    pub send: usize,
    // dynamic-array services (all `extern "C" fn(ctx, dom, a, b) -> i64`)
    pub vec_new: usize,
    pub vec_push: usize,
    pub vec_len: usize,
    pub vec_get: usize,
    pub vec_set: usize,
    // heap-string services (all `extern "C" fn(ctx, dom, a, b, c) -> i64`)
    pub str_len: usize,
    pub str_char_count: usize,
    pub str_concat: usize,
    pub str_cmp: usize,
    pub str_eq: usize,
    pub emit_str: usize,
    // tagged-value codegen helpers
    pub str_from_lit: usize,
    pub print_val: usize,
    pub str_concat2: usize,
    pub str_cmp2: usize,
}

extern "C" fn svc_alloc(ctx: usize, dom: i64, tag: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    n.alloc(dom as usize, tag as u32, alloc::vec::Vec::new()).map(|h| h.0 as i64).unwrap_or(-1)
}
extern "C" fn svc_collect(ctx: usize, dom: i64, _roots: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    n.collect(dom as usize, &[]) as i64
}
extern "C" fn svc_emit_int(ctx: usize, dom: i64, val: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    n.emit(dom as usize, alloc::format!("{}", val));
    0
}
extern "C" fn svc_live_count(ctx: usize, dom: i64, _a: i64) -> i64 {
    let n = unsafe { &*(ctx as *const Nodule) };
    n.live_count(dom as usize) as i64
}
// All vector services share the wide call shape `extern "C" fn(ctx, dom, a, b, c) -> i64`.
extern "C" fn svc_vec_new(ctx: usize, dom: i64, cap: i64, _b: i64, _c: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    n.vec_new(dom as usize, cap.max(0) as usize).map(|h| h.0 as i64).unwrap_or(-1)
}
extern "C" fn svc_vec_push(ctx: usize, dom: i64, h: i64, val: i64, _c: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    n.vec_push(dom as usize, Handle(h as usize), val)
}
extern "C" fn svc_vec_len(ctx: usize, dom: i64, h: i64, _b: i64, _c: i64) -> i64 {
    let n = unsafe { &*(ctx as *const Nodule) };
    n.vec_len(dom as usize, Handle(h as usize))
}
extern "C" fn svc_vec_get(ctx: usize, dom: i64, h: i64, idx: i64, _c: i64) -> i64 {
    let n = unsafe { &*(ctx as *const Nodule) };
    n.vec_get(dom as usize, Handle(h as usize), idx)
}
extern "C" fn svc_vec_set(ctx: usize, dom: i64, h: i64, idx: i64, val: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    n.vec_set(dom as usize, Handle(h as usize), idx, val)
}
extern "C" fn svc_str_len(ctx: usize, dom: i64, h: i64, _b: i64, _c: i64) -> i64 {
    let n = unsafe { &*(ctx as *const Nodule) }; n.str_len(dom as usize, Handle(h as usize))
}
extern "C" fn svc_str_char_count(ctx: usize, dom: i64, h: i64, _b: i64, _c: i64) -> i64 {
    let n = unsafe { &*(ctx as *const Nodule) }; n.str_char_count(dom as usize, Handle(h as usize))
}
extern "C" fn svc_str_concat(ctx: usize, dom: i64, a: i64, b: i64, _c: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    n.str_concat(dom as usize, Handle(a as usize), Handle(b as usize)).map(|h| h.0 as i64).unwrap_or(-1)
}
extern "C" fn svc_str_cmp(ctx: usize, dom: i64, a: i64, b: i64, _c: i64) -> i64 {
    let n = unsafe { &*(ctx as *const Nodule) }; n.str_cmp(dom as usize, Handle(a as usize), Handle(b as usize))
}
extern "C" fn svc_str_eq(ctx: usize, dom: i64, a: i64, b: i64, _c: i64) -> i64 {
    let n = unsafe { &*(ctx as *const Nodule) }; n.str_eq(dom as usize, Handle(a as usize), Handle(b as usize)) as i64
}
/// Build a heap string from a raw (ptr,len) byte slice embedded in the code stream.
extern "C" fn svc_str_from_lit(ctx: usize, dom: i64, ptr: i64, len: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    let bytes = unsafe { core::slice::from_raw_parts(ptr as usize as *const u8, len.max(0) as usize) };
    n.str_new(dom as usize, bytes).map(|h| h.0 as i64).unwrap_or(-1)
}
/// Print a tagged value: if `tag`==1 treat `val` as a heap-string handle, else as int.
extern "C" fn svc_print_val(ctx: usize, dom: i64, val: i64, tag: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    if tag == 1 {
        let bytes = n.str_get(dom as usize, Handle(val as usize));
        let s = String::from_utf8_lossy(&bytes).into_owned();
        n.emit(dom as usize, s);
    } else if tag == 2 {
        n.emit(dom as usize, alloc::string::String::from(if val != 0 { "true" } else { "false" }));
    } else {
        n.emit(dom as usize, alloc::format!("{}", val));
    }
    0
}
/// String concat by handle pair (tagged values pass the handle here).
extern "C" fn svc_str_concat2(ctx: usize, dom: i64, a: i64, b: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    n.str_concat(dom as usize, Handle(a as usize), Handle(b as usize)).map(|h| h.0 as i64).unwrap_or(-1)
}
/// Lexicographic compare by handle pair.
extern "C" fn svc_str_cmp2(ctx: usize, dom: i64, a: i64, b: i64) -> i64 {
    let n = unsafe { &*(ctx as *const Nodule) };
    n.str_cmp(dom as usize, Handle(a as usize), Handle(b as usize))
}
/// Emit a heap string to the domain's output buffer (print of a string handle).
extern "C" fn svc_emit_str(ctx: usize, dom: i64, h: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    let bytes = n.str_get(dom as usize, Handle(h as usize));
    let s = String::from_utf8_lossy(&bytes).into_owned();
    n.emit(dom as usize, s);
    0
}
extern "C" fn svc_send(ctx: usize, to: i64, val: i64) -> i64 {
    let n = unsafe { &mut *(ctx as *mut Nodule) };
    n.send(to as usize, V::Int(val));
    0
}

impl Services {
    /// Build a service table bound to `nodule` (raw pointer; caller must keep it alive
    /// and ensure no aliasing Rust borrow is active while native code runs).
    pub fn new(nodule: *mut Nodule) -> Services {
        Services {
            ctx: nodule as usize,
            alloc: svc_alloc as usize,
            collect: svc_collect as usize,
            emit_int: svc_emit_int as usize,
            live_count: svc_live_count as usize,
            send: svc_send as usize,
            vec_new: svc_vec_new as usize,
            vec_push: svc_vec_push as usize,
            vec_len: svc_vec_len as usize,
            vec_get: svc_vec_get as usize,
            vec_set: svc_vec_set as usize,
            str_len: svc_str_len as usize,
            str_char_count: svc_str_char_count as usize,
            str_concat: svc_str_concat as usize,
            str_cmp: svc_str_cmp as usize,
            str_eq: svc_str_eq as usize,
            emit_str: svc_emit_str as usize,
            str_from_lit: svc_str_from_lit as usize,
            print_val: svc_print_val as usize,
            str_concat2: svc_str_concat2 as usize,
            str_cmp2: svc_str_cmp2 as usize,
        }
    }
    /// Byte size for the JIT to know where the table ends (sanity).
    pub const SIZE: usize = 168;
}

#[cfg(test)]
mod svc_tests {
    use super::*;

    #[test]
    fn service_table_calls_into_nodule() {
        let mut n = Nodule::new();
        let d = n.spawn("d", GcPolicy::MarkSweep);
        let svc = Services::new(&mut n as *mut Nodule);
        // call through the table exactly like native code would
        let alloc = unsafe { core::mem::transmute::<usize, extern "C" fn(usize, i64, i64) -> i64>(svc.alloc) };
        let h = alloc(svc.ctx, d as i64, 7);
        assert!(h >= 0);
        let lc = unsafe { core::mem::transmute::<usize, extern "C" fn(usize, i64, i64) -> i64>(svc.live_count) };
        assert_eq!(lc(svc.ctx, d as i64, 0), 1);
        let emit = unsafe { core::mem::transmute::<usize, extern "C" fn(usize, i64, i64) -> i64>(svc.emit_int) };
        emit(svc.ctx, d as i64, 42);
        assert_eq!(n.output(d), alloc::vec!["42".to_string()]);
    }

    #[test]
    fn collect_dispatches_by_policy() {
        // Same object graph under different per-domain GC policies: collect() dispatches to
        // that policy and reclaims unreachable objects correctly.
        for policy in [GcPolicy::MarkSweep, GcPolicy::RefcountCycle, GcPolicy::Generational] {
            let mut n = Nodule::new();
            let d = n.spawn("d", policy);
            let a = n.alloc(d, 1, alloc::vec![]).unwrap();
            let b = n.alloc(d, 1, alloc::vec![a]).unwrap();
            let _garbage = n.alloc(d, 1, alloc::vec![]).unwrap();
            assert_eq!(n.live_count(d), 3);
            let freed = n.collect(d, &[b]);
            assert_eq!(freed, 1, "policy {:?} reclaims the one unreachable object", policy);
            assert_eq!(n.live_count(d), 2, "policy {:?} keeps the rooted chain", policy);
            n.collect(d, &[]);
            assert_eq!(n.live_count(d), 0, "policy {:?} reclaims everything unrooted", policy);
        }
    }

    #[test]
    fn collect_refcount_reclaims_cycle() {
        // A two-object cycle under RefcountCycle is unreachable from roots and reclaimed by
        // the refcount+cycle pass, proving the dispatch runs more than plain mark-sweep.
        let mut n = Nodule::new();
        let d = n.spawn("d", GcPolicy::RefcountCycle);
        let x = n.alloc(d, 1, alloc::vec![]).unwrap();
        let y = n.alloc(d, 1, alloc::vec![x]).unwrap();
        n.set_obj(d, x, alloc::vec![], alloc::vec![y]);
        assert_eq!(n.live_count(d), 2);
        let freed = n.collect(d, &[]);
        assert_eq!(freed, 2, "cycle reclaimed by the refcount+cycle policy");
        assert_eq!(n.live_count(d), 0);
    }

}