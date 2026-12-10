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
//! JIT. Those live in **Geode** (the external toolchain / host), which *drives* these
//! services. This is the `dart compile exe` (→ Nodule) vs `dart run` (→ Geode) split:
//! one runtime-service core, two very different front ends (AOT-linked vs JIT-hosted).

use crate::managed::{GcPolicy, Handle, Heap};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A dynamic value that can cross a mailbox. Heap objects are `Handle`s (per domain).
#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Int(i64),
    Bool(bool),
    Str(String),
    Obj(Handle),
}

impl V {
    pub fn display(&self) -> String {
        let _ = ToString::to_string(""); // keep import used in no_std
        match self {
            V::Int(i) => alloc::format!("{}", i),
            V::Bool(b) => (if *b { "true" } else { "false" }).to_string(),
            V::Str(s) => s.clone(),
            V::Obj(h) => alloc::format!("obj#{}", h.0),
        }
    }
}

/// One runtime domain: its heap, GC policy, mailbox, and captured output. NO program
/// or interpreter state — the *driver* (Geode's interpreter, or AOT native code)
/// owns execution; Nodule owns the resources.
pub struct Domain {
    pub name: String,
    pub heap: Heap,
    pub policy: GcPolicy,
    pub mailbox: Vec<V>,
    pub out: Vec<String>,
}

/// The lightweight runtime: a set of domains + the service API they need.
pub struct Nodule {
    pub domains: Vec<Domain>,
}

impl Nodule {
    pub fn new() -> Self { Nodule { domains: Vec::new() } }

    /// Create a domain with its own heap + GC policy. Returns the domain id.
    pub fn spawn(&mut self, name: &str, policy: GcPolicy) -> usize {
        self.domains.push(Domain {
            name: name.to_string(), heap: Heap::new(), policy, mailbox: Vec::new(), out: Vec::new(),
        });
        self.domains.len() - 1
    }

    pub fn count(&self) -> usize { self.domains.len() }

    // ---- runtime services the driver calls (AOT native code or Geode's interpreter) ----

    /// Allocate a heap object with `tag` and child handles. Returns its handle.
    pub fn alloc(&mut self, id: usize, tag: u32, children: Vec<Handle>) -> Option<Handle> {
        self.domains.get_mut(id).map(|d| d.heap.alloc(tag, children))
    }

    /// Run this domain's GC with `roots` as roots. Returns number freed.
    pub fn collect(&mut self, id: usize, roots: &[Handle]) -> usize {
        self.domains.get_mut(id).map(|d| d.heap.mark_sweep(roots)).unwrap_or(0)
    }

    pub fn live_count(&self, id: usize) -> usize { self.domains.get(id).map(|d| d.heap.live_count()).unwrap_or(0) }

    pub fn policy(&self, id: usize) -> Option<GcPolicy> { self.domains.get(id).map(|d| d.policy) }

    /// Deliver a message to domain `to`'s mailbox.
    pub fn send(&mut self, to: usize, v: V) { if let Some(d) = self.domains.get_mut(to) { d.mailbox.push(v); } }

    /// Try to take a message from domain `id`'s mailbox (None = empty).
    pub fn recv(&mut self, id: usize) -> Option<V> { self.domains.get_mut(id).and_then(|d| d.mailbox.pop()) }

    /// Append a line to a domain's captured output.
    pub fn emit(&mut self, id: usize, s: String) { if let Some(d) = self.domains.get_mut(id) { d.out.push(s); } }

    pub fn output(&self, id: usize) -> Vec<String> { self.domains.get(id).map(|d| d.out.clone()).unwrap_or_default() }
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
