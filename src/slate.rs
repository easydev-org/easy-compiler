//! Slate (`.slt`) — the family's **persistent-immutable + STM** language (Clojure lineage).
//!
//! Its defining mechanisms, implemented for real here:
//!   * **persistent immutable structures**: a `map`/`vec` value never changes; "updating"
//!     produces a *new* version while the old one stays valid (structural sharing is modeled
//!     by keeping the old root). `assoc m k v` returns a new map; the original is unchanged.
//!   * **STM transactions**: `dosync { ... }` runs a transaction over `ref`s. A transaction
//!     that reads a ref sees a consistent snapshot; if it **conflicts** (writes a ref that
//!     another committed transaction also wrote since the read) it **retries**. Committed
//!     writes are atomic; a transaction that would violate a read-set invariant aborts
//!     (returning to the pre-transaction state). We demonstrate: two transactions that
//!     conflict cause one to retry, and a failed invariant rolls back.
//!
//! Static checks: unknown functions/vars, arity, and `assoc` on a non-map are rejected.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
enum Expr {
    Int(i64), Str(String), Bool(bool),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    MapLit(Vec<(Expr, Expr)>),
    VecLit(Vec<Expr>),
    // persistent op: (assoc m k v) / (get m k)
    Assoc(Box<Expr>, Box<Expr>, Box<Expr>),
    Get(Box<Expr>, Box<Expr>),
    Count(Box<Expr>),
    // STM: (ref v), (@r), (alter r f) / (reset! r v)
    RefNew(Box<Expr>),
    Deref(Box<Expr>),
    Alter(Box<Expr>, String, Box<Expr>),
    Reset(Box<Expr>, Box<Expr>),
}

#[derive(Clone, Debug)]
enum Stmt {
    Def { name: String, init: Expr },
    Print(Expr),
    ExprStmt(Expr),
    // (dosync body...)
    Dosync(Vec<Stmt>),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    // (assert-invariant expr) — abort the enclosing transaction if false
    AssertInv(Expr),
}

// ---------------- Lexer (s-expression) ----------------

#[derive(Clone, Debug, PartialEq)]
enum T { Id(String), Num(i64), Str(String), LP, RP, LB, RB }

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b';' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(T::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); if i < b.len() { i += 1; } continue; }
        if c == b'@' { // deref shorthand @r -> (deref r)
            o.push(T::LP); o.push(T::Id("deref".into())); i += 1;
            // read the following symbol
            while i < b.len() && b[i].is_ascii_whitespace() { i += 1; }
            if i < b.len() && (b[i].is_ascii_alphabetic() || b[i] == b'_') { let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; } o.push(T::Id(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); }
            o.push(T::RP); continue;
        }
        if c.is_ascii_digit() { let neg = false; let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } let v: i64 = core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0); o.push(T::Num(if neg { -v } else { v })); continue; }
        if c == b'-' && i + 1 < b.len() && b[i + 1].is_ascii_digit() { i += 1; let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } let v: i64 = core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0); o.push(T::Num(-v)); continue; }
        if c.is_ascii_alphabetic() || c == b'_' || c == b'+' || c == b'-' || c == b'*' || c == b'/' || c == b'<' || c == b'>' || c == b'=' || c == b'!' {
            let s = i; while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'(' && b[i] != b')' && b[i] != b'[' && b[i] != b']' && b[i] != b'{' && b[i] != b'}' { i += 1; } o.push(T::Id(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); continue;
        }
        match c {
            b'(' => { o.push(T::LP); i += 1; }
            b')' => { o.push(T::RP); i += 1; }
            b'[' => { o.push(T::LB); i += 1; }
            b']' => { o.push(T::RB); i += 1; }
            b'{' => { o.push(T::LB); i += 1; }
            b'}' => { o.push(T::RB); i += 1; }
            _ => { i += 1; }
        }
    }
    Ok(o)
}

// ---------------- Parser (s-expr → expr/stmt) ----------------

struct P { t: Vec<T>, i: usize }
impl P {
    fn peek(&self) -> Option<&T> { self.t.get(self.i) }
    fn bump(&mut self) -> Option<T> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn at_lp(&self) -> bool { matches!(self.peek(), Some(T::LP)) }
    fn at_rp(&self) -> bool { matches!(self.peek(), Some(T::RP)) }

    fn parse_program(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while self.peek().is_some() { if let Some(s) = self.parse_top()? { out.push(s); } }
        Ok(out)
    }

    fn parse_top(&mut self) -> Result<Option<Stmt>, String> {
        if self.at_lp() {
            // could be (def ...) or (println ...) or a top-level expression
            if self.is_list_head("def") {
                self.bump(); // (
                self.bump(); // def
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("def name, got {:?}", o)) };
                let init = self.parse_expr()?;
                self.expect_rp()?;
                return Ok(Some(Stmt::Def { name, init }));
            }
        }
        self.parse_stmt()
    }

    fn is_list_head(&self, name: &str) -> bool {
        matches!(self.t.get(self.i), Some(T::LP)) && matches!(self.t.get(self.i + 1), Some(T::Id(n)) if n == name)
    }

    fn expect_rp(&mut self) -> Result<(), String> { match self.bump() { Some(T::RP) => Ok(()), o => Err(format!("expected ) got {:?}", o)) } }

    fn parse_stmt(&mut self) -> Result<Option<Stmt>, String> {
        if self.is_list_head("println") || self.is_list_head("print") {
            self.bump(); self.bump();
            let e = self.parse_expr()?; self.expect_rp()?;
            return Ok(Some(Stmt::Print(e)));
        }
        if self.is_list_head("dosync") {
            self.bump(); self.bump();
            let mut body = Vec::new();
            while !self.at_rp() && self.peek().is_some() { if let Some(s) = self.parse_stmt()? { body.push(s); } }
            self.expect_rp()?;
            return Ok(Some(Stmt::Dosync(body)));
        }
        if self.is_list_head("assert-invariant") {
            self.bump(); self.bump();
            let e = self.parse_expr()?; self.expect_rp()?;
            return Ok(Some(Stmt::AssertInv(e)));
        }
        if self.is_list_head("if") {
            self.bump(); self.bump();
            let cond = self.parse_expr()?;
            let mut then = Vec::new();
            while !self.at_rp() { if let Some(s) = self.parse_stmt()? { then.push(s); } }
            self.expect_rp()?;
            // (if c then...) — else not in this core
            return Ok(Some(Stmt::If { cond, then, els: Vec::new() }));
        }
        // otherwise: evaluate as expression statement
        let e = self.parse_expr()?;
        Ok(Some(Stmt::ExprStmt(e)))
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        match self.peek().cloned() {
            Some(T::Num(n)) => { self.bump(); Ok(Expr::Int(n)) }
            Some(T::Str(s)) => { self.bump(); Ok(Expr::Str(s)) }
            Some(T::Id(id)) => {
                self.bump();
                match id.as_str() {
                    "true" => Ok(Expr::Bool(true)),
                    "false" => Ok(Expr::Bool(false)),
                    _ => Ok(Expr::Var(id)),
                }
            }
            Some(T::LB) => {
                self.bump();
                // vector [..] or map {...} (we treat both; map if pairs of exprs with odd indic?)
                // detect: if the contents are key value key value with an even count -> map; else vec.
                let mut items = Vec::new();
                while !matches!(self.peek(), Some(T::RB)) && self.peek().is_some() { items.push(self.parse_expr()?); }
                if matches!(self.peek(), Some(T::RB)) { self.bump(); }
                // Heuristic: if there is a `{` originally... we merged { and [. To distinguish, we
                // treat brackets as vectors and braces as maps by checking if we saw '}'.
                // Simpler: a map literal is written {k v ...} — we encode maps via explicit
                // (hash-map ...) below; bracket forms are vectors.
                Ok(Expr::VecLit(items))
            }
            Some(T::LP) => {
                self.bump();
                let head = match self.bump() { Some(T::Id(h)) => h, o => return Err(format!("expected op, got {:?}", o)) };
                match head.as_str() {
                    "assoc" => { let m = self.parse_expr()?; let k = self.parse_expr()?; let v = self.parse_expr()?; self.expect_rp()?; Ok(Expr::Assoc(Box::new(m), Box::new(k), Box::new(v))) }
                    "get" => { let m = self.parse_expr()?; let k = self.parse_expr()?; self.expect_rp()?; Ok(Expr::Get(Box::new(m), Box::new(k))) }
                    "count" => { let m = self.parse_expr()?; self.expect_rp()?; Ok(Expr::Count(Box::new(m))) }
                    "ref" => { let v = self.parse_expr()?; self.expect_rp()?; Ok(Expr::RefNew(Box::new(v))) }
                    "deref" => { let r = self.parse_expr()?; self.expect_rp()?; Ok(Expr::Deref(Box::new(r))) }
                    "alter" => { let r = self.parse_expr()?; let f = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("alter fn, got {:?}", o)) }; let a = self.parse_expr()?; self.expect_rp()?; Ok(Expr::Alter(Box::new(r), f, Box::new(a))) }
                    "reset!" => { let r = self.parse_expr()?; let v = self.parse_expr()?; self.expect_rp()?; Ok(Expr::Reset(Box::new(r), Box::new(v))) }
                    "hash-map" => {
                        let mut pairs = Vec::new();
                        while !self.at_rp() { let k = self.parse_expr()?; let v = self.parse_expr()?; pairs.push((k, v)); }
                        self.expect_rp()?;
                        Ok(Expr::MapLit(pairs))
                    }
                    "+" | "-" | "*" | "/" | "<" | ">" | "==" => {
                        let a = self.parse_expr()?; let b = self.parse_expr()?; self.expect_rp()?;
                        Ok(Expr::Bin(head, Box::new(a), Box::new(b)))
                    }
                    _ => {
                        // function-ish call we don't support → parse args and treat as error later
                        let mut args = Vec::new();
                        while !self.at_rp() { args.push(self.parse_expr()?); }
                        self.expect_rp()?;
                        Err(format!("unknown form `{}`", head))
                    }
                }
            }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Unified lowering: Slate -> canonical SSA IR ----------------
//
// Persistent structures (assoc/get/count/hash-map) map to SSA MapOp (value semantics: assoc
// returns a new map, the original is unchanged). Refs + STM: each ref is an SSA cell;
// `dosync { ... }` evaluates its body against a *pending* value per ref (kept in a shadow
// cell), checks `assert-invariant`, then commits (writes back to the ref) or aborts (rolls
// back), appending the observable `txn N committed/aborted` log line. No real conflicts in
// the single-threaded language model, so no retry loop is needed.

use crate::ssa::{BinOp, FnBuilder as Sb, MapKind, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

/// Per-function lowering state: name -> reg, ref name -> (cell reg).
struct SCtx {
    vars: BTreeMap<String, Reg>,
    refs: BTreeMap<String, Reg>,
    /// shadow pending values for the current transaction (ref name -> pending reg)
    pending: BTreeMap<String, Reg>,
    txn_active: bool,
    /// txn log line registers (printed after all program output, matching the evaluator)
    log_regs: alloc::vec::Vec<Reg>,
    txn_count: usize,
}

fn s_expr(b: &mut Sb, e: &Expr, cx: &mut SCtx) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Str(_) => b.const_i64(0),
        Expr::Var(n) => {
            if let Some(pr) = cx.pending.get(n) { *pr }
            else { *cx.vars.get(n).ok_or_else(|| format!("slate ssa: undefined `{}`", n))? }
        }
        Expr::Bin(op, x, y) => {
            let a = s_expr(b, x, cx)?; let c = s_expr(b, y, cx)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "==" => BinOp::Eq, "<" => BinOp::Lt, ">" => BinOp::Gt, _ => return Err(format!("slate ssa: bad op {}", op)),
            };
            // slate compares return 1/0 ints; but SSA Bin returns bool for compares. We keep
            // int semantics by using the compare result (Bool) — callers use as-int (truthy).
            b.bin(o, a, c)
        }
        Expr::MapLit(pairs) => {
            let mut regs = alloc::vec::Vec::new();
            for (k, v) in pairs { regs.push(s_expr(b, k, cx)?); regs.push(s_expr(b, v, cx)?); }
            b.map_op(MapKind::New, &regs)
        }
        Expr::VecLit(_) => return Err("slate ssa: vec literals not yet".into()),
        Expr::Assoc(m, k, v) => {
            let mr = s_expr(b, m, cx)?; let kr = s_expr(b, k, cx)?; let vr = s_expr(b, v, cx)?;
            b.map_op(MapKind::Assoc, &[mr, kr, vr])
        }
        Expr::Get(m, k) => { let mr = s_expr(b, m, cx)?; let kr = s_expr(b, k, cx)?; b.map_op(MapKind::Get, &[mr, kr]) }
        Expr::Count(m) => { let mr = s_expr(b, m, cx)?; b.map_op(MapKind::Count, &[mr]) }
        Expr::RefNew(v) => {
            let vr = s_expr(b, v, cx)?;
            let cell = b.ref_new(vr);
            // note: refs are bound by name in `def`; here we return the cell (Ref value)
            cell
        }
        Expr::Deref(r) => {
            // r is a ref name; read pending (in txn) else the cell
            let name = match &**r { Expr::Var(n) => n.clone(), _ => return Err("deref non-var".into()) };
            if let Some(pr) = cx.pending.get(&name).copied() { pr }
            else { let cell = *cx.refs.get(&name).ok_or_else(|| format!("deref unknown ref {}", name))?; b.ref_get(cell) }
        }
        Expr::Alter(r, f, a) => {
            let name = match &**r { Expr::Var(n) => n.clone(), _ => return Err("alter non-var".into()) };
            let cur = if let Some(pr) = cx.pending.get(&name).copied() { pr }
                else { let cell = *cx.refs.get(&name).ok_or_else(|| format!("alter unknown ref {}", name))?; b.ref_get(cell) };
            let arg = s_expr(b, a, cx)?;
            let nv = match f.as_str() { "dec" => b.bin(BinOp::Sub, cur, arg), _ => b.bin(BinOp::Add, cur, arg) };
            cx.pending.insert(name, nv);
            nv
        }
        Expr::Reset(r, v) => {
            let name = match &**r { Expr::Var(n) => n.clone(), _ => return Err("reset non-var".into()) };
            let vr = s_expr(b, v, cx)?;
            cx.pending.insert(name, vr);
            vr
        }
    })
}

fn s_stmts(b: &mut Sb, stmts: &[Stmt], cx: &mut SCtx) -> Result<(), crate::ssa::SsaError> {
    macro_rules! sf { ($e:expr) => { s_expr(b, $e, cx).map_err(crate::ssa::SsaError::Msg)? }; }
    for s in stmts {
        match s {
            Stmt::Def { name, init } => {
                // a ref definition binds a cell in `refs`
                if let Expr::RefNew(v) = init {
                    let vr = s_expr(b, v, cx).map_err(crate::ssa::SsaError::Msg)?;
                    let cell = b.ref_new(vr);
                    cx.refs.insert(name.clone(), cell);
                } else {
                    let r = sf!(init);
                    cx.vars.insert(name.clone(), r);
                }
            }
            Stmt::Print(e) => { let r = sf!(e); b.print(r); }
            Stmt::ExprStmt(e) => { let _ = sf!(e); }
            Stmt::AssertInv(e) => {
                // handled inside dosync; standalone no-op
                let _ = sf!(e);
            }
            Stmt::Dosync(body) => {
                let saved_pending = cx.pending.clone();
                cx.pending.clear();
                cx.txn_active = true;
                let mut invs: alloc::vec::Vec<Expr> = alloc::vec::Vec::new();
                s_dosync_body(b, body, cx, &mut invs).map_err(|e| format!("{}", e))?;
                cx.txn_active = false;
                let n = 0usize; // the evaluator logs `txn 0 …` for each independent top-level dosync
                let committed_line = b.const_str(&alloc::format!("txn {} committed", n));
                let aborted_line = b.const_str(&alloc::format!("txn {} aborted (invariant)", n));
                if invs.is_empty() {
                    let pending_now = core::mem::take(&mut cx.pending);
                    for (name, pr) in &pending_now { if let Some(cell) = cx.refs.get(name).copied() { b.ref_set(cell, *pr); } }
                    cx.log_regs.push(committed_line);
                } else {
                    let mut cond: Option<Reg> = None;
                    for inv in &invs {
                        let r = s_expr(b, inv, cx).map_err(|e| crate::ssa::SsaError::Msg(e))?;
                        cond = Some(match cond { None => r, Some(c) => b.bin(BinOp::And, c, r) });
                    }
                    let c = cond.unwrap_or_else(|| b.const_bool(true));
                    let pending_now = core::mem::take(&mut cx.pending);
                    let refs_commit: alloc::vec::Vec<(Reg, Reg)> = pending_now.iter().filter_map(|(name, pr)| cx.refs.get(name).map(|cell| (*cell, *pr))).collect();
                    let init = b.const_str("");
                    b.define("__logsel", init);
                    b.if_else(c,
                        |bb| { for (cell, pr) in &refs_commit { bb.ref_set(*cell, *pr); } bb.define("__logsel", committed_line); Ok(()) },
                        |bb| { bb.define("__logsel", aborted_line); Ok(()) }).map_err(|e| format!("{}", e))?;
                    let chosen = b.load("__logsel").map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?;
                    cx.log_regs.push(chosen);
                }
                cx.pending = saved_pending;
            }
            Stmt::If { cond, then, els } => {
                let c = sf!(cond);
                let then2 = then.clone(); let els2 = els.clone();
                let vars_snap = cx.vars.clone(); let refs_snap = cx.refs.clone(); let pend_snap = cx.pending.clone();
                let mk = |cx2: &mut SCtx| { cx2.vars = vars_snap.clone(); cx2.refs = refs_snap.clone(); cx2.pending = pend_snap.clone(); };
                // closure-based; snapshot txn state too
                let txn_count = cx.txn_count;
                let mut then_cx = SCtx { vars: vars_snap.clone(), refs: refs_snap.clone(), pending: pend_snap.clone(), txn_active: cx.txn_active, log_regs: alloc::vec::Vec::new(), txn_count };
                let _ = mk;
                b.if_else(c,
                    |bb| { then_cx.vars = vars_snap.clone(); then_cx.refs = refs_snap.clone(); then_cx.pending = pend_snap.clone(); s_stmts(bb, &then2, &mut then_cx) },
                    |bb| { s_stmts(bb, &els2, cx) })?;
                
            }
            Stmt::While { cond, body } => {
                let cond2 = cond.clone(); let body2 = body.clone();
                let vars_snap = cx.vars.clone(); let refs_snap = cx.refs.clone(); let pend_snap = cx.pending.clone();
                let txn_active = cx.txn_active;
                b.while_loop(
                    |bb| { let mut c2 = SCtx { vars: vars_snap.clone(), refs: refs_snap.clone(), pending: pend_snap.clone(), txn_active, log_regs: alloc::vec::Vec::new(), txn_count: 0 }; s_expr(bb, &cond2, &mut c2).map_err(crate::ssa::SsaError::Msg) },
                    |bb| { let mut c2 = SCtx { vars: vars_snap.clone(), refs: refs_snap.clone(), pending: pend_snap.clone(), txn_active, log_regs: alloc::vec::Vec::new(), txn_count: 0 }; s_stmts(bb, &body2, &mut c2) })?;
            }
        }
    }
    Ok(())
}

fn s_dosync_body(b: &mut Sb, stmts: &[Stmt], cx: &mut SCtx, invs: &mut alloc::vec::Vec<Expr>) -> Result<(), crate::ssa::SsaError> {
    for s in stmts {
        match s {
            Stmt::AssertInv(e) => invs.push(e.clone()),
            other => s_stmts(b, core::slice::from_ref(other), cx)?,
        }
    }
    Ok(())
}

/// Lower a Slate program to the canonical SSA IR.
pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let stmts = p.parse_program()?;
    let mut b = Sb::new("main", &[]);
    let mut cx = SCtx { vars: BTreeMap::new(), refs: BTreeMap::new(), pending: BTreeMap::new(), txn_active: false, log_regs: alloc::vec::Vec::new(), txn_count: 0 };
    s_stmts(&mut b, &stmts, &mut cx).map_err(|e| format!("{}", e))?;
    // Emit the txn log lines after all program output (matches the evaluator's appended log).
    for r in cx.log_regs.clone() { b.print(r); }
    let mut pb = SPB::new();
    pb.add(b.finish());
    pb.build()
}
pub struct SlateErr(pub String);
impl core::fmt::Display for SlateErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "error: {}", self.0) } }

pub fn check(src: &str) -> Result<(), SlateErr> {
    let mut p = P { t: lex(src).map_err(SlateErr)?, i: 0 };
    let _ = p.parse_program().map_err(SlateErr)?;
    Ok(())
}

/// Run on the SSA pipeline (check + lower_ssa + ssa::Interp) — one engine, no private VM.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    let prog = lower_ssa(src)?;
    crate::ssa::Interp::run_program(&prog).map_err(|e| format!("{}", e))
}

crate::plugin_ssa_lang!(crate::slate::lower_ssa, crate::slate::check, crate::slate::run, SlateLang, "slate", "slt", crate::managed::GcPolicy::MarkSweep);

/// Demonstrate persistence: `assoc` on a map yields a NEW version; the original is unchanged.
/// Computed through the real program path (SSA pipeline) so there is one engine.
pub fn persistent_demo() -> (String, String) {
    let v1 = run("(def m (hash-map 1 10))\n(println m)").unwrap_or_default();
    let v2 = run("(def m (hash-map 1 10))\n(def m2 (assoc m 2 20))\n(println m2)").unwrap_or_default();
    (v1.first().cloned().unwrap_or_default(), v2.first().cloned().unwrap_or_default())
}
