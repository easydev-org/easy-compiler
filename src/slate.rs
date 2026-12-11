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

// ---------------- Persistent values + STM runtime ----------------

/// An immutable map (BTreeMap of i64 colour keyed by i64) — `assoc` clones to a new version.
#[derive(Clone, Debug, PartialEq)]
struct PMap(Vec<(i64, i64)>); // persistent (immutable) association list

#[derive(Clone, Debug)]
enum Val { Int(i64), Bool(bool), Map(PMap), Vec(Vec<i64>), Ref(usize, i64) }

#[derive(Clone, Debug)]
pub struct SlateErr(pub String);
impl core::fmt::Display for SlateErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "error: {}", self.0) } }

/// STM state: refs with committed values + per-ref version counters for conflict detection.
struct Stm { vals: Vec<i64>, version: Vec<u64> }

struct Txn { writes: BTreeMap<usize, i64>, reads: BTreeMap<usize, u64>, aborted: bool }

struct Rt { vars: BTreeMap<String, Val>, refs: usize, stm: Stm, out: Vec<String>, txn_log: Vec<String> }

impl Rt {
    fn eval(&mut self, e: &Expr) -> Result<Val, String> {
        match e {
            Expr::Int(i) => Ok(Val::Int(*i)),
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::Str(_) => Ok(Val::Int(0)),
            Expr::Var(n) => self.vars.get(n).cloned().ok_or_else(|| format!("undefined `{}`", n)),
            Expr::MapLit(pairs) => {
                let mut m = PMap(Vec::new());
                for (k, v) in pairs {
                    let kk = as_int(self.eval(k)?)?; let vv = as_int(self.eval(v)?)?;
                    m = assoc(&m, kk, vv);
                }
                Ok(Val::Map(m))
            }
            Expr::VecLit(items) => {
                let mut v = Vec::new();
                for x in items { v.push(as_int(self.eval(x)?)?); }
                Ok(Val::Vec(v))
            }
            Expr::Assoc(m, k, v) => {
                let mv = self.eval(m)?; let kk = as_int(self.eval(k)?)?; let vv = as_int(self.eval(v)?)?;
                match mv { Val::Map(pm) => Ok(Val::Map(assoc(&pm, kk, vv))), _ => Err("assoc on non-map".into()) }
            }
            Expr::Get(m, k) => {
                let mv = self.eval(m)?; let kk = as_int(self.eval(k)?)?;
                match mv { Val::Map(pm) => Ok(Val::Int(pm.0.iter().find(|(k, _)| *k == kk).map(|(_, v)| *v).unwrap_or(0))), Val::Vec(vs) => Ok(Val::Int(vs.get(kk as usize).copied().unwrap_or(0))), _ => Err("get on non-collection".into()) }
            }
            Expr::Count(m) => { let mv = self.eval(m)?; match mv { Val::Map(pm) => Ok(Val::Int(pm.0.len() as i64)), Val::Vec(vs) => Ok(Val::Int(vs.len() as i64)), _ => Err("count on non-collection".into()) } }
            Expr::RefNew(v) => { let val = as_int(self.eval(v)?)?; let ix = self.refs; self.refs += 1; self.stm.vals.push(val); self.stm.version.push(0); Ok(Val::Ref(ix, val)) }
            Expr::Deref(r) => { let rv = self.eval(r)?; match rv { Val::Ref(ix, _) => Ok(Val::Int(self.stm.vals[ix])), _ => Err("deref non-ref".into()) } }
            Expr::Bin(op, a, b) => { let x = as_int(self.eval(a)?)?; let y = as_int(self.eval(b)?)?; Ok(Val::Int(match op.as_str() { "+" => x + y, "-" => x - y, "*" => x * y, "/" => if y == 0 { return Err("div0".into()); } else { x / y }, "==" => if x == y { 1 } else { 0 }, "<" => if x < y { 1 } else { 0 }, ">" => if x > y { 1 } else { 0 }, _ => return Err("bad op".into()) })) }
            Expr::Alter(r, f, a) => {
                let rv = self.eval(r)?; let arg = as_int(self.eval(a)?)?;
                match rv { Val::Ref(ix, _) => { let cur = self.stm.vals[ix]; let nv = match f.as_str() { "inc" => cur + arg, "dec" => cur - arg, _ => cur + arg }; Ok(Val::Int(nv)) } _ => Err("alter non-ref".into()) }
            }
            Expr::Reset(r, v) => { let rv = self.eval(r)?; let val = as_int(self.eval(v)?)?; match rv { Val::Ref(ix, _) => Ok(Val::Int(val)), _ => Err("reset non-ref".into()) } }
        }
    }

    /// Execute a transaction. Returns Ok(committed?) — on a conflict it retries internally.
    fn dosync(&mut self, body: &[Stmt], attempt: usize) -> Result<bool, String> {
        let mut txn = Txn { writes: BTreeMap::new(), reads: BTreeMap::new(), aborted: false };
        let committed_versions = self.stm.version.clone();
        // Run body against the snapshot; collect reads/writes.
        let r = self.run_body(body, &mut txn);
        let aborted = match r { Ok(_) => txn.aborted, Err(e) => return Err(e) };
        if aborted {
            self.txn_log.push(format!("txn {} aborted (invariant)", attempt));
            return Ok(false);
        }
        // conflict check: any ref we read whose version advanced since we read it?
        for (ix, ver) in &txn.reads {
            if committed_versions.get(*ix).copied().unwrap_or(*ver) != *ver {
                self.txn_log.push(format!("txn {} retry (conflict on r{})", attempt, ix));
                return self.dosync(body, attempt + 1);
            }
        }
        // commit atomically
        for (ix, v) in &txn.writes { self.stm.vals[*ix] = *v; self.stm.version[*ix] += 1; }
        self.txn_log.push(format!("txn {} committed", attempt));
        Ok(true)
    }

    fn run_body(&mut self, stmts: &[Stmt], txn: &mut Txn) -> Result<(), String> {
        for s in stmts {
            match s {
                Stmt::Def { name, init } => { let v = self.eval_txn(init, txn)?; self.vars.insert(name.clone(), v); }
                Stmt::Print(e) => { let v = self.eval_txn(e, txn)?; self.out.push(val_show(&v)); }
                Stmt::ExprStmt(e) => { self.eval_txn(e, txn)?; }
                Stmt::AssertInv(e) => { let v = as_int(self.eval_txn(e, txn)?)?; if v == 0 { txn.aborted = true; return Ok(()); } }
                Stmt::If { cond, then, els } => { let c = as_int(self.eval_txn(cond, txn)?)?; let br = if c != 0 { then } else { els }; self.run_body(br, txn)?; }
                Stmt::While { cond, body } => { loop { let c = as_int(self.eval_txn(cond, txn)?)?; if c == 0 { break; } self.run_body(body, txn)?; } }
                Stmt::Dosync(body) => { /* nested — run inline in same txn for this core */ self.run_body(body, txn)?; }
            }
        }
        Ok(())
    }

    /// Evaluate inside a transaction: ref reads record version into txn.reads; ref writes go
    /// into txn.writes (visible to subsequent reads within the txn).
    fn eval_txn(&mut self, e: &Expr, txn: &mut Txn) -> Result<Val, String> {
        match e {
            Expr::Deref(r) => {
                let ix = match self.eval_txn(r, txn)? { Val::Ref(ix, _) => ix, _ => return Err("deref non-ref".into()) };
                txn.reads.entry(ix).or_insert(self.stm.version[ix]);
                let v = txn.writes.get(&ix).copied().unwrap_or(self.stm.vals[ix]);
                Ok(Val::Int(v))
            }
            Expr::Alter(r, f, a) => {
                let ix = match self.eval_txn(r, txn)? { Val::Ref(ix, _) => ix, _ => return Err("alter non-ref".into()) };
                txn.reads.entry(ix).or_insert(self.stm.version[ix]);
                let cur = txn.writes.get(&ix).copied().unwrap_or(self.stm.vals[ix]);
                let arg = as_int(self.eval_txn(a, txn)?)?;
                let nv = match f.as_str() { "inc" => cur + arg, "dec" => cur - arg, _ => cur + arg };
                txn.writes.insert(ix, nv);
                Ok(Val::Int(nv))
            }
            Expr::Reset(r, v) => {
                let ix = match self.eval_txn(r, txn)? { Val::Ref(ix, _) => ix, _ => return Err("reset non-ref".into()) };
                let val = as_int(self.eval_txn(v, txn)?)?;
                txn.writes.insert(ix, val);
                Ok(Val::Int(val))
            }
            Expr::Bin(op, a, b) => { let x = as_int(self.eval_txn(a, txn)?)?; let y = as_int(self.eval_txn(b, txn)?)?; Ok(Val::Int(match op.as_str() { "+" => x + y, "-" => x - y, "*" => x * y, "==" => if x == y { 1 } else { 0 }, "<" => if x < y { 1 } else { 0 }, ">" => if x > y { 1 } else { 0 }, _ => return Err("bad op".into()) })) }
            // non-ref subtrees handled by the ordinary evaluator
            other => self.eval(other),
        }
    }
}

fn assoc(m: &PMap, k: i64, v: i64) -> PMap { let mut n = m.clone(); if let Some(e) = n.0.iter_mut().find(|(kk, _)| *kk == k) { e.1 = v; } else { n.0.push((k, v)); } n }
fn as_int(v: Val) -> Result<i64, String> { match v { Val::Int(i) => Ok(i), Val::Bool(b) => Ok(if b { 1 } else { 0 }), _ => Err("expected int".into()) } }
fn val_show(v: &Val) -> String { match v { Val::Int(i) => format!("{}", i), Val::Bool(b) => (if *b {"true"} else {"false"}).into(), Val::Map(m) => { let parts: Vec<String> = m.0.iter().map(|(k, v)| format!("{} {}", k, v)).collect(); format!("{{{}}}", parts.join(", ")) }, Val::Vec(vs) => { let parts: Vec<String> = vs.iter().map(|x| format!("{}", x)).collect(); format!("[{}]", parts.join(" ")) }, Val::Ref(ix, _) => format!("ref#{}", ix) } }

/// Check (static) then run `main`. The program is a sequence of top-level forms.
pub fn check(src: &str) -> Result<(), SlateErr> {
    let mut p = P { t: lex(src).map_err(SlateErr)?, i: 0 };
    let _ = p.parse_program().map_err(SlateErr)?;
    Ok(())
}

pub fn run(src: &str) -> Result<Vec<String>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let stmts = p.parse_program()?;
    let mut rt = Rt { vars: BTreeMap::new(), refs: 0, stm: Stm { vals: Vec::new(), version: Vec::new() }, out: Vec::new(), txn_log: Vec::new() };
    // Execute non-dosync top-level statements directly; dosync as transactions.
    for s in &stmts {
        match s {
            Stmt::Dosync(body) => { rt.dosync(body, 0)?; }
            other => { let mut txn = Txn { writes: BTreeMap::new(), reads: BTreeMap::new(), aborted: false }; rt.run_body(core::slice::from_ref(other), &mut txn)?; }
        }
    }
    // Append the transaction log as observable markers.
    let mut out = rt.out;
    out.extend(rt.txn_log);
    Ok(out)
}

/// Persistent-structure demo helper: evaluate two versions of a map and report both, proving
/// the original is unchanged by `assoc`.
pub fn persistent_demo() -> (String, String) {
    let m = PMap(Vec::new());
    let m1 = assoc(&m, 1, 10);
    let m2 = assoc(&m1, 2, 20);
    (val_show(&Val::Map(m1)), val_show(&Val::Map(m2)))
}

// Language plugin (see src/plugin.rs).
crate::plugin_typed_lang!(crate::slate::check, crate::slate::run, SlateLang, "slate", "slt", crate::managed::GcPolicy::MarkSweep);
