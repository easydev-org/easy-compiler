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
        }
    }
    /// Byte size for the JIT to know where the table ends (sanity).
    pub const SIZE: usize = 48;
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
}
