//! Native string literals for Flint (the no-GC tier).
//!
//! Flint has no GC; a "string" is a handle to an mmap'd buffer laid out as
//! `[len: u64][bytes...]`. This module rewrites source *before* the Flint frontend:
//!   - every `"literal"` becomes a call `fl_litN()`;
//!   - generated `fn fl_litN()` allocates the buffer and stores the bytes;
//!   - Flint-written runtime helpers `fl_str_len / fl_str_eq / fl_str_cat` are appended.
//!
//! So Flint programs write `let s = "hi"; len(s)` (see the helpers) and get
//! length/equality/concatenation over the same `[len][bytes]` representation — no
//! manual byte pushes, and consistent with the family's "strings are len+bytes" layout.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

const FN_PREFIX: &str = "__fl_lit__";

/// Rewrite source: expand string literals into builder fns + append runtime helpers.
pub fn expand(src: &str) -> Result<String, String> {
    let b = src.as_bytes();
    let mut out = String::new();
    let mut lits: Vec<Vec<u8>> = Vec::new();
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        // pass through line comments unchanged
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' { out.push(b[i] as char); i += 1; }
            continue;
        }
        if c == b'"' {
            i += 1;
            let mut bytes: Vec<u8> = Vec::new();
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && i + 1 < b.len() {
                    let e = b[i + 1];
                    bytes.push(match e { b'n' => b'\n', b't' => b'\t', b'r' => b'\r', b'0' => 0, other => other });
                    i += 2;
                } else { bytes.push(b[i]); i += 1; }
            }
            if i >= b.len() { return Err("flint: unterminated string literal".into()); }
            i += 1; // closing quote
            let idx = lits.len();
            lits.push(bytes);
            out.push_str(&format!("{}__{}()", FN_PREFIX, idx));
            continue;
        }
        out.push(c as char);
        i += 1;
    }
    if lits.is_empty() { return Ok(out); }

    // Build the literal-builder functions and the runtime helpers (prepended so the
    // helper fns are defined; Flint allows any order, but prepending is clear).
    let mut prelude = String::new();
    // runtime helpers (no-GC [len][bytes] strings), written in Flint
    prelude.push_str(RUNTIME_STR);
    for (idx, bytes) in lits.iter().enumerate() {
        // fn __fl_lit__N() -> i64 { let p = fl_str_alloc(len); ...store bytes...; return p; }
        prelude.push_str(&format!("fn {}__{}() -> i64 {{\n", FN_PREFIX, idx));
        prelude.push_str(&format!("  let p = fl_str_alloc({});\n", bytes.len()));
        for (bi, byte) in bytes.iter().enumerate() {
            prelude.push_str(&format!("  fl_str_put(p, {}, {});\n", bi, *byte));
        }
        prelude.push_str("  return p;\n}\n");
    }
    let mut result = prelude;
    result.push_str(&out);
    Ok(result)
}

/// Flint-written runtime for `[len:u64][bytes]` strings over an mmap'd buffer.
const RUNTIME_STR: &str = r#"
fn fl_str_page() -> i64 { return 4096; }
fn fl_str_alloc(len: i64) -> i64 {
  // one mmap region: [len:i64][bytes...] (bytes stored one per 8-byte cell)
  let cells = len + 1;
  let nbytes = cells * 8;
  let pages = ((nbytes + fl_str_page() - 1) / fl_str_page()) * fl_str_page();
  let base = syscall(9, 0, pages, 3, 34, -1, 0);
  let p: ref [i64; 4096] = base;
  p[0] = len;
  return base;
}
fn fl_str_put(s: i64, i: i64, b: i64) {
  let p: ref [i64; 4096] = s;
  p[i + 1] = b;
}
fn fl_str_get(s: i64, i: i64) -> i64 {
  let p: ref [i64; 4096] = s;
  return p[i + 1];
}
fn str_len(s: i64) -> i64 { let p: ref [i64; 4096] = s; return p[0]; }
fn str_get(s: i64, i: i64) -> i64 { return fl_str_get(s, i); }
fn str_eq(a: i64, b: i64) -> i64 {
  let na = str_len(a); let nb = str_len(b);
  if na != nb { return 0; }
  let i = 0;
  while i < na { if fl_str_get(a, i) != fl_str_get(b, i) { return 0; } i = i + 1; }
  return 1;
}
fn str_cat(a: i64, b: i64) -> i64 {
  let na = str_len(a); let nb = str_len(b);
  let p = fl_str_alloc(na + nb);
  let i = 0;
  while i < na { fl_str_put(p, i, fl_str_get(a, i)); i = i + 1; }
  i = 0;
  while i < nb { fl_str_put(p, na + i, fl_str_get(b, i)); i = i + 1; }
  return p;
}
"#;
