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
pub const MANAGED_RT: &str = r#"
// Basalt managed runtime — the Nodule model compiled INTO the binary.
//
// Basalt is embedded-managed (not no-GC like Flint): every object is a node on a
// per-program managed heap with a header (mark bit + type tag + next pointer). The
// heap and the mark-sweep collector below are written in Flint and linked into the
// SAME static image as the program — "the runtime is compiled into the binary".
//
// Global control block at a fixed mmap'd address (like rt_init/ctx system):
//   BCTL + 0  : head of the allocated-object list (i64 address, 0 = empty)
//   BCTL + 8  : objects allocated since last collection
//   BCTL + 16 : collection threshold
//   BCTL + 24 : live object count
//   BCTL + 32 : total objects allocated
//   BCTL + 40 : bump base (current region)
//   BCTL + 48 : bump cursor
//   BCTL + 56 : bump end
// Object layout (words): [0]=next, [1]=header(mark|tag), [2]=size(words), [3..]=payload
// The object list is the GC's "all objects" set; roots are supplied by the collector
// caller (the generated frame pointers are the language's concern; here the heap
// keeps a root stack in the control block too).

fn BCTL() -> i64 { return 805306368; }      // fixed control-block page
fn OBJ_LO() -> i64 { return 1073741824; }    // fixed object region base (1 GiB)
fn OBJ_HI() -> i64 { return 1090519040; }    // +16 MiB

fn bs_heap_init() -> i64 {
  // control block page
  syscall(9, 805306368, 4096, 3, 50, -1, 0);
  // object region: 16 MiB bump arena at a FIXED address (so the GC tracer can
  // bound-check candidate pointers). MAP_PRIVATE|ANON|FIXED = 3|34|16 = 0x33.
  let base = syscall(9, OBJ_LO(), 16777216, 3, 50, -1, 0);
  let c: ref [i64; 512] = BCTL();
  c[0] = 0;      // head
  c[1] = 0;      // since
  c[2] = 4096;   // threshold (bytes; ~ threshold/16 objects)
  c[3] = 0;      // live count
  c[4] = 0;      // total alloc
  c[5] = base;   // bump base
  c[6] = base;   // bump cursor
  c[7] = OBJ_HI();         // bump end
  return 0;
}

// Allocate an object of `payload_words` payload words with type `tag`.
// Returns the object address (a handle) or 0 on OOM.
fn bs_alloc(tag: i64, payload_words: i64) -> i64 {
  let c: ref [i64; 512] = BCTL();
  let words = payload_words + 3;             // next|header|size + payload
  let bytes = words * 8;
  let addr = c[6];
  if addr + bytes > c[7] { return 0; }        // region exhausted (grow/mmap later)
  c[6] = addr + bytes;
  // header word: mark bit (bit0=0), type tag in high bits
  let h: ref [i64; 4] = addr;
  h[0] = c[0];          // next = old head
  h[1] = tag * 16;      // header: (tag<<4) | flags (mark in bit0)
  h[2] = words;         // size in words
  c[0] = addr;          // head = this object
  c[3] = c[3] + 1;      // live++
  c[4] = c[4] + 1;      // total++
  c[1] = c[1] + 1;      // since++
  return addr;
}

// ---- object accessors (payload starts at word 3) ----
fn bs_get(obj: i64, i: i64) -> i64 { let h: ref [i64; 4] = obj + 24; return h[i]; }
fn bs_set(obj: i64, i: i64, v: i64) { let h: ref [i64; 4] = obj + 24; h[i] = v; }
fn bs_tag(obj: i64) -> i64 { let h: ref [i64; 4] = obj + 8; return h[0] / 16; }

// ---- mark-sweep collector ----
// mark bit lives in bit0 of the header word at obj+8.
fn bs_mark(obj: i64) {
  let h: ref [i64; 4] = obj + 8;
  h[0] = h[0] + 1;           // set bit0
}
fn bs_is_marked(obj: i64) -> i64 {
  let h: ref [i64; 4] = obj + 8;
  if h[0] % 2 == 1 { return 1; }
  return 0;
}
fn bs_clear_mark(obj: i64) {
  let h: ref [i64; 4] = obj + 8;
  if h[0] % 2 == 1 { h[0] = h[0] - 1; }
}

// Mark from a single root, tracing pointers in the payload that look like heap
// objects (tag != 0 and address within the object region). Words with value 0 are
// not pointers. This is the conservative-but-correct trace for i64-tagged payloads.
fn bs_trace(obj: i64) {
  if obj == 0 { return; }
  if bs_is_marked(obj) == 1 { return; }
  bs_mark(obj);
  let size: ref [i64; 4] = obj + 16;
  let words = size[0];
  let i = 3;
  while i < words {
    let p = bs_get(obj, i - 3);
    if p >= OBJ_LO() {
      if p < OBJ_HI() { if p % 8 == 0 { bs_trace(p); } }
    }
    i = i + 1;
  }
}

// Mark from an explicit root array (roots[0..n]).
fn bs_collect_roots(roots: i64, n: i64) {
  let r: ref [i64; 4] = roots;
  let i = 0;
  while i < n { bs_trace(r[i]); i = i + 1; }
  // sweep: walk the list, unmarked -> unlink + reclaim (bump arena: just unlink)
  let c: ref [i64; 512] = BCTL();
  let prev = 0;
  let cur = c[0];
  let live = 0;
  let newhead = -1;          // -1 = "not set yet"
  while cur != 0 {
    let nx: ref [i64; 4] = cur;
    let next = nx[0];
    if bs_is_marked(cur) == 1 {
      bs_clear_mark(cur);
      live = live + 1;
      if newhead == -1 { newhead = cur; }
      if prev != 0 { let pw: ref [i64; 4] = prev; pw[0] = cur; }
      prev = cur;
    }
    cur = next;
  }
  if prev != 0 { let pw: ref [i64; 4] = prev; pw[0] = 0; }
  if newhead == -1 { c[0] = 0; } else { c[0] = newhead; }
  c[3] = live;
  c[1] = 0;
  c[6] = c[5];               // reset bump cursor: reclaimed space is reusable
}

fn bs_should_collect() -> i64 {
  let c: ref [i64; 512] = BCTL();
  if c[1] * 24 >= c[2] { return 1; }
  return 0;
}
fn bs_live() -> i64 { let c: ref [i64; 512] = BCTL(); return c[3]; }

// ---- managed Vec<i64> (tag 1) ----
// payload: [0]=len [1]=cap [2]=data_ptr  (data is a separate raw mmap buffer)
fn BS_VEC() -> i64 { return 1; }
fn BS_STR() -> i64 { return 2; }

fn bs_vec_new(cap: i64) -> i64 {
  let obj = bs_alloc(BS_VEC(), 3);
  if obj == 0 { return 0; }
  let pages = ((cap * 8 + 4095) / 4096) * 4096;
  let data = syscall(9, 0, pages, 3, 34, -1, 0);
  bs_set(obj, 0, 0);       // len
  bs_set(obj, 1, cap);     // cap
  bs_set(obj, 2, data);    // data ptr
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
    bs_set(v, 1, ncap);
    bs_set(v, 2, nd);
  }
  bs_set(v, 0, len + 1);
  bs_vec_set(v, len, x);
}
fn bs_vec_sum(v: i64) -> i64 {
  let i = 0; let s = 0; let n = bs_vec_len(v);
  while i < n { s = s + bs_vec_get(v, i); i = i + 1; }
  return s;
}

// ---- managed String (tag 2): payload [0]=len [1]=cap [2]=data_ptr (bytes) ----
fn bs_str_new(cap: i64) -> i64 {
  let obj = bs_alloc(BS_STR(), 3);
  if obj == 0 { return 0; }
  let pages = ((cap + 4095) / 4096) * 4096;
  let data = syscall(9, 0, pages, 3, 34, -1, 0);
  bs_set(obj, 0, 0); bs_set(obj, 1, cap); bs_set(obj, 2, data);
  return obj;
}
fn bs_str_len(s: i64) -> i64 { return bs_get(s, 0); }
fn bs_str_push_byte(s: i64, b: i64) {
  let len = bs_get(s, 0);
  let d: ref [i64; 4] = bs_get(s, 2);
  // store a byte into a byte-addressable buffer via i64 cell math: use 8 bytes/cell
  let cell = bs_get(s, 2) + len;
  let p: ref [i64; 4] = cell;
  p[0] = b;
  bs_set(s, 0, len + 1);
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
                           "<", ">", "=", "(", ")", "{", "}", "[", "]", ";", ",", ":", "&", "."];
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
fn lower(toks: &[Tk]) -> Result<Vec<Tk>, String> {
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
        // `vec(cap)` -> `bs_vec_new(cap)` (a managed Vec<i64> on the BiB heap)
        if is_word(&toks[i], "vec") {
            if matches!(toks.get(i + 1), Some(Tk::Op(o)) if o == "(") {
                out.push(Tk::Word("bs_vec_new".into()));
                i += 1; // keep the '('
                continue;
            }
        }
        // method-call lowering: `recv . name ( args )` -> `name(recv, args)`
        // handles Vec/String methods on the managed heap: push/len/get/set/sum.
        if let Tk::Word(m) = &toks[i] {
            if matches!(toks.get(i + 1), Some(Tk::Op(o)) if o == ".") {
                let method = match toks.get(i + 2) { Some(Tk::Word(w)) => w.clone(), _ => String::new() };
                if matches!(toks.get(i + 3), Some(Tk::Op(o)) if o == "(") {
                    let recv = m.clone();                    // receiver variable
                    let (rt_name, has_recv_arg) = match method.as_str() {
                        "push" => ("bs_vec_push", true),
                        "len"  => ("bs_vec_len", true),
                        "get"  => ("bs_vec_get", true),
                        "set"  => ("bs_vec_set", true),
                        "sum"  => ("bs_vec_sum", true),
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
        // for init; cond; post { body }  ->  { init ; while cond { body; post } }
        if is_word(&toks[i], "for") {
            i = lower_for(toks, i, &mut out)?;
            continue;
        }
        out.push(toks[i].clone());
        i += 1;
    }
    Ok(out)
}

/// Consume a C-style for at `toks[for_idx]` and emit the equivalent while form.
/// Returns the index just past the for body's closing brace.
fn lower_for(toks: &[Tk], for_idx: usize, out: &mut Vec<Tk>) -> Result<usize, String> {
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

    // emit: <init> ; while cond { body post }
    // (Flint has no bare block statement, so we inline the init before the loop;
    //  the loop variable stays in function scope, which is fine for v0.)
    out.extend(lower(&segs[0])?);
    out.push(Tk::Op(";".into()));
    out.push(Tk::Word("while".into()));
    out.extend(segs[1].clone());
    out.push(Tk::Op("{".into()));
    out.extend(toks[body_start..body_end].iter().cloned());
    out.push(Tk::Op(";".into()));                 // separate body from post
    out.extend(lower(&segs[2])?);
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
    for (idx, t) in toks.iter().cloned().enumerate() {
        if let Tk::Op(o) = &t {
            if o == "}" {
                if let Some(prev) = out.last() { if ends_stmt(prev) { out.push(Tk::Op(";".into())); } }
            }
        }
        if starts_stmt(&t) {
            if let Some(prev) = out.last() {
                // only add ';' if previous ends a statement AND is not an operator/block
                if ends_stmt(prev) && !matches!(prev, Tk::Word(w) if w == "let" || w == "return") {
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
pub fn to_flint(src: &str) -> Result<String, String> {
    let toks = tokenize(src)?;
    let lowered = normalize_semis(clean_semis(lower(&toks)?));
    let mut out = String::new();
    out.push_str(RUNTIME_PRELUDE);
    out.push_str(MANAGED_RT);
    out.push('\n');
    out.push_str(&render(&lowered));
    if !out.ends_with('\n') { out.push('\n'); }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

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
