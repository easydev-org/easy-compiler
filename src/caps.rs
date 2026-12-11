//! Interop capability protocol — GraalVM-style structured capabilities over shared
//! heap objects, instead of blind deep-copying.
//!
//! In GraalVM, a value crossing a language boundary keeps its identity; what you can
//! *do* with it depends on which **capabilities** it advertises (`isNumber`, `hasArrayElements`,
//! `isExecutable`, ...). Reading a number/string/element is an on-demand *view*, not an
//! eager clone of the whole object graph. This module gives the easy-lang-compiler family the
//! same shape:
//!
//!   * a [`CapSet`] derived from an object's shared `type_tag`,
//!   * read-only views [`as_int`] / [`as_bool`] / [`as_str`] / [`as_seq`] / [`as_map`] /
//!     [`as_callable`] over a [`Ref`] (owner domain + handle, **no copy**),
//!   * the family **value wire format** ([`WireVal`] / [`encode_seq`] / [`decode_seq`] /
//!     [`encode_map`]) that every frontend (Opal lists/dicts/tuples, …) uses, so a
//!     receiver decodes a producer's object in place.
//!
//! Because all family languages share one object ABI (`managed::Obj`) and one runtime
//! (`Nodule`), a reference is (domain, handle): capability views read the owner's heap
//! directly. This is *stronger* than GraalVM's message negotiation and *much* cheaper
//! than `copy_obj` deep copies.

use crate::managed::Handle;
use crate::nodule::{Nodule, Ref, VEC_TAG, STR_TAG};
use alloc::string::String;
use alloc::vec::Vec;

// ---- shared type-tag table (the family's object kinds) ----
// The capability protocol reads the ONE tag table in `managed::tags`; kept as
// re-exports here so capability code and every language agree on what an object is.
pub use crate::managed::tags::{CALLABLE as CALLABLE_TAG, DICT as DICT_TAG, INT as INT_TAG,
    LIST as LIST_TAG, BOOL as BOOL_TAG, TUPLE as TUPLE_TAG};

/// One interop capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cap {
    /// convertible to a 64-bit integer
    Int,
    /// convertible to a boolean
    Bool,
    /// convertible to a UTF-8 string
    Str,
    /// indexable sequence (list / tuple / i64 vector)
    Seq,
    /// key→value map
    Map,
    /// executable (function / callable object)
    Callable,
}

/// A set of capabilities advertised by an object (bitflags over [`Cap`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapSet(u16);

impl CapSet {
    pub const EMPTY: CapSet = CapSet(0);
    fn bit(c: Cap) -> u16 {
        match c { Cap::Int => 1, Cap::Bool => 2, Cap::Str => 4, Cap::Seq => 8, Cap::Map => 16, Cap::Callable => 32 }
    }
    pub fn with(mut self, c: Cap) -> Self { self.0 |= Self::bit(c); self }
    pub fn has(&self, c: Cap) -> bool { self.0 & Self::bit(c) != 0 }
    pub fn is_empty(&self) -> bool { self.0 == 0 }
    /// The capabilities advertised by an object tagged `tag`.
    pub fn of_tag(tag: u32) -> CapSet {
        let mut s = CapSet::EMPTY;
        if tag == INT_TAG { s = s.with(Cap::Int); }
        if tag == BOOL_TAG { s = s.with(Cap::Bool); }
        if tag == STR_TAG { s = s.with(Cap::Str); }
        if tag == VEC_TAG || tag == LIST_TAG || tag == TUPLE_TAG { s = s.with(Cap::Seq); }
        if tag == DICT_TAG { s = s.with(Cap::Map); }
        if tag == CALLABLE_TAG { s = s.with(Cap::Callable); }
        s
    }
}

/// Structured error for a capability the object does not provide (Result, not panic —
/// the family has no exceptions across the boundary).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapError {
    /// the object was collected or never existed
    Dead,
    /// the object does not advertise the requested capability
    Unsupported(Cap),
    /// payload was malformed
    Malformed,
}

/// A decoded interop value read through a capability view. Handles are never copied:
/// nested heap objects stay [`InteropVal::Ref`]s into the owner's heap.
#[derive(Clone, Debug, PartialEq)]
pub enum InteropVal {
    Int(i64),
    Bool(bool),
    Str(String),
    /// a live reference to an object in domain `dom` (zero-copy)
    Ref(Ref),
}

/// The family value wire format: a self-describing, handle-carrying value used to
/// encode container payloads on the shared heap (lists, dicts, tuples). One source of
/// truth shared by every producer/consumer of family containers.
#[derive(Clone, Debug, PartialEq)]
pub enum WireVal {
    Int(i64),
    Bool(bool),
    Str(Handle),
    List(Handle),
    Dict(Handle),
    Tuple(Handle),
    Result(bool, alloc::boxed::Box<WireVal>),
    Gen(usize),
}

/// Append one `WireVal` to a buffer (the family's canonical value encoding).
pub fn write_val(buf: &mut Vec<u8>, v: &WireVal) {
    match v {
        WireVal::Int(i) => { buf.push(0); buf.extend_from_slice(&i.to_le_bytes()); }
        WireVal::Bool(b) => { buf.push(1); buf.push(*b as u8); }
        WireVal::Str(h) => { buf.push(2); buf.extend_from_slice(&(h.0 as u64).to_le_bytes()); }
        WireVal::List(h) => { buf.push(3); buf.extend_from_slice(&(h.0 as u64).to_le_bytes()); }
        WireVal::Dict(h) => { buf.push(4); buf.extend_from_slice(&(h.0 as u64).to_le_bytes()); }
        WireVal::Result(ok, val) => { buf.push(5); buf.push(*ok as u8); write_val(buf, val); }
        WireVal::Gen(t) => { buf.push(6); buf.extend_from_slice(&(*t as u64).to_le_bytes()); }
        WireVal::Tuple(h) => { buf.push(7); buf.extend_from_slice(&(h.0 as u64).to_le_bytes()); }
    }
}

fn read_u32(b: &[u8], p: usize) -> u32 { u32::from_le_bytes(b[p..p + 4].try_into().unwrap()) }
fn read_u64(b: &[u8], p: usize) -> u64 { u64::from_le_bytes(b[p..p + 8].try_into().unwrap()) }

/// Read one `WireVal` starting at `*p`, advancing it.
pub fn read_val(b: &[u8], p: &mut usize) -> WireVal {
    if *p >= b.len() { return WireVal::Int(0); }
    let tag = b[*p]; *p += 1;
    let need = |p: &mut usize, n: usize| -> bool { if *p + n <= b.len() { true } else { *p = b.len(); false } };
    match tag {
        0 => { if !need(p, 8) { return WireVal::Int(0); } let v = i64::from_le_bytes(b[*p..*p + 8].try_into().unwrap()); *p += 8; WireVal::Int(v) }
        1 => { if !need(p, 1) { return WireVal::Bool(false); } let v = b[*p] != 0; *p += 1; WireVal::Bool(v) }
        2 => { if !need(p, 8) { return WireVal::Int(0); } let h = read_u64(b, *p) as usize; *p += 8; WireVal::Str(Handle(h)) }
        3 => { if !need(p, 8) { return WireVal::Int(0); } let h = read_u64(b, *p) as usize; *p += 8; WireVal::List(Handle(h)) }
        4 => { if !need(p, 8) { return WireVal::Int(0); } let h = read_u64(b, *p) as usize; *p += 8; WireVal::Dict(Handle(h)) }
        6 => { if !need(p, 8) { return WireVal::Int(0); } let t = read_u64(b, *p) as usize; *p += 8; WireVal::Gen(t) }
        7 => { if !need(p, 8) { return WireVal::Int(0); } let h = read_u64(b, *p) as usize; *p += 8; WireVal::Tuple(Handle(h)) }
        _ => { if !need(p, 1) { return WireVal::Int(0); } let ok = b[*p] != 0; *p += 1; let v = read_val(b, p); WireVal::Result(ok, alloc::boxed::Box::new(v)) }
    }
}

/// Decode a family sequence payload (`[count:u32][value...]`).
pub fn decode_seq(data: &[u8]) -> Vec<WireVal> {
    if data.len() < 4 { return Vec::new(); }
    let n = read_u32(data, 0) as usize;
    let mut p = 4; let mut out = Vec::with_capacity(n);
    for _ in 0..n { if p >= data.len() { break; } out.push(read_val(data, &mut p)); }
    out
}

/// Encode a family sequence payload.
pub fn encode_seq(items: &[WireVal]) -> Vec<u8> {
    let mut b = Vec::new(); b.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for v in items { write_val(&mut b, v); }
    b
}

/// Encode a key→value map as a flat `[k,v,k,v]` family sequence.
pub fn encode_map(pairs: &[(WireVal, WireVal)]) -> Vec<u8> {
    let mut flat = Vec::with_capacity(pairs.len() * 2);
    for (k, v) in pairs { flat.push(k.clone()); flat.push(v.clone()); }
    encode_seq(&flat)
}

// ---- capability views (read the owner's heap in place) ----

fn wire_to_interop(nod: &Nodule, dom: usize, w: WireVal) -> InteropVal {
    match w {
        WireVal::Int(i) => InteropVal::Int(i),
        WireVal::Bool(b) => InteropVal::Bool(b),
        WireVal::Str(h) => {
            let bytes = nod.str_get(dom, h);
            InteropVal::Str(String::from_utf8_lossy(&bytes).into_owned())
        }
        WireVal::List(h) => InteropVal::Ref(Ref { dom, handle: h }),
        WireVal::Dict(h) => InteropVal::Ref(Ref { dom, handle: h }),
        WireVal::Tuple(h) => InteropVal::Ref(Ref { dom, handle: h }),
        WireVal::Result(_, v) => wire_to_interop(nod, dom, *v),
        WireVal::Gen(t) => InteropVal::Int(t as i64),
    }
}

/// The capabilities advertised by the object `r` points at.
pub fn capabilities(nod: &Nodule, r: Ref) -> CapSet {
    match nod.obj_tag(r.dom, r.handle) { Some(t) => CapSet::of_tag(t), None => CapSet::EMPTY }
}

/// `as_int`: a boxed integer object → i64. Integers sent as `V::Int` never reach here.
pub fn as_int(nod: &Nodule, r: Ref) -> Result<i64, CapError> {
    let tag = nod.obj_tag(r.dom, r.handle).ok_or(CapError::Dead)?;
    if tag != INT_TAG { return Err(CapError::Unsupported(Cap::Int)); }
    let d = nod.obj_data(r.dom, r.handle).ok_or(CapError::Dead)?;
    if d.len() < 8 { return Err(CapError::Malformed); }
    Ok(i64::from_le_bytes(d[0..8].try_into().unwrap()))
}

/// `as_bool`: a boxed boolean object → bool.
pub fn as_bool(nod: &Nodule, r: Ref) -> Result<bool, CapError> {
    let tag = nod.obj_tag(r.dom, r.handle).ok_or(CapError::Dead)?;
    if tag != BOOL_TAG { return Err(CapError::Unsupported(Cap::Bool)); }
    let d = nod.obj_data(r.dom, r.handle).ok_or(CapError::Dead)?;
    Ok(d.first().copied().unwrap_or(0) != 0)
}

/// `as_str`: a heap string object → owned UTF-8 String (decoded in place from the
/// owner's heap — no new heap object on the reader side).
pub fn as_str(nod: &Nodule, r: Ref) -> Result<String, CapError> {
    let tag = nod.obj_tag(r.dom, r.handle).ok_or(CapError::Dead)?;
    if tag != STR_TAG { return Err(CapError::Unsupported(Cap::Str)); }
    let bytes = nod.str_get(r.dom, r.handle);
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `as_seq`: index a sequence in place. Supports the i64 vector tag and the family
/// value-encoded list/tuple tags. Nesting stays as zero-copy [`InteropVal::Ref`]s.
pub fn as_seq(nod: &Nodule, r: Ref) -> Result<Vec<InteropVal>, CapError> {
    let tag = nod.obj_tag(r.dom, r.handle).ok_or(CapError::Dead)?;
    if tag == VEC_TAG {
        let n = nod.vec_len(r.dom, r.handle).max(0);
        return Ok((0..n).map(|i| InteropVal::Int(nod.vec_get(r.dom, r.handle, i))).collect());
    }
    if tag == LIST_TAG || tag == TUPLE_TAG {
        let data = nod.obj_data(r.dom, r.handle).ok_or(CapError::Dead)?;
        return Ok(decode_seq(data).into_iter().map(|w| wire_to_interop(nod, r.dom, w)).collect());
    }
    Err(CapError::Unsupported(Cap::Seq))
}

/// `as_map`: read a dict in place as key→value pairs (nested values stay as refs).
pub fn as_map(nod: &Nodule, r: Ref) -> Result<Vec<(InteropVal, InteropVal)>, CapError> {
    let tag = nod.obj_tag(r.dom, r.handle).ok_or(CapError::Dead)?;
    if tag != DICT_TAG { return Err(CapError::Unsupported(Cap::Map)); }
    let data = nod.obj_data(r.dom, r.handle).ok_or(CapError::Dead)?;
    let flat = decode_seq(data);
    let mut out = Vec::with_capacity(flat.len() / 2);
    let mut it = flat.into_iter();
    while let (Some(k), Some(v)) = (it.next(), it.next()) {
        out.push((wire_to_interop(nod, r.dom, k), wire_to_interop(nod, r.dom, v)));
    }
    Ok(out)
}

/// A callable handle: the owner domain + the entry id encoded in the object payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallableRef { pub dom: usize, pub entry: u64 }

/// `as_callable`: a callable object → its invocation handle (entry id in the owner).
pub fn as_callable(nod: &Nodule, r: Ref) -> Option<CallableRef> {
    if nod.obj_tag(r.dom, r.handle)? != CALLABLE_TAG { return None; }
    let d = nod.obj_data(r.dom, r.handle)?;
    if d.len() < 8 { return None; }
    Some(CallableRef { dom: r.dom, entry: u64::from_le_bytes(d[0..8].try_into().ok()?) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::GcPolicy;
    use crate::nodule::V;
    use alloc::vec;

    fn opal_list(nod: &mut Nodule, dom: usize, items: &[i64]) -> Handle {
        let wire: Vec<WireVal> = items.iter().map(|i| WireVal::Int(*i)).collect();
        let h = nod.heap_alloc(dom, LIST_TAG, Vec::new()).unwrap();
        nod.set_obj(dom, h, encode_seq(&wire), Vec::new());
        h
    }

    #[test]
    fn capabilities_follow_tags() {
        assert!(CapSet::of_tag(STR_TAG).has(Cap::Str));
        assert!(CapSet::of_tag(VEC_TAG).has(Cap::Seq));
        assert!(CapSet::of_tag(LIST_TAG).has(Cap::Seq));
        assert!(CapSet::of_tag(DICT_TAG).has(Cap::Map));
        assert!(CapSet::of_tag(TUPLE_TAG).has(Cap::Seq));
        assert!(CapSet::of_tag(CALLABLE_TAG).has(Cap::Callable));
        assert!(CapSet::of_tag(9999).is_empty());
    }

    #[test]
    fn seq_and_map_views_in_place() {
        let mut nod = Nodule::new();
        let d = nod.spawn("d", GcPolicy::MarkSweep);
        let l = opal_list(&mut nod, d, &[10, 20, 30]);
        let s = as_seq(&nod, Ref { dom: d, handle: l }).unwrap();
        assert_eq!(s, vec![InteropVal::Int(10), InteropVal::Int(20), InteropVal::Int(30)]);
        // dict {1: "one"}
        let sh = nod.str_new(d, b"one").unwrap();
        let mh = nod.heap_alloc(d, DICT_TAG, Vec::new()).unwrap();
        nod.set_obj(d, mh, encode_map(&[(WireVal::Int(1), WireVal::Str(sh))]), Vec::new());
        let m = as_map(&nod, Ref { dom: d, handle: mh }).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].0, InteropVal::Int(1));
        assert_eq!(m[0].1, InteropVal::Str("one".into()));
        // unsupported capability is a Result error, not a panic
        assert_eq!(as_seq(&nod, Ref { dom: d, handle: sh }), Err(CapError::Unsupported(Cap::Seq)));
        assert_eq!(as_str(&nod, Ref { dom: d, handle: sh }).unwrap(), "one");
    }

    #[test]
    fn reference_send_is_zero_copy_and_readable_via_caps() {
        // "Opal" builds a list on domain 0; send_value passes a REFERENCE to domain 1,
        // which reads it via as_seq — no object is materialized on d1's heap.
        let mut nod = Nodule::new();
        let d0 = nod.spawn("opal", GcPolicy::RefcountCycle);
        let d1 = nod.spawn("reader", GcPolicy::MarkSweep);
        let l = opal_list(&mut nod, d0, &[10, 20, 30]);
        let alloc_before = nod.stats(d1).total_alloc;
        nod.send_value(d0, d1, V::Obj(l));
        let got = match nod.recv(d1) { Some(V::Ref(r)) => r, other => panic!("expected ref, got {:?}", other) };
        assert_eq!(got.dom, d0, "reference keeps the owner domain (identity preserved)");
        let seq = as_seq(&nod, got).unwrap();
        assert_eq!(seq, vec![InteropVal::Int(10), InteropVal::Int(20), InteropVal::Int(30)]);
        // zero-copy: nothing allocated on the reader's heap
        assert_eq!(nod.stats(d1).total_alloc, alloc_before, "as_seq copied nothing onto d1");
        assert_eq!(nod.live_count(d1), 0);
        // the object still lives on, and only on, the owner's heap
        assert_eq!(nod.live_count(d0), 1);
    }

    #[test]
    fn exported_reference_is_pinned_across_gc() {
        let mut nod = Nodule::new();
        let d0 = nod.spawn("a", GcPolicy::MarkSweep);
        let d1 = nod.spawn("b", GcPolicy::MarkSweep);
        let l = opal_list(&mut nod, d0, &[7, 8]);
        nod.send_value(d0, d1, V::Obj(l)); // pins l as an export of d0
        // collect d0 with NO roots: the exported object must survive
        nod.collect(d0, &[]);
        assert_eq!(nod.live_count(d0), 1, "exported object pinned by interop ref");
        let got = match nod.recv(d1) { Some(V::Ref(r)) => r, _ => panic!("ref") };
        assert_eq!(as_seq(&nod, got).unwrap(), vec![InteropVal::Int(7), InteropVal::Int(8)]);
        // release the reference → next collection reclaims it
        nod.unpin(got);
        nod.collect(d0, &[]);
        assert_eq!(nod.live_count(d0), 0, "unpinned export reclaimed");
    }

    #[test]
    fn callable_view() {
        let mut nod = Nodule::new();
        let d = nod.spawn("d", GcPolicy::MarkSweep);
        let h = nod.heap_alloc(d, CALLABLE_TAG, Vec::new()).unwrap();
        nod.set_obj(d, h, 42u64.to_le_bytes().to_vec(), Vec::new());
        let c = as_callable(&nod, Ref { dom: d, handle: h }).unwrap();
        assert_eq!(c, CallableRef { dom: d, entry: 42 });
    }
}
