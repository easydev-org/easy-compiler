//! Basalt — the Go-like language of the easy family (runtime compiled into the
//! binary). Basalt is a distinct **frontend** that lowers to Flint (the family's
//! system core) plus a runtime prelude, then compiles with the SAME cranelift
//! backend + ELF writer. So "the runtime is compiled into the binary" literally
//! holds: the prelude and the program become one static image — no interpreter, no
//! dynamic runtime library to load.
//!
//! v0 surface (Go-flavored):
//! ```basalt
//! func add(a: i64, b: i64) -> i64 { return a + b }
//! func main() -> i64 {
//!   var sum = 0
//!   for i := 0; i < 5; i = i + 1 { sum = sum + add(i, i) }
//!   return sum
//! }
//! ```
//! Lowering (token-level, deterministic):
//!   func -> fn ; var x = -> let x = ; x := E -> let x = E
//!   C-style `for init; cond; post { body }` -> { init; while cond { body post } }
//! Everything else (`if/else`, `return`, arithmetic, calls, structs) is already
//! Flint-compatible.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Basalt runtime, written in Flint, prepended to every program so the produced
/// binary contains the runtime (arena over mmap, atomic task helpers).
pub const RUNTIME_PRELUDE: &str = r#"
struct RtArena { base: i64, len: i64, used: i64 }
fn rt_page() -> i64 { return 4096; }
fn rt_arena_new(a: ref RtArena, pages: i64) {
  let len = pages * rt_page();
  a.base = syscall(9, 0, len, 3, 34, -1, 0);
  a.len = len; a.used = 0;
}
fn rt_alloc(a: ref RtArena) -> i64 {
  if a.used >= a.len { return -1; }
  let p = a.base + a.used; a.used = a.used + 8; return p;
}
fn rt_arena_free(a: ref RtArena) -> i64 {
  if a.base < 0 { return 0; }
  return syscall(11, a.base, a.len, 0, 0, 0, 0);
}

// --- fiber runtime (cooperative goroutines) ---
fn rt_bit(i: i64) -> i64 { if i == 0 { return 1; } if i == 1 { return 2; } if i == 2 { return 4; } if i == 3 { return 8; } return 16; }
fn rt_init() -> i64 {
  syscall(9, 268435456, 4096, 3, 50, -1, 0);
  syscall(9, 536870912, 1048576, 3, 50, -1, 0);
  let c: ref [i64; 64] = 268435456;
  let i = 0; while i < 64 { c[i] = 0; i = i + 1; }
  c[4] = 536870912;
  return 0;
}
fn rt_go(entry: i64) -> i64 {
  let c: ref [i64; 64] = 268435456;
  let idx = c[0]; c[0] = idx + 1;
  let top = c[4] + (idx + 1) * 65536;
  let fr = (top - 128) / 16 * 16;
  let pr: ref [i64; 1] = fr + 48; pr[0] = entry;
  c[8 + idx] = fr;
  return idx;
}
fn rt_yield() -> i64 {
  let c: ref [i64; 64] = 268435456;
  let cur = c[1];
  ctx_switch(&c[8 + cur], c[2]);
  return 0;
}
fn rt_finish() -> i64 {
  let c: ref [i64; 64] = 268435456;
  let cur = c[1];
  c[3] = c[3] + rt_bit(cur);
  ctx_switch(&c[8 + cur], c[2]);
  return 0;
}
fn rt_run() -> i64 {
  let c: ref [i64; 64] = 268435456;
  let n = c[0];
  let all = 0; let j = 0; while j < n { all = all + rt_bit(j); j = j + 1; }
  while c[3] != all {
    let i = 0;
    while i < n {
      let b = rt_bit(i);
      if (c[3] / b) % 2 == 0 { c[1] = i; ctx_switch(&c[2], c[8 + i]); }
      i = i + 1;
    }
  }
  return 0;
}
"#;

/// Basalt managed runtime (heap + mark-sweep GC + Vec<String>), written in Flint
/// and linked into the binary — Basalt is embedded-managed (NOT no-GC like Flint).
/// Basalt managed runtime (heap + mark-sweep GC + Vec<String>), written in Flint
/// and linked into the binary — Basalt is embedded-managed (NOT no-GC like Flint).
/// Auto-GC: bs_alloc triggers bs_collect_stack() when the budget is exhausted;
/// the program registers live handles with bs_root_push/bs_root_pop.
pub const MANAGED_RT: &str = r#"
// Basalt managed runtime — the Nodule model compiled INTO the binary.
//
// Basalt is embedded-managed (not no-GC like Flint): every object is a node on a
// managed heap with a header (mark bit + type tag + next pointer). The heap and the
// mark-sweep collector below are written in Flint and linked into the SAME static
// image as the program — "the runtime is compiled into the binary".
//
// Fixed control block (page at BCTL):
//   c[0]=head  c[1]=since  c[2]=threshold(obj)  c[3]=live  c[4]=total
//   c[5]=bump base  c[6]=bump cursor  c[7]=bump end  c[8]=root count
//   c[16..]=root stack (explicit roots the program registers)
// Objects: word[0]=next, word[1]=header(mark|tag<<4), word[2]=size(words), word[3..]=payload

fn BCTL() -> i64 { return 805306368; }
fn OBJ_LO() -> i64 { return 1073741824; }
fn OBJ_HI() -> i64 { return 1090519040; }

fn bs_heap_init() -> i64 {
  syscall(9, 805306368, 4096, 3, 50, -1, 0);
  let base = syscall(9, OBJ_LO(), 16777216, 3, 50, -1, 0);
  let c: ref [i64; 512] = BCTL();
  c[0] = 0; c[1] = 0; c[2] = 4096; c[3] = 0; c[4] = 0;
  c[5] = base; c[6] = base; c[7] = OBJ_HI(); c[8] = 0; c[9] = 0; c[10] = 0;
  let f = 64; while f < 98 { c[f] = 0; f = f + 1; }
  return 0;
}
fn bs_set_threshold(n: i64) { let c: ref [i64; 512] = BCTL(); c[2] = n; }

// ---- explicit root stack (program registers live handles here) ----
fn bs_root_push(v: i64) { let c: ref [i64; 512] = BCTL(); let n = c[8]; c[16 + n] = v; c[8] = n + 1; }
fn bs_root_pop() { let c: ref [i64; 512] = BCTL(); if c[8] > 0 { c[8] = c[8] - 1; } }

// Segregated free list by size class (words 3..36). Heads live at c[64..98];
// a freed object's word[0] chains the free list for its class. This lets sweeps
// actually REUSE reclaimed space instead of only bumping forward.
fn bs_free_slot(words: i64) -> i64 { let idx = words - 3; if idx < 0 { return -1; } if idx >= 34 { return -1; } return 64 + idx; }
fn bs_free_push(addr: i64, words: i64) {
  let slot = bs_free_slot(words); if slot < 0 { return; }
  let c: ref [i64; 512] = BCTL();
  let h: ref [i64; 4] = addr; h[0] = c[slot]; c[slot] = addr;
}
fn bs_free_pop(words: i64) -> i64 {
  let slot = bs_free_slot(words); if slot < 0 { return 0; }
  let c: ref [i64; 512] = BCTL();
  let a = c[slot]; if a == 0 { return 0; }
  let h: ref [i64; 4] = a; c[slot] = h[0];
  return a;
}

fn bs_alloc(tag: i64, payload_words: i64) -> i64 {
  // automatic collection when the allocation budget is exhausted (safe: the new
  // object does not exist yet). Then try to reuse a swept block of this size class.
  if bs_should_collect() == 1 { bs_collect_stack(); }
  let c: ref [i64; 512] = BCTL();
  let words = payload_words + 3;
  let bytes = words * 8;
  let addr = bs_alloc_place(words, bytes);
  if addr == 0 { return 0; }
  let h: ref [i64; 4] = addr;
  h[0] = c[0]; h[1] = tag * 16; h[2] = words;
  c[0] = addr; c[3] = c[3] + 1; c[4] = c[4] + 1; c[1] = c[1] + 1;
  return addr;
}
// Pick an address: reuse a freed block of `words` if available, else bump-allocate.
fn bs_alloc_place(words: i64, bytes: i64) -> i64 {
  let reused = bs_free_pop(words);
  if reused != 0 { return reused; }
  let c: ref [i64; 512] = BCTL();
  let addr = c[6];
  if addr + bytes > c[7] { return 0; }
  c[6] = addr + bytes;
  return addr;
}

fn bs_get(obj: i64, i: i64) -> i64 { let h: ref [i64; 4] = obj + 24; return h[i]; }
fn bs_set(obj: i64, i: i64, v: i64) { let h: ref [i64; 4] = obj + 24; h[i] = v; }
fn bs_tag(obj: i64) -> i64 { let h: ref [i64; 4] = obj + 8; return h[0] / 16; }

fn bs_mark(obj: i64) { let h: ref [i64; 4] = obj + 8; h[0] = h[0] + 1; }
fn bs_is_marked(obj: i64) -> i64 { let h: ref [i64; 4] = obj + 8; if h[0] % 2 == 1 { return 1; } return 0; }
fn bs_clear_mark(obj: i64) { let h: ref [i64; 4] = obj + 8; if h[0] % 2 == 1 { h[0] = h[0] - 1; } }

fn bs_trace(obj: i64) {
  if obj == 0 { return; }
  if bs_is_marked(obj) == 1 { return; }
  bs_mark(obj);
  let size: ref [i64; 4] = obj + 16;
  let words = size[0];
  let i = 3;
  while i < words {
    let p = bs_get(obj, i - 3);
    if p >= OBJ_LO() { if p < OBJ_HI() { if p % 8 == 0 { bs_trace(p); } } }
    i = i + 1;
  }
}

fn bs_collect_roots(roots: i64, n: i64) {
  let r: ref [i64; 4] = roots;
  let i = 0;
  while i < n { bs_trace(r[i]); i = i + 1; }
  let c: ref [i64; 512] = BCTL();
  let prev = 0; let cur = c[0]; let live = 0; let newhead = -1; let freed = 0;
  while cur != 0 {
    let nx: ref [i64; 4] = cur;
    let next = nx[0];
    if bs_is_marked(cur) == 1 {
      bs_clear_mark(cur); live = live + 1;
      if newhead == -1 { newhead = cur; }
      if prev != 0 { let pw: ref [i64; 4] = prev; pw[0] = cur; }
      prev = cur;
    } else {
      // reclaim: push the block onto its size-class free list for reuse
      let sz: ref [i64; 4] = cur + 16;
      bs_free_push(cur, sz[0]);
      freed = freed + 1;
    }
    cur = next;
  }
  if prev != 0 { let pw: ref [i64; 4] = prev; pw[0] = 0; }
  if newhead == -1 { c[0] = 0; } else { c[0] = newhead; }
  c[3] = live; c[1] = 0; c[9] = c[9] + freed; c[10] = c[10] + 1;
  // NOTE: do NOT reset the bump cursor here — live (marked) objects still occupy
  // that space; resetting would overwrite them. Reclamation of bump space needs a
  // real free-list/compaction (future); unlinking keeps the heap consistent.
}
fn bs_collect_stack() { let c: ref [i64; 512] = BCTL(); bs_collect_roots(BCTL() + 128, c[8]); }
fn bs_gc() { bs_collect_stack(); }

fn bs_should_collect() -> i64 { let c: ref [i64; 512] = BCTL(); if c[1] >= c[2] { return 1; } return 0; }
fn bs_live() -> i64 { let c: ref [i64; 512] = BCTL(); return c[3]; }
fn bs_total() -> i64 { let c: ref [i64; 512] = BCTL(); return c[4]; }
fn bs_freed() -> i64 { let c: ref [i64; 512] = BCTL(); return c[9]; }
fn bs_gc_runs() -> i64 { let c: ref [i64; 512] = BCTL(); return c[10]; }


// ---------- managed Vec<i64> : payload [len][cap][data_ptr] ----------
// Object tags mirror `managed::tags` (the family's ONE tag table): VEC=0x56, STR=0x53.
// The freestanding header packs `tag*16` (+ mark bit), so bs_tag() recovers the same
// tag value the hosted Nodule heap uses — two GC instances, one object contract.
fn BS_VEC() -> i64 { return 86; }   // 0x56
fn BS_STR() -> i64 { return 83; }   // 0x53

fn bs_vec_new(cap: i64) -> i64 {
  let obj = bs_alloc(BS_VEC(), 3);
  if obj == 0 { return 0; }
  let pages = ((cap * 8 + 4095) / 4096) * 4096;
  let data = syscall(9, 0, pages, 3, 34, -1, 0);
  bs_set(obj, 0, 0); bs_set(obj, 1, cap); bs_set(obj, 2, data);
  return obj;
}
fn bs_vec_len(v: i64) -> i64 { return bs_get(v, 0); }
fn bs_vec_get(v: i64, i: i64) -> i64 { let d: ref [i64; 4] = bs_get(v, 2); return d[i]; }
fn bs_vec_set(v: i64, i: i64, x: i64) { let d: ref [i64; 4] = bs_get(v, 2); d[i] = x; }
fn bs_vec_push(v: i64, x: i64) {
  let len = bs_get(v, 0); let cap = bs_get(v, 1);
  if len >= cap {
    let ncap = cap * 2;
    let pages = ((ncap * 8 + 4095) / 4096) * 4096;
    let nd = syscall(9, 0, pages, 3, 34, -1, 0);
    let src: ref [i64; 4] = bs_get(v, 2);
    let dst: ref [i64; 4] = nd;
    let i = 0; while i < len { dst[i] = src[i]; i = i + 1; }
    let oldpages = ((cap * 8 + 4095) / 4096) * 4096;
    syscall(11, bs_get(v, 2), oldpages, 0, 0, 0, 0);
    bs_set(v, 1, ncap); bs_set(v, 2, nd);
  }
  bs_set(v, 0, len + 1);
  bs_vec_set(v, len, x);
}
fn bs_vec_sum(v: i64) -> i64 {
  let i = 0; let s = 0; let n = bs_vec_len(v);
  while i < n { s = s + bs_vec_get(v, i); i = i + 1; }
  return s;
}

// ---------- managed String (tag 2) : payload [len_bytes][cap][data_ptr] ----------
// Bytes are packed 8-per-i64-cell. len_bytes is the UTF-8 byte length.
fn bs_str_new(cap: i64) -> i64 {
  let obj = bs_alloc(BS_STR(), 3);
  if obj == 0 { return 0; }
  let c2 = cap; if c2 < 8 { c2 = 8; }
  let pages = ((c2 + 4095) / 4096) * 4096;
  let data = syscall(9, 0, pages, 3, 34, -1, 0);
  bs_set(obj, 0, 0); bs_set(obj, 1, c2); bs_set(obj, 2, data);
  return obj;
}
fn bs_pow256(n: i64) -> i64 { let r = 1; let i = 0; while i < n { r = r * 256; i = i + 1; } return r; }
fn bs_str_byte_len(s: i64) -> i64 { return bs_get(s, 0); }
fn bs_str_get_byte(s: i64, i: i64) -> i64 {
  let cell = i / 8; let off = i - cell * 8;
  let d: ref [i64; 4] = bs_get(s, 2);
  let pow = bs_pow256(off);
  let w = d[cell];
  return (w / pow) % 256;
}
fn bs_str_grow_if_needed(s: i64) {
  let len = bs_get(s, 0); let cap = bs_get(s, 1);
  if len < cap { return; }
  let ncap = cap * 2;
  let pages = ((ncap + 4095) / 4096) * 4096;
  let nd = syscall(9, 0, pages, 3, 34, -1, 0);
  let src: ref [i64; 4] = bs_get(s, 2);
  let dst: ref [i64; 4] = nd;
  let cells = (len + 7) / 8; let i = 0; while i < cells { dst[i] = src[i]; i = i + 1; }
  let oldpages = ((cap + 4095) / 4096) * 4096;
  syscall(11, bs_get(s, 2), oldpages, 0, 0, 0, 0);
  bs_set(s, 1, ncap); bs_set(s, 2, nd);
}
fn bs_str_push_byte(s: i64, b: i64) {
  bs_str_grow_if_needed(s);
  let len = bs_get(s, 0);
  let cell = len / 8; let off = len - cell * 8;
  let d: ref [i64; 4] = bs_get(s, 2);
  let pow = bs_pow256(off);
  let w = d[cell];
  let cur = (w / pow) % 256;
  let nw = w - cur * pow + b * pow;
  d[cell] = nw;
  bs_set(s, 0, len + 1);
}
fn bs_str_char_count(s: i64) -> i64 {
  let n = bs_str_byte_len(s); let i = 0; let cnt = 0;
  while i < n {
    let b = bs_str_get_byte(s, i);
    if b < 128 { cnt = cnt + 1; } else { if b >= 192 { cnt = cnt + 1; } }
    i = i + 1;
  }
  return cnt;
}
fn bs_str_append(a: i64, b: i64) {
  let n = bs_str_byte_len(b); let i = 0;
  while i < n { bs_str_push_byte(a, bs_str_get_byte(b, i)); i = i + 1; }
}
fn bs_str_eq(a: i64, b: i64) -> i64 {
  let na = bs_str_byte_len(a); let nb = bs_str_byte_len(b);
  if na != nb { return 0; }
  let i = 0;
  while i < na { if bs_str_get_byte(a, i) != bs_str_get_byte(b, i) { return 0; } i = i + 1; }
  return 1;
}
// lexicographic byte compare: -1 if a<b, 0 if equal, 1 if a>b
fn bs_str_cmp(a: i64, b: i64) -> i64 {
  let na = bs_str_byte_len(a); let nb = bs_str_byte_len(b);
  let n = na; if nb < n { n = nb; }
  let i = 0;
  while i < n {
    let ca = bs_str_get_byte(a, i); let cb = bs_str_get_byte(b, i);
    if ca < cb { return 0 - 1; }
    if ca > cb { return 1; }
    i = i + 1;
  }
  if na < nb { return 0 - 1; }
  if na > nb { return 1; }
  return 0;
}

// ---------- tag-dispatched surface (works for both Vec and String) ----------
fn bs_len(o: i64) -> i64 {
  if bs_tag(o) == BS_STR() { return bs_str_char_count(o); }
  return bs_vec_len(o);
}
fn bs_append(a: i64, b: i64) { if bs_tag(a) == BS_STR() { bs_str_append(a, b); } }
fn bs_eq(a: i64, b: i64) -> i64 { if bs_tag(a) == BS_STR() { return bs_str_eq(a, b); } return 0; }
fn bs_push(o: i64, x: i64) {
  if bs_tag(o) == BS_STR() { bs_str_push_byte(o, x); return; }
  bs_vec_push(o, x);
}
"#;

#[derive(Clone, Debug, PartialEq)]
enum Tk {
    Word(String), // identifier or keyword
    Int(i64),
    Op(String),  // multi/single-char operator or punctuation
    Str(String), // string literal (kept verbatim; boundary-only in Flint today)
}

fn tokenize(src: &str) -> Result<Vec<Tk>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    const OPS: &[&str] = &["==", "!=", "<=", ">=", ":=", "->", "+", "-", "*", "/", "%",
                           "<", ">", "=", "(", ")", "{", "}", "[", "]", ";", ",", ":", "&", ".", "|"];
    while i < b.len() {
        let c = b[i];
        if c == b'\n' { out.push(Tk::Op(";".into())); i += 1; continue; }
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c.is_ascii_digit() {
            let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; }
            out.push(Tk::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().map_err(|_| "basalt: bad int".to_string())?));
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            out.push(Tk::Word(core::str::from_utf8(&b[s..i]).unwrap().to_string()));
            continue;
        }
        if c == b'"' {
            let s = i; i += 1;
            while i < b.len() && b[i] != b'"' { if b[i] == b'\\' { i += 1; } i += 1; }
            i += 1;
            out.push(Tk::Str(core::str::from_utf8(&b[s..i]).unwrap().to_string()));
            continue;
        }
        let mut matched = None;
        for op in OPS { if b[i..].starts_with(op.as_bytes()) { matched = Some(*op); break; } }
        if let Some(op) = matched { out.push(Tk::Op(op.to_string())); i += op.len(); continue; }
        return Err(alloc::format!("basalt: unexpected byte 0x{:02x}", c));
    }
    Ok(out)
}

fn is_word(t: &Tk, w: &str) -> bool { matches!(t, Tk::Word(s) if s == w) }

/// Render tokens back to Flint source with minimal, correct spacing.
fn render(toks: &[Tk]) -> String {
    let mut out = String::new();
    let mut prev: Option<&Tk> = None;
    for t in toks {
        let s = match t {
            Tk::Word(s) => s.clone(),
            Tk::Int(v) => alloc::format!("{}", v),
            Tk::Str(s) => s.clone(),
            Tk::Op(s) => s.clone(),
        };
        if let Some(p) = prev {
            let pword = matches!(p, Tk::Word(_) | Tk::Int(_) | Tk::Str(_));
            let tword = matches!(t, Tk::Word(_) | Tk::Int(_) | Tk::Str(_));
            // space between two word-ish tokens; also after `,` and around binary ops
            let pop_after_comma = matches!(p, Tk::Op(o) if o == ",");
            if (pword && tword) || pop_after_comma { out.push(' '); }
        }
        out.push_str(&s);
        prev = Some(t);
    }
    out
}

/// Lower Basalt tokens to Flint tokens.
fn lower(toks: &[Tk]) -> Result<Vec<Tk>, String> { lower_mode(toks, false) }
/// `ssa_mode`: keep `recv.method(args)` intact so the shared SSA frontend (mini_ssa) can lower
/// method calls itself (it knows string/list methods). Otherwise rewrite to tag-dispatched runtime
/// helpers (bs_len/bs_vec_get/...) for the Flint backend.
fn lower_mode(toks: &[Tk], ssa_mode: bool) -> Result<Vec<Tk>, String> {
    let mut out: Vec<Tk> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        // func -> fn
        if is_word(&toks[i], "func") { out.push(Tk::Word("fn".into())); i += 1; continue; }
        // var x = ...  -> let x = ...
        if is_word(&toks[i], "var") {
            out.push(Tk::Word("let".into())); i += 1; continue;
        }
        // x := E  -> let x = E  (only when the token before 'x' starts a statement:
        // we conservatively require the following shape Ident ':=' )
        if let (Tk::Word(name), Tk::Op(op)) = (&toks[i], toks.get(i + 1).unwrap_or(&Tk::Op(String::new()))) {
            if op == ":=" {
                out.push(Tk::Word("let".into()));
                out.push(Tk::Word(name.clone()));
                out.push(Tk::Op("=".into()));
                i += 2;
                continue;
            }
        }
        // `go f()` -> `rt_go(faddr_of(f));`  (spawn a fiber; no args in v0)
        if is_word(&toks[i], "go") {
            // go Ident ( ) -> rt_go(faddr_of(Ident))
            if let (Tk::Word(fname), Some(Tk::Op(p))) = (toks.get(i + 1).unwrap_or(&Tk::Op(String::new())).clone(), toks.get(i + 2)) {
                if p == "(" {
                    out.push(Tk::Word("rt_go".into()));
                    out.push(Tk::Op("(".into()));
                    out.push(Tk::Word("faddr_of".into()));
                    out.push(Tk::Op("(".into()));
                    out.push(Tk::Word(fname));
                    out.push(Tk::Op(")".into()));
                    out.push(Tk::Op(")".into()));
                    out.push(Tk::Op(";".into()));
                    // skip: go Ident ( )  => i+4
                    let mut j = i + 3;
                    if matches!(toks.get(j), Some(Tk::Op(o)) if o == ")") { j += 1; }
                    i = j;
                    continue;
                }
            }
            // fall through if not the expected shape
        }
        // `vec(cap)` -> `bs_vec_new(cap)` ; `str(cap)` -> `bs_str_new(cap)`
        if is_word(&toks[i], "vec") {
            if matches!(toks.get(i + 1), Some(Tk::Op(o)) if o == "(") {
                out.push(Tk::Word("bs_vec_new".into()));
                i += 1;
                continue;
            }
        }
        if is_word(&toks[i], "str") {
            if matches!(toks.get(i + 1), Some(Tk::Op(o)) if o == "(") {
                out.push(Tk::Word("bs_str_new".into()));
                i += 1;
                continue;
            }
        }
        // method-call lowering: `recv . name ( args )` -> `name(recv, args)` (Flint backend only;
        // in SSA mode mini_ssa lowers methods directly so lists/strings keep their element type).
        if !ssa_mode {
        // handles Vec/String methods on the managed heap: push/len/get/set/sum.
        if let Tk::Word(m) = &toks[i] {
            if matches!(toks.get(i + 1), Some(Tk::Op(o)) if o == ".") {
                let method = match toks.get(i + 2) { Some(Tk::Word(w)) => w.clone(), _ => String::new() };
                if matches!(toks.get(i + 3), Some(Tk::Op(o)) if o == "(") {
                    let recv = m.clone();                    // receiver variable
                    // Methods dispatch on the receiver's tag where names overlap
                    // (Vec and String both have len/push/eq), else direct.
                    let (rt_name, has_recv_arg) = match method.as_str() {
                        "push" => ("bs_push", true),      // tag-dispatched (vec|str)
                        "len"  => ("bs_len", true),        // tag-dispatched
                        "eq"   => ("bs_eq", true),         // tag-dispatched
                        "cmp"  => ("bs_str_cmp", true),    // string lexicographic compare
                        "append" => ("bs_append", true),   // string append
                        "get"  => ("bs_vec_get", true),
                        "set"  => ("bs_vec_set", true),
                        "sum"  => ("bs_vec_sum", true),
                        "bytes" => ("bs_str_byte_len", true),
                        _ => ("", false),
                    };
                    if has_recv_arg {
                        out.push(Tk::Word(rt_name.into()));
                        out.push(Tk::Op("(".into()));
                        out.push(Tk::Word(recv));
                        // copy args up to the matching ')'
                        let mut j = i + 4;
                        if !matches!(toks.get(j), Some(Tk::Op(o)) if o == ")") {
                            out.push(Tk::Op(",".into()));
                        }
                        while j < toks.len() {
                            if matches!(toks.get(j), Some(Tk::Op(o)) if o == ")") { break; }
                            out.push(toks[j].clone()); j += 1;
                        }
                        out.push(Tk::Op(")".into()));
                        i = if matches!(toks.get(j), Some(Tk::Op(o)) if o == ")") { j + 1 } else { j };
                        continue;
                    }
                }
            }
        }
        } // end if !ssa_mode
        // for init; cond; post { body }  ->  { init ; while cond { body; post } }
        if is_word(&toks[i], "for") {
            i = lower_for(toks, i, &mut out, ssa_mode)?;
            continue;
        }
        out.push(toks[i].clone());
        i += 1;
    }
    Ok(out)
}

/// Consume a C-style for at `toks[for_idx]` and emit the equivalent while form.
/// Returns the index just past the for body's closing brace.
fn lower_for(toks: &[Tk], for_idx: usize, out: &mut Vec<Tk>, ssa_mode: bool) -> Result<usize, String> {
    let mut i = for_idx + 1;
    // collect header segments split on top-level ';' until '{'
    let mut segs: Vec<Vec<Tk>> = alloc::vec![Vec::new()];
    let mut depth = 0i32;
    while i < toks.len() {
        match &toks[i] {
            Tk::Op(o) if o == "{" && depth == 0 => { i += 1; break; }
            Tk::Op(o) if o == ";" && depth == 0 => { segs.push(Vec::new()); }
            t => { segs.last_mut().unwrap().push(t.clone()); }
        }
        if let Tk::Op(o) = &toks[i] { if o == "(" || o == "[" { depth += 1; } if o == ")" || o == "]" { depth -= 1; } }
        i += 1;
    }
    if segs.len() != 3 { return Err("basalt: for-header must be `init; cond; post`".into()); }
    // body tokens: from i (after '{') to matching '}'
    let body_start = i;
    let mut d = 1i32;
    while i < toks.len() {
        if let Tk::Op(o) = &toks[i] {
            if o == "{" { d += 1; }
            if o == "}" { d -= 1; if d == 0 { break; } }
        }
        i += 1;
    }
    let body_end = i; // at matching '}'
    let after = i + 1;

    // emit: <init> ; while cond { <body with continue -> post;continue> post }
    // (Flint has no bare block statement, so we inline the init before the loop;
    //  the loop variable stays in function scope, which is fine for v0.)
    out.extend(lower_mode(&segs[0], ssa_mode)?);
    out.push(Tk::Op(";".into()));
    out.push(Tk::Word("while".into()));
    out.extend(segs[1].clone());
    out.push(Tk::Op("{".into()));
    // Rewrite `continue` that belongs to THIS loop into `post ; continue`, so the
    // increment (post) still runs (otherwise the while-loop spins forever). Continues
    // inside a NESTED for/while are left alone (they target the inner loop).
    let body = lower_mode(&toks[body_start..body_end], ssa_mode)?;   // recursively lower nested for/:= etc.
    let body: &[Tk] = &body;
    let post = lower_mode(&segs[2], ssa_mode)?;
    let mut loop_depth = 0i32;      // nested for/while count
    let mut brace = 0i32;
    let mut k = 0usize;
    while k < body.len() {
        match &body[k] {
            Tk::Word(w) if w == "for" || w == "while" => { loop_depth += 1; }
            Tk::Op(o) if o == "{" => { brace += 1; }
            Tk::Op(o) if o == "}" => { brace -= 1; if brace == 0 && loop_depth > 0 { /* exiting nested loop's body? approximate */ } }
            Tk::Word(w) if w == "continue" && loop_depth == 0 => {
                out.extend(post.iter().cloned());
                out.push(Tk::Op(";".into()));
                out.push(Tk::Word("continue".into()));
                k += 1;
                continue;
            }
            _ => {}
        }
        out.push(body[k].clone());
        k += 1;
    }
    out.push(Tk::Op(";".into()));                 // separate body from post
    out.extend(post.iter().cloned());
    out.push(Tk::Op("}".into()));
    Ok(after)
}

/// Collapse redundant `;` introduced by newline handling: remove `;` right after
/// `{`, before `}`, `;` before `else`/`while`(loop header), collapse `;;`, and
/// drop `;` after a `)` that opens a block-less construct is left alone.
fn clean_semis(toks: Vec<Tk>) -> Vec<Tk> {
    let mut out: Vec<Tk> = Vec::new();
    for t in toks {
        if let Tk::Op(o) = &t {
            if o == ";" {
                // skip if previous is '{', ';', ';' or an operator needing continuation
                if let Some(prev) = out.last() {
                    match prev {
                        Tk::Op(p) if p == "{" || p == ";" => continue,
                        Tk::Word(w) if w == "else" || w == "while" || w == "for" || w == "if" => continue,
                        _ => {}
                    }
                } else { continue; }
            }
            if o == "}" {
                // drop a trailing ';' before '}'
                if let Some(Tk::Op(p)) = out.last() { if p == ";" { out.pop(); } }
            }
        }
        out.push(t);
    }
    out
}

/// Insert `;` statement separators where Flint requires them, since Basalt's
/// brace-and-newline rules are looser. Heuristic: before `}` if the prior token
/// ends a statement; and before a statement keyword/`let` when the prior token
/// also ends a statement (prevents `let a=0 let b=0`).
fn normalize_semis(toks: Vec<Tk>) -> Vec<Tk> {
    let ends_stmt = |t: &Tk| match t {
        Tk::Word(_) | Tk::Int(_) | Tk::Str(_) => true,
        Tk::Op(o) => o == ")" || o == "]" || o == "}",
    };
    let starts_stmt = |t: &Tk| matches!(t, Tk::Word(w) if w != "else" && w != "while");
    let mut out: Vec<Tk> = Vec::new();
    // Track struct field-list braces: inside a `struct {...}` body, statements are
    // `field: type,` — no `;` before the closing `}`.
    let mut struct_pending = false;   // saw `struct`, awaiting its '{'
    let mut struct_depth = 0i32;      // >0 while inside a struct's field braces
    for (idx, t) in toks.iter().cloned().enumerate() {
        if matches!(&t, Tk::Word(w) if w == "struct") { struct_pending = true; }
        if let Tk::Op(o) = &t {
            if o == "{" {
                if struct_pending { struct_depth += 1; struct_pending = false; }
            } else if o == "}" {
                let in_struct = struct_depth > 0;
                if in_struct { struct_depth -= 1; }
                // Terminate the statement right before '}' — EXCEPT in a struct field list.
                if !in_struct {
                    if let Some(prev) = out.last() { if ends_stmt(prev) { out.push(Tk::Op(";".into())); } }
                } else {
                    // drop a stray trailing ',' before the struct's closing '}'
                    if let Some(Tk::Op(p)) = out.last() { if p == "," { out.pop(); } }
                }
            }
        }
        if starts_stmt(&t) {
            if let Some(prev) = out.last() {
                // only add ';' if previous ends a statement AND is not an operator/block
                if ends_stmt(prev) && !matches!(prev, Tk::Word(w) if w == "let" || w == "return" || w == "else") {
                    let need = match (&t, prev) {
                        (Tk::Word(w2), _) if ["while","return","if","let","for","break","continue","defer"].contains(&w2.as_str()) => true,
                        _ => false,
                    };
                    if need { out.push(Tk::Op(";".into())); }
                }
            }
        }
        out.push(t);
        let _ = idx;
    }
    // drop ';' that directly follows a '}' (Flint: no trailing ';' after a block)
    let mut cleaned: Vec<Tk> = Vec::new();
    for t in out {
        if let Tk::Op(o) = &t {
            if o == ";" {
                if let Some(Tk::Op(p)) = cleaned.last() { if p == "}" { continue; } }
            }
        }
        cleaned.push(t);
    }
    cleaned
}

/// Full Basalt -> Flint lowering including the runtime prelude.
/// Expand Basalt string literals into zero-arg builder functions. Each literal
/// `"abc"` becomes a call to a generated `fn __bslitN() -> i64` that builds a managed
/// string (bs_str_new + one bs_str_push_byte per byte) and returns its handle. This gives
/// real `"literal"` support in Basalt on top of the managed string runtime.
fn expand_string_literals(toks: &[Tk]) -> Result<Vec<Tk>, String> {
    let mut defs: Vec<Tk> = Vec::new();   // prepended fn definitions
    let mut out: Vec<Tk> = Vec::new();
    let mut n = 0usize;
    for t in toks {
        if let Tk::Str(raw) = t {
            // strip surrounding quotes; process simple backslash escapes
            let inner = raw.trim_matches('"');
            let bytes = unescape_bytes(inner);
            let fname = alloc::format!("__bslit{}", n); n += 1;
            // fn __bslitN() -> i64 { let s = bs_str_new(cap); bs_str_push_byte(s,b); ...; return s; }
            let mut f: Vec<Tk> = Vec::new();
            fn w(f: &mut Vec<Tk>, x: &str) { f.push(Tk::Word(x.into())); }
            fn o(f: &mut Vec<Tk>, x: &str) { f.push(Tk::Op(x.into())); }
            w(&mut f, "fn"); w(&mut f, &fname); o(&mut f, "("); o(&mut f, ")"); o(&mut f, "->"); w(&mut f, "i64"); o(&mut f, "{");
            w(&mut f, "let"); w(&mut f, "__s"); o(&mut f, "="); w(&mut f, "bs_str_new"); o(&mut f, "("); f.push(Tk::Int((bytes.len() as i64) + 1)); o(&mut f, ")"); o(&mut f, ";");
            for b in &bytes { w(&mut f, "bs_str_push_byte"); o(&mut f, "("); w(&mut f, "__s"); o(&mut f, ","); f.push(Tk::Int(*b as i64)); o(&mut f, ")"); o(&mut f, ";"); }
            w(&mut f, "return"); w(&mut f, "__s"); o(&mut f, ";"); o(&mut f, "}");
            defs.extend(f);
            // replace the literal token with a call __bslitN()
            out.push(Tk::Word(fname));
            out.push(Tk::Op("(".into()));
            out.push(Tk::Op(")".into()));
            continue;
        }
        out.push(t.clone());
    }
    if defs.is_empty() { return Ok(out); }
    let mut result = defs;
    result.extend(out);
    Ok(result)
}

fn unescape_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let c = b[i + 1];
            out.push(match c { b'n' => b'\n', b't' => b'\t', b'r' => b'\r', b'0' => 0, other => other });
            i += 2;
        } else { out.push(b[i]); i += 1; }
    }
    out
}

/// Expand Basalt `const NAME = EXPR` and `enum Name { A, B, C }` into Flint constant
/// functions `fn NAME() -> i64 { return EXPR; }` (and, for enums, `fn A() -> i64 { return k; }`
/// plus a `Name.CASE` -> `CASE()` rewrite). References to a constant/enum name in
/// expressions are rewritten to a zero-arg call.
///
/// Enum case values: a 0-based auto-increment, or `A = 5` explicit (continues from there).
/// `Name.CASE` and bare `CASE` both resolve to the constant fn.
fn expand_const_enum(toks: &[Tk]) -> Result<Vec<Tk>, String> {
    use alloc::collections::BTreeMap;
    use alloc::vec::Vec;
    // name -> the value-expression tokens (rendered later as a `fn name() -> i64 { return .. }`)
    let mut consts: BTreeMap<String, Vec<Tk>> = BTreeMap::new();
    // enum type name -> list of (case, value)
    let mut out_defs: Vec<(String, Vec<Tk>)> = Vec::new(); // (fn name, body tokens)
    let mut i = 0usize;
    // First pass: collect `const` and `enum`, produce their fn defs, skip their tokens.
    let mut body: Vec<Tk> = Vec::new();
    while i < toks.len() {
        // const NAME = EXPR   (EXPR ends at ';' or before a top-level 'func'/newline-as-';')
        if is_word(&toks[i], "const") {
            let name = match toks.get(i + 1) { Some(Tk::Word(n)) => n.clone(), _ => return Err("const: expected name".into()) };
            // skip optional type: `const N int = ...` not supported; expect '='
            let mut j = i + 2;
            if matches!(toks.get(j), Some(Tk::Op(o)) if o == "=") { j += 1; } else { return Err("const: expected '='".into()); }
            let mut expr: Vec<Tk> = Vec::new();
            while j < toks.len() && !matches!(toks.get(j), Some(Tk::Op(o)) if o == ";") { expr.push(toks[j].clone()); j += 1; }
            if matches!(toks.get(j), Some(Tk::Op(o)) if o == ";") { j += 1; }
            consts.insert(name.clone(), expr.clone());
            out_defs.push((name, expr));
            i = j;
            continue;
        }
        // enum Name { A, B = 3, C }
        if is_word(&toks[i], "enum") {
            let _type = match toks.get(i + 1) { Some(Tk::Word(n)) => n.clone(), _ => return Err("enum: expected name".into()) };
            let mut j = i + 2;
            if !matches!(toks.get(j), Some(Tk::Op(o)) if o == "{") { return Err("enum: expected '{'".into()); }
            j += 1;
            let mut next_val: i64 = 0;
            while j < toks.len() && !matches!(toks.get(j), Some(Tk::Op(o)) if o == "}") {
                let case = match toks.get(j) { Some(Tk::Word(c)) => c.clone(), _ => return Err("enum: expected case name".into()) };
                j += 1;
                let val = if matches!(toks.get(j), Some(Tk::Op(o)) if o == "=") {
                    j += 1;
                    let v = match toks.get(j) { Some(Tk::Int(n)) => *n, _ => return Err("enum: case value must be an integer".into()) };
                    j += 1; v
                } else { next_val };
                next_val = val + 1;
                consts.insert(case.clone(), alloc::vec![Tk::Int(val)]);
                out_defs.push((case, alloc::vec![Tk::Int(val)]));
                if matches!(toks.get(j), Some(Tk::Op(o)) if o == ",") { j += 1; }
            }
            j += 1; // '}'
            if matches!(toks.get(j), Some(Tk::Op(o)) if o == ";") { j += 1; }
            i = j;
            continue;
        }
        body.push(toks[i].clone());
        i += 1;
    }
    // Second pass: rewrite references. `Type.CASE` -> `CASE()` ; bare `NAME` (a known const)
    // -> `NAME()` (unless already followed by '(' or preceded by 'fn'/'let'/'func').
    let mut rewritten: Vec<Tk> = Vec::new();
    let mut k = 0usize;
    while k < body.len() {
        // Type.CASE pattern
        if let (Tk::Word(a), Some(Tk::Op(dot)), Some(Tk::Word(c))) = (&body[k], body.get(k + 1), body.get(k + 2)) {
            if dot == "." && consts.contains_key(c) {
                rewritten.push(Tk::Word(c.clone()));
                rewritten.push(Tk::Op("(".into()));
                rewritten.push(Tk::Op(")".into()));
                k += 3;
                continue;
            }
            let _ = a;
        }
        if let Tk::Word(w) = &body[k] {
            // Rewrite known constant names to calls, unless it's a declaration target
            // (preceded by fn/func/let/var) or already a call NAME(.
            let prev_decl = matches!(rewritten.last(), Some(Tk::Word(p)) if p == "fn" || p == "func" || p == "let" || p == "var");
            let already_call = matches!(body.get(k + 1), Some(Tk::Op(o)) if o == "(");
            if consts.contains_key(w) && !prev_decl && !already_call {
                // don't rewrite when defining: `fn NAME(` handled by prev_decl? 'fn' then NAME.
                rewritten.push(Tk::Word(w.clone()));
                rewritten.push(Tk::Op("(".into()));
                rewritten.push(Tk::Op(")".into()));
                k += 1;
                continue;
            }
        }
        rewritten.push(body[k].clone());
        k += 1;
    }
    // Prepend the constant fn definitions: `fn NAME() -> i64 { return EXPR ; }`
    let mut result: Vec<Tk> = Vec::new();
    for (name, expr) in out_defs {
        result.push(Tk::Word("fn".into()));
        result.push(Tk::Word(name));
        result.push(Tk::Op("(".into())); result.push(Tk::Op(")".into()));
        result.push(Tk::Op("->".into()));
        result.push(Tk::Word("i64".into()));
        result.push(Tk::Op("{".into()));
        result.push(Tk::Word("return".into()));
        result.extend(expr);
        result.push(Tk::Op(";".into()));
        result.push(Tk::Op("}".into()));
    }
    result.extend(rewritten);
    Ok(result)
}

pub fn to_flint(src: &str) -> Result<String, String> {
    let toks = tokenize(src)?;
    let toks = expand_const_enum(&toks)?;
    let toks = expand_string_literals(&toks)?;
    let lowered = normalize_semis(clean_semis(lower(&toks)?));
    let mut out = String::new();
    out.push_str(RUNTIME_PRELUDE);
    out.push_str(MANAGED_RT);
    out.push('\n');
    out.push_str(&render(&lowered));
    if !out.ends_with('\n') { out.push('\n'); }
    Ok(out)
}

/// Lower the **IR-compatible subset** of Basalt (func/let/var/while/if/return,
/// arithmetic, comparisons, calls, print) to the `mini` IR language, so a Basalt
/// program can run on the shared int63 tagged-value JIT/interpreter — the SAME
/// engine the compiled frontends use — instead of only the Flint AOT backend.
///
/// This is deliberately the subset that the IR VM expresses (no structs/refs/arrays:
/// those still go through the Flint backend). `print(x)` is the sink; C-style `for`
/// is desugared; `func`->`func` (same keyword in the IR language).
pub fn to_ir_src(src: &str) -> Result<String, String> {
    // Reuse the token-level lowering (func/var/:=/for), but WITHOUT the runtime
    // prelude (the IR has its own services).
    let toks = tokenize(src)?;
    // Reject managed-container constructs BEFORE lowering (lower() rewrites vec->bs_vec_new,
    // which the IR tier cannot resolve). These go through the Flint backend instead.
    for t in &toks {
        if let Tk::Word(w) = t {
            if w == "vec" || w == "str" { return Err(alloc::format!("basalt->ir: `{}` needs the Flint backend (--basalt)", w)); }
        }
    }
    let lowered = normalize_semis(clean_semis(lower_mode(&toks, true)?));
    // The IR mini-language uses `print` already; `func` is its keyword too, so the
    // rendered text is directly consumable. Reject constructs the IR can't express.
    for t in &lowered {
        if let Tk::Word(w) = t {
            if w == "struct" || w == "ref" || w == "import" || w == "export" || w == "defer"
               || w == "vec" || w == "str" {
                return Err(alloc::format!("basalt->ir: `{}` not supported on the IR tier (use the Flint backend: --basalt)", w));
            }
        }
    }
    Ok(render(&lowered))
}

/// The **go-like language is Basalt**: this is its IR-tier frontend. It lowers Basalt
/// source into the shared mini-IR (dropping `-> T` return annotations, which the untyped
/// IR has no notion of) and compiles it straight to the canonical SSA `ssa::Program` — so a Basalt program
/// runs on the SAME EarthVm JIT/interpreter as every other family language. Constructs the
/// IR can't yet express (structs/refs/arrays/vec/str) are routed to the Flint backend
/// (`--basalt`) by the caller when this returns `Err`.
/// Build the language-independent ABI surface for **Gorn** (the Go-like core language). Gorn lowers
/// to Flint source, so we parse that and reuse the shared surface builder — giving Gorn the same ABI
/// descriptor (version / @size / by-value / ownership) as the other core languages. A function named
/// `export_*` is exported (the prefix is stripped in the ABI name, e.g. `export_add` -> `add`).
pub fn abi_surface(src: &str) -> Result<crate::library::AbiSurface, String> {
    let flint = to_flint(src)?;
    let prog = crate::frontend::parse(&flint)?;
    // Start from any `export fn`s that survived lowering, then add the `export_*` convention.
    let mut surface = crate::library::surface_from_flint(&prog);
    for f in &prog.funcs {
        let Some(name) = f.name.strip_prefix("export_") else { continue };
        if surface.exports.iter().any(|e| e.name == name) { continue; }
        let mut params = alloc::vec::Vec::new();
        let mut refs = alloc::vec::Vec::new();
        for (pn, pt) in &f.params {
            let is_ref = pt.trim().starts_with("ref ");
            params.push((pn.clone(), crate::library::type_text_to_shared(pt, &surface.types).unwrap_or(crate::types::Type::I64)));
            refs.push(is_ref);
        }
        let ret = crate::library::type_text_to_shared(&f.ret_ty, &surface.types).unwrap_or(crate::types::Type::I64);
        let ret_ref = f.ret_ty.trim().starts_with("ref ");
        surface.exports.push(crate::library::AbiExport { name: name.to_string(), params, ret, param_refs: refs, ret_ref });
    }
    Ok(surface)
}

pub fn to_ssa(src: &str) -> Result<crate::ssa::Program, String> {
    let wrapped = if has_fn(src) { alloc::string::String::from(src) }
        else { alloc::format!("func main() {{\n{}\n}}", src) };
    let ir_src = to_ir_src(&wrapped)?;
    let untyped = strip_return_types(&ir_src);
    crate::mini_ssa::compile_program(&untyped, &crate::mini_ssa::Dialect { print_kw: "print" })
}

fn has_fn(src: &str) -> bool {
    src.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| w == "func" || w == "fn")
}

/// Remove `-> Type` annotations (the IR mini-language has untyped functions).
fn strip_return_types(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '-' && i + 1 < chars.len() && chars[i + 1] == '>' {
            i += 2;
            while i < chars.len() && chars[i] == ' ' { i += 1; }
            // skip a bracketed type `[i64; 3]` or a single identifier-ish type token
            if i < chars.len() && chars[i] == '[' {
                while i < chars.len() && chars[i] != ']' { i += 1; }
                if i < chars.len() { i += 1; }
            } else {
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') { i += 1; }
            }
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ir_subset_runs_on_shared_jit() {
        // A Basalt program in the IR subset lowers to the mini IR language and runs on
        // the shared int63 JIT/interpreter (not the Flint AOT path).
        // Basalt lowers straight to SSA (go-like text -> mini_ssa); no stack IR.
        let ssa = to_ssa("func main() -> i64 { var s = 0 for i := 0; i < 5; i = i + 1 { s = s + i } print(s) return s }").unwrap();
        assert_eq!(crate::ssa::Interp::run_program(&ssa).unwrap(), alloc::vec!["10".to_string()]);
    }

    #[test]
    fn ir_tier_rejects_managed_containers() {
        // vec()/str() belong to the Flint backend; the IR tier must refuse them rather
        // than silently miscompile.
        assert!(to_ir_src("func main() -> i64 { let v = vec(4) return 0 }").is_err());
        assert!(to_ir_src("func main() -> i64 { let s = str(8) return 0 }").is_err());
        // plain arithmetic still lowers fine
        assert!(to_ir_src("func main() -> i64 { let x = 1 + 2 return x }").is_ok());
    }

    #[test]
    fn lowers_func_var_calls() {
        let f = to_flint("func add(a: i64, b: i64) -> i64 { return a + b }").unwrap();
        let compact: String = f.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(compact.contains("fnadd(a:i64,b:i64)->i64"), "got: {}", f);
        assert!(f.contains("return") && f.contains("a+b") || f.contains("a + b"));
        assert!(f.contains("rt_arena_new"));
        let v = to_flint("func main() -> i64 { var x = 3 return x }").unwrap();
        let cv: String = v.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(cv.contains("letx=3"), "got: {}", v);
    }

    #[test]
    fn lowers_short_decl() {
        let f = to_flint("func main() -> i64 { x := 5 return x }").unwrap();
        let cf: String = f.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(cf.contains("letx=5"), "got: {}", f);
    }

    #[test]
    fn lowers_c_style_for() {
        let f = to_flint("func main() -> i64 { var s = 0 for i := 0; i < 5; i = i + 1 { s = s + i } return s }").unwrap();
        let cf: String = f.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(cf.contains("leti=0"), "got: {}", f);
        assert!(cf.contains("whilei<5"), "got: {}", f);
    }

    #[test]
    fn lowered_output_parses_as_flint() {
        let f = to_flint("func main() -> i64 { var s = 0 for i := 0; i < 5; i = i + 1 { s = s + i } return s }").unwrap();
        crate::frontend::parse(&f).expect("lowered Basalt must parse as Flint");
    }
}
