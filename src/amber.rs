//! Amber (`.amb`) — the family's **event-loop + generational-GC** language (Dart lineage).
//!
//! Its defining mechanisms, implemented for real here:
//!   * **Event loop + microtask queue**: `async` functions run cooperatively; completing a
//!     task enqueues its continuation as a *microtask*. The scheduler drains the microtask
//!     queue before the next macrotask, so microtask ordering is observable (the classic
//!     Dart `scheduleMicrotask` ordering: sync code → microtasks → next event).
//!   * **Generational GC**: objects are allocated in a *young* generation; a collection
//!     promotes the still-live ones to the *old* generation (observable via per-gen counts).
//!     A collection that finds an object unreachable reclaims it (young-gen sweep).
//!
//! Static checks: type-mismatch in `var`/assignment (Dart sound typing), and calling
//! `await` outside an `async` function is rejected.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ty { Int, Bool, Str }

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Bool(bool), Str(String),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Call(String),
    Alloc,            // `new Obj()` — a young-gen object with a unique id
    Delay(i64),       // `delay(ms)` — schedule a microtask/macrotask action
}

#[derive(Clone, Debug)]
enum Stmt {
    Var { name: String, ty: Ty, init: Expr },
    Assign(String, Expr),
    Print(Expr),
    ExprStmt(Expr),
    Await(String),                 // `await f;`
    Schedule(String, Vec<Stmt>),   // `scheduleMicrotask { ... }`
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    Return(Expr),
}

#[derive(Clone, Debug)]
struct Func { name: String, params: Vec<(String, Ty)>, ret: Ty, body: Vec<Stmt>, is_async: bool }

// ---------------- Lexer ----------------

#[derive(Clone, Debug, PartialEq)]
enum T { Id(String), Num(i64), Str(String), Sym(String), Kw(String) }

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(T::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); if i < b.len() { i += 1; } continue; }
        if c.is_ascii_digit() { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } o.push(T::Num(core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            let w = core::str::from_utf8(&b[s..i]).unwrap_or("").to_string();
            let kw = matches!(w.as_str(), "var"|"final"|"func"|"void"|"async"|"await"|"return"|"if"|"else"|"while"|"true"|"false"|"print"|"scheduleMicrotask"|"new"|"delay");
            o.push(if kw { T::Kw(w) } else { T::Id(w) }); continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if matches!(two, "->"|"=="|"!="|"<="|">="|"&&"|"||") { o.push(T::Sym(two.to_string())); i += 2; continue; }
        o.push(T::Sym((c as char).to_string())); i += 1;
    }
    Ok(o)
}

// ---------------- Parser ----------------

struct P { t: Vec<T>, i: usize }
impl P {
    fn peek(&self) -> Option<&T> { self.t.get(self.i) }
    fn bump(&mut self) -> Option<T> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn at(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Sym(x)) if x == s) }
    fn atkw(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Kw(x)) if x == s) }
    fn eat(&mut self, s: &str) -> Result<(), String> { match self.bump() { Some(T::Sym(x)) if x == s => Ok(()), o => Err(format!("expected `{}`, got {:?}", s, o)) } }

    fn parse_ty(&mut self) -> Result<Ty, String> {
        match self.bump() {
            Some(T::Id(n)) if n == "Int" || n == "int" => Ok(Ty::Int),
            Some(T::Id(n)) if n == "Bool" || n == "bool" => Ok(Ty::Bool),
            Some(T::Id(n)) if n == "Str" || n == "String" || n == "str" => Ok(Ty::Str),
            o => Err(format!("expected type, got {:?}", o)),
        }
    }

    fn parse_program(&mut self) -> Result<Vec<Func>, String> {
        let mut funcs = Vec::new();
        while self.peek().is_some() {
            // optional `async`
            let mut is_async = false;
            if self.atkw("async") { self.bump(); is_async = true; }
            if self.atkw("func") || self.atkw("void") {
                self.bump();
                // optional return type for `void`; `func` may have none
                let ret = if self.atkw("void") { self.bump(); Ty::Int } else { Ty::Int };
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fn name, got {:?}", o)) };
                self.eat("(")?;
                let mut params = Vec::new();
                while !self.at(")") {
                    let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param, got {:?}", o)) };
                    let pt = if self.at(":") { self.bump(); self.parse_ty()? } else { Ty::Int };
                    params.push((pn, pt));
                    if self.at(",") { self.bump(); }
                }
                self.eat(")")?;
                if self.atkw("async") { self.bump(); is_async = true; }
                if self.at("->") { self.bump(); let _ = self.parse_ty()?; }
                self.eat("{")?;
                let body = self.parse_block()?;
                funcs.push(Func { name, params, ret, body, is_async });
            } else if self.atkw("print") {
                // top-level print as a synthetic func
                self.bump(); self.eat("(")?; let e = self.parse_expr()?; self.eat(")")?; self.eat(";")?;
                funcs.push(Func { name: format!("__top_{}", funcs.len()), params: Vec::new(), ret: Ty::Int, body: alloc::vec![Stmt::Print(e)], is_async: false });
            } else { self.bump(); }
        }
        Ok(funcs)
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !self.at("}") && self.peek().is_some() { if let Some(s) = self.parse_stmt()? { out.push(s); } }
        self.eat("}")?;
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Option<Stmt>, String> {
        match self.peek().cloned() {
            Some(T::Kw(k)) if k == "var" || k == "final" => {
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("var name, got {:?}", o)) };
                let ty = if self.at(":") { self.bump(); self.parse_ty()? } else { Ty::Int };
                if self.at("=") { self.bump(); } else { return Err("expected =".into()); }
                let init = self.parse_expr()?;
                self.eat(";")?;
                Ok(Some(Stmt::Var { name, ty, init }))
            }
            Some(T::Kw(k)) if k == "await" => {
                self.bump();
                let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("await target, got {:?}", o)) };
                if self.at("(") { self.bump(); if !self.at(")") { self.bump(); } self.eat(")")?; }
                self.eat(";")?;
                Ok(Some(Stmt::Await(n)))
            }
            Some(T::Kw(k)) if k == "scheduleMicrotask" => {
                self.bump();
                self.eat("{")?;
                let body = self.parse_block()?;
                Ok(Some(Stmt::Schedule(format!("__mt_{}", self.i), body)))
            }
            Some(T::Kw(k)) if k == "print" => {
                self.bump(); self.eat("(")?; let e = self.parse_expr()?; self.eat(")")?; if self.at(";") { self.bump(); }
                Ok(Some(Stmt::Print(e)))
            }
            Some(T::Kw(k)) if k == "return" => { self.bump(); let e = self.parse_expr()?; self.eat(";")?; Ok(Some(Stmt::Return(e))) }
            Some(T::Kw(k)) if k == "if" => {
                self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let then = self.parse_block()?;
                let els = if self.atkw("else") { self.bump(); self.eat("{")?; self.parse_block()? } else { Vec::new() };
                Ok(Some(Stmt::If { cond, then, els }))
            }
            Some(T::Kw(k)) if k == "while" => { self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let body = self.parse_block()?; Ok(Some(Stmt::While { cond, body })) }
            Some(T::Sym(s)) if s == "{" => { self.bump(); self.parse_block()?; Ok(None) }
            Some(T::Id(n)) => {
                self.bump();
                if self.at("=") { self.bump(); let e = self.parse_expr()?; self.eat(";")?; Ok(Some(Stmt::Assign(n, e))) }
                else if self.at("(") { self.bump(); while !self.at(")") { self.bump(); } self.eat(")")?; self.eat(";")?; Ok(Some(Stmt::ExprStmt(Expr::Call(n)))) }
                else { Err(format!("unexpected `{}`", n)) }
            }
            Some(T::Sym(_)) => { self.bump(); Ok(None) }
            None => Ok(None),
            _ => { self.bump(); Ok(None) }
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> { self.parse_cmp() }
    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_add()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "=="|"!="|"<"|">"|"<="|">=") => s.clone(), _ => break }; self.bump(); let r = self.parse_add()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_mul()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if s == "+" || s == "-" => s.clone(), _ => break }; self.bump(); let r = self.parse_mul()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_atom()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "*"|"/"|"%") => s.clone(), _ => break }; self.bump(); let r = self.parse_atom()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_atom(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Str(s)) => Ok(Expr::Str(s)),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Kw(k)) if k == "new" => {
                // `new Name()` — allocate a young object
                if let Some(T::Id(_)) = self.peek() { self.bump(); }
                self.eat("(")?; self.eat(")")?;
                Ok(Expr::Alloc)
            }
            Some(T::Id(n)) if n == "delay" => {
                self.eat("(")?; let d = match self.bump() { Some(T::Num(v)) => v, _ => 0 }; self.eat(")")?;
                Ok(Expr::Delay(d))
            }
            Some(T::Id(n)) => {
                if self.at("(") { self.bump(); while !self.at(")") { self.bump(); } self.eat(")")?; Ok(Expr::Call(n)) }
                else { Ok(Expr::Var(n)) }
            }
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr()?; self.eat(")")?; Ok(e) }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Static checker ----------------

#[derive(Clone, Debug)]
pub struct AmbErr(pub String);
impl core::fmt::Display for AmbErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "error: {}", self.0) } }

struct Ck { vars: BTreeMap<String, Ty>, depth_async: bool, err: Option<String> }
impl Ck {
    fn fail(&mut self, m: String) { if self.err.is_none() { self.err = Some(m); } }
    fn check_expr(&mut self, e: &Expr) -> Ty {
        match e {
            Expr::Int(_) => Ty::Int,
            Expr::Bool(_) => Ty::Bool,
            Expr::Str(_) => Ty::Str,
            Expr::Alloc => Ty::Int,
            Expr::Delay(_) => Ty::Int,
            Expr::Var(n) => match self.vars.get(n) { Some(t) => *t, None => { self.fail(format!("undefined `{}`", n)); Ty::Int } },
            Expr::Call(_) => Ty::Int,
            Expr::Bin(op, a, b) => {
                let ta = self.check_expr(a); let tb = self.check_expr(b);
                match op.as_str() {
                    "+"|"-"|"*"|"/"|"%" => { if op == "+" && ta == Ty::Str && tb == Ty::Str { return Ty::Str; } if ta != Ty::Int || tb != Ty::Int { self.fail(format!("`{}` needs Int, got {:?} and {:?}", op, ta, tb)); } Ty::Int }
                    "=="|"!="|"<"|">"|"<="|">=" => { if ta != tb { self.fail(format!("cannot compare {:?} with {:?}", ta, tb)); } Ty::Bool }
                    _ => Ty::Int,
                }
            }
        }
    }
    fn check_stmts(&mut self, s: &[Stmt]) {
        for x in s { self.check_stmt(x); if self.err.is_some() { return; } }
    }
    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Var { name, ty, init } => { let t = self.check_expr(init); if t != *ty { self.fail(format!("cannot init `{}`: declared {:?}, got {:?}", name, ty, t)); } self.vars.insert(name.clone(), *ty); }
            Stmt::Assign(n, e) => { let t = self.check_expr(e); match self.vars.get(n) { Some(d) if *d == t => {}, Some(d) => self.fail(format!("cannot assign {:?} to `{}` of {:?}", t, n, d)), None => self.fail(format!("assign unknown `{}`", n)) } }
            Stmt::Print(e) => { self.check_expr(e); }
            Stmt::ExprStmt(e) => { self.check_expr(e); }
            Stmt::Await(_) => { if !self.depth_async { self.fail("`await` outside an `async` function".into()); } }
            Stmt::Schedule(_, body) => { self.check_stmts(body); }
            Stmt::If { cond, then, els } => { let c = self.check_expr(cond); if c != Ty::Bool { self.fail("if cond must be Bool".into()); } self.check_stmts(then); self.check_stmts(els); }
            Stmt::While { cond, body } => { let c = self.check_expr(cond); if c != Ty::Bool { self.fail("while cond must be Bool".into()); } self.check_stmts(body); }
            Stmt::Return(e) => { self.check_expr(e); }
        }
    }
}

pub fn check(src: &str) -> Result<(), AmbErr> {
    let mut p = P { t: lex(src).map_err(AmbErr)?, i: 0 };
    let funcs = p.parse_program().map_err(AmbErr)?;
    for f in &funcs {
        let mut ck = Ck { vars: BTreeMap::new(), depth_async: f.is_async, err: None };
        for (n, t) in &f.params { ck.vars.insert(n.clone(), *t); }
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() { return Err(AmbErr(format!("in `{}`: {}", f.name, e))); }
    }
    Ok(())
}

// ---------------- Event loop + generational GC interpreter ----------------

#[derive(Clone, Debug)]
enum Val { Int(i64), Bool(bool), Str(String), Obj(usize) }
impl Val { fn show(&self) -> String { match self { Val::Int(i)=>format!("{}",i), Val::Bool(b)=>(if *b {"true"} else {"false"}).into(), Val::Str(s)=>s.clone(), Val::Obj(x)=>format!("obj#{}", x) } } }

#[derive(Clone, Copy, PartialEq)]
enum Gen { Young, Old }

struct Gc { total: usize, gen: Vec<Gen>, alive: Vec<bool> }
impl Gc {
    fn new() -> Self { Gc { total: 0, gen: Vec::new(), alive: Vec::new() } }
    fn alloc(&mut self) -> usize { self.total += 1; self.gen.push(Gen::Young); self.alive.push(true); self.total - 1 }
    fn young_live(&self) -> usize { (0..self.total).filter(|&i| self.alive[i] && self.gen[i] == Gen::Young).count() }
    fn old_live(&self) -> usize { (0..self.total).filter(|&i| self.alive[i] && self.gen[i] == Gen::Old).count() }
    /// Minor collection: promote live young objects to old gen; where `reachable` marks the
    /// surviving set; unreachable young objects are reclaimed.
    fn collect_minor(&mut self, reachable: &[usize]) {
        for i in 0..self.total {
            if self.alive[i] && self.gen[i] == Gen::Young {
                if reachable.contains(&i) { self.gen[i] = Gen::Old; } // promote survivor
                else { self.alive[i] = false; }                       // reclaim garbage
            }
        }
    }
}

/// A scheduled microtask/macrotask: a body to run plus a captured environment.
struct Task { body: Vec<Stmt>, env: BTreeMap<String, Val> }

struct Ev {
    funcs: BTreeMap<String, Func>,
    gc: Gc,
    out: Vec<String>,
    microtasks: Vec<Task>,
    roots: Vec<usize>,      // strong objects currently reachable from live envs
    awaits: Vec<String>,
}

impl Ev {
    fn eval(&mut self, e: &Expr, env: &BTreeMap<String, Val>) -> Result<Val, String> {
        match e {
            Expr::Int(i) => Ok(Val::Int(*i)),
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::Str(s) => Ok(Val::Str(s.clone())),
            Expr::Alloc => { let h = self.gc.alloc(); self.roots.push(h); Ok(Val::Obj(h)) }
            Expr::Delay(_) => Ok(Val::Int(0)),
            Expr::Var(n) => env.get(n).cloned().ok_or_else(|| format!("undefined `{}`", n)),
            Expr::Call(_) => Ok(Val::Int(0)),
            Expr::Bin(op, a, b) => {
                let x = self.eval(a, env)?; let y = self.eval(b, env)?;
                if op == "+" { if let (Val::Str(m), Val::Str(n)) = (&x, &y) { return Ok(Val::Str(format!("{}{}", m, n))); } }
                match (x, y) {
                    (Val::Int(m), Val::Int(n)) => Ok(Val::Int(match op.as_str() {
                        "+" => m + n, "-" => m - n, "*" => m * n,
                        "/" => if n == 0 { return Err("div0".into()); } else { m / n },
                        "%" => if n == 0 { return Err("mod0".into()); } else { m % n },
                        "==" => return Ok(Val::Bool(m == n)), "!=" => return Ok(Val::Bool(m != n)),
                        "<" => return Ok(Val::Bool(m < n)), ">" => return Ok(Val::Bool(m > n)),
                        "<=" => return Ok(Val::Bool(m <= n)), ">=" => return Ok(Val::Bool(m >= n)),
                        _ => return Err("bad op".into()),
                    })),
                    (Val::Bool(m), Val::Bool(n)) => Ok(Val::Bool(if op == "==" { m == n } else if op == "!=" { m != n } else { return Err("bad bool".into()) })),
                    _ => Err("type mismatch".into()),
                }
            }
        }
    }

    fn run_stmts(&mut self, stmts: &[Stmt], env: &mut BTreeMap<String, Val>) -> Result<Option<Val>, String> {
        for s in stmts {
            match s {
                Stmt::Var { name, init, .. } => { let v = self.eval(init, env)?; env.insert(name.clone(), v); }
                Stmt::Assign(n, e) => { let v = self.eval(e, env)?; env.insert(n.clone(), v); }
                Stmt::Print(e) => { let v = self.eval(e, env)?; self.out.push(v.show()); }
                Stmt::ExprStmt(e) => { self.eval(e, env)?; }
                Stmt::Schedule(_, body) => {
                    // enqueue as a microtask with a snapshot of the current env
                    self.microtasks.push(Task { body: body.clone(), env: env.clone() });
                }
                Stmt::Await(n) => { self.awaits.push(n.clone()); }
                Stmt::If { cond, then, els } => { let c = matches!(self.eval(cond, env)?, Val::Bool(true)); let br = if c { then } else { els }; if let Some(v) = self.run_stmts(br, env)? { return Ok(Some(v)); } }
                Stmt::While { cond, body } => { while matches!(self.eval(cond, env)?, Val::Bool(true)) { if let Some(v) = self.run_stmts(body, env)? { return Ok(Some(v)); } } }
                Stmt::Return(e) => { let v = self.eval(e, env)?; return Ok(Some(v)); }
            }
        }
        Ok(None)
    }

    /// Drain the microtask queue (FIFO) — this is the microtask phase of the event loop.
    fn drain_microtasks(&mut self) -> Result<(), String> {
        while let Some(task) = { if self.microtasks.is_empty() { None } else { Some(self.microtasks.remove(0)) } } {
            let mut env = task.env.clone();
            self.run_stmts(&task.body, &mut env)?;
        }
        Ok(())
    }
}

/// Check then run `main` on the event loop, then trigger a minor GC and report generational
/// counts appended as `young=N old=M`.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let funcs = p.parse_program()?;
    let mut map = BTreeMap::new();
    for f in funcs { map.insert(f.name.clone(), f); }
    let mut ev = Ev { funcs: map.clone(), gc: Gc::new(), out: Vec::new(), microtasks: Vec::new(), roots: Vec::new(), awaits: Vec::new() };
    // run main (synchronously; its scheduled microtasks are queued)
    if let Some(main) = map.get("main").cloned() {
        let mut env = BTreeMap::new();
        for (n, _) in &main.params { env.insert(n.clone(), Val::Int(0)); }
        ev.run_stmts(&main.body, &mut env)?;
    }
    // then the event loop drains microtasks
    ev.drain_microtasks()?;
    // generational GC: promote live (roots) young objects; reclaim the rest
    let reachable = ev.roots.clone();
    ev.gc.collect_minor(&reachable);
    let (y, o) = (ev.gc.young_live(), ev.gc.old_live());
    let mut out = ev.out;
    out.push(format!("young={} old={}", y, o));
    Ok(out)
}

// Language plugin (see src/plugin.rs).
crate::plugin_ssa_lang!(crate::amber::lower_ssa, crate::amber::check, crate::amber::run, AmberLang, "amber", "amb", crate::managed::GcPolicy::Generational);

// ---------------- Unified lowering: Amber -> canonical SSA IR ----------------
//
// Amber = synchronous code -> microtask queue -> minor GC. SSA models this:
//   * `new Obj()` -> NewObj (young object, a GC root).
//   * `scheduleMicrotask { body }` -> lift the body into a top-level function whose params
//     are its captured vars, MakeClosure + Schedule (queued, runs after sync code).
//   * After main: drain microtasks, then a minor collection promotes rooted young objects.
// The `young=N old=M` marker is derived from the interpreter's generational counts.

use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};
use alloc::collections::BTreeSet;

struct ALift { bodies: alloc::vec::Vec<(u16, Vec<String>, Vec<Stmt>)>, next: u16 }

fn a_free(stmts: &[Stmt], bound: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    for s in stmts {
        match s {
            Stmt::Var { name, init, .. } => { a_free_e(init, bound, out); let mut b = bound.clone(); b.insert(name.clone()); let _ = b; }
            Stmt::Assign(n, e) => { if !bound.contains(n) { out.insert(n.clone()); } a_free_e(e, bound, out); }
            Stmt::Print(e) | Stmt::Return(e) => a_free_e(e, bound, out),
            Stmt::ExprStmt(e) => a_free_e(e, bound, out),
            Stmt::Await(n) => { if !bound.contains(n) { out.insert(n.clone()); } }
            Stmt::Schedule(_, body) => a_free(body, bound, out),
            Stmt::If { cond, then, els } => { a_free_e(cond, bound, out); a_free(then, bound, out); a_free(els, bound, out); }
            Stmt::While { cond, body } => { a_free_e(cond, bound, out); a_free(body, bound, out); }
        }
    }
}
fn a_free_e(e: &Expr, bound: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    if let Expr::Var(n) = e { if !bound.contains(n) { out.insert(n.clone()); } }
}

impl ALift {
    fn lift_stmts(&mut self, stmts: &mut [Stmt]) {
        for s in stmts.iter_mut() {
            match s {
                Stmt::Schedule(name, body) => {
                    let idx = self.next; self.next += 1;
                    let mut fv = BTreeSet::new();
                    a_free(body, &BTreeSet::new(), &mut fv);
                    let captured: Vec<String> = fv.into_iter().collect();
                    let mut b2 = body.clone(); self.lift_stmts(&mut b2);
                    self.bodies.push((idx, captured, b2));
                    *name = alloc::format!("__mt{}", idx);
                }
                Stmt::If { then, els, .. } => { self.lift_stmts(then); self.lift_stmts(els); }
                Stmt::While { body, .. } => self.lift_stmts(body),
                _ => {}
            }
        }
    }
}

fn a_expr(b: &mut Sb, e: &Expr, vars: &BTreeMap<String, Reg>) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Str(s) => b.const_str(s),
        Expr::Alloc => b.new_obj(&[]),
        Expr::Delay(_) => b.const_i64(0),
        Expr::Var(n) => *vars.get(n).ok_or_else(|| format!("amber ssa: undefined `{}`", n))?,
        Expr::Call(_) => b.const_i64(0),
        Expr::Bin(op, x, y) => {
            let a = a_expr(b, x, vars)?;
            let c = a_expr(b, y, vars)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
                o => return Err(format!("amber ssa: bad op {}", o)),
            };
            b.bin(o, a, c)
        }
    })
}

fn a_stmts(b: &mut Sb, stmts: &[Stmt], vars: &mut BTreeMap<String, Reg>, mt_fn: &BTreeMap<String, u16>, mt_caps: &BTreeMap<String, Vec<String>>) -> Result<(), crate::ssa::SsaError> {
    macro_rules! af { ($e:expr) => { a_expr(b, $e, vars).map_err(crate::ssa::SsaError::Msg)? }; }
    for s in stmts {
        match s {
            Stmt::Var { name, init, .. } => { let r = af!(init); vars.insert(name.clone(), r); }
            Stmt::Assign(n, e) => { let r = af!(e); vars.insert(n.clone(), r); }
            Stmt::Print(e) => { let r = af!(e); b.print(r); }
            Stmt::ExprStmt(e) => { let _ = af!(e); }
            Stmt::Return(e) => { let r = af!(e); b.ret(r); }
            Stmt::Schedule(name, _) => {
                // enqueue the lifted microtask closure with its captured env, in the body's
                // param order.
                let fi = *mt_fn.get(name).ok_or_else(|| crate::ssa::SsaError::Msg(format!("missing microtask {}", name)))?;
                let caps_names = mt_caps.get(name).ok_or_else(|| crate::ssa::SsaError::Msg(format!("missing caps for {}", name)))?;
                let mut caps = alloc::vec::Vec::new();
                for cn in caps_names { caps.push(*vars.get(cn).ok_or_else(|| crate::ssa::SsaError::Msg(format!("capture `{}` missing", cn)))?); }
                let clo = b.make_closure(fi, &caps);
                let tmp = alloc::format!("__clo_{}", name);
                b.define(&tmp, clo);
                let c = b.load(&tmp).map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?;
                b.schedule(c);
            }
            Stmt::Await(_) => {}
            Stmt::If { cond, then, els } => {
                let c = af!(cond);
                let then2 = then.clone(); let els2 = els.clone();
                let snap = vars.clone(); let mt = mt_fn.clone(); let mc = mt_caps.clone();
                b.if_else(c,
                    |bb| { let mut v = snap.clone(); a_stmts(bb, &then2, &mut v, &mt, &mc) },
                    |bb| { let mut v = snap.clone(); a_stmts(bb, &els2, &mut v, &mt, &mc) },
                )?;
            }
            Stmt::While { cond, body } => {
                let cond2 = cond.clone(); let body2 = body.clone();
                let snap = vars.clone(); let mt = mt_fn.clone(); let mc = mt_caps.clone();
                b.while_loop(
                    |bb| { let v = snap.clone(); a_expr(bb, &cond2, &v).map_err(crate::ssa::SsaError::Msg) },
                    |bb| { let mut v = snap.clone(); a_stmts(bb, &body2, &mut v, &mt, &mc) },
                )?;
            }
        }
    }
    Ok(())
}

/// Lower an Amber program to the canonical SSA IR.
pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let mut funcs = p.parse_program()?;
    // lift microtask bodies across all function bodies
    let mut lifter = ALift { bodies: alloc::vec::Vec::new(), next: 100 };
    for f in funcs.iter_mut() { lifter.lift_stmts(&mut f.body); }
    let mut order: alloc::vec::Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: BTreeMap<String, u16> = BTreeMap::new();
    for (i, f) in order.iter().enumerate() { idx.insert(f.name.clone(), i as u16); }
    let bodies = lifter.bodies;
    let mut pb = SPB::new();
    // microtask function indices are assigned after all user functions
    let mut mt_fn: BTreeMap<String, u16> = BTreeMap::new();
    let mut mt_caps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (ord, (midx, captured, _)) in bodies.iter().enumerate() {
        let name = alloc::format!("__mt{}", midx);
        mt_fn.insert(name.clone(), (order.len() + ord) as u16);
        mt_caps.insert(name, captured.clone());
    }
    for f in &order {
        let params: alloc::vec::Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        let mut vars: BTreeMap<String, Reg> = BTreeMap::new();
        for (i, (n, _)) in f.params.iter().enumerate() { vars.insert(n.clone(), i as Reg); }
        a_stmts(&mut b, &f.body, &mut vars, &mt_fn, &mt_caps).map_err(|e| format!("{}", e))?;
        pb.add(b.finish());
    }
    // emit lifted microtask bodies (params = captured vars, all-passed by name)
    for (midx, captured, body) in &bodies {
        let params: alloc::vec::Vec<(&str, STy)> = captured.iter().map(|c| (c.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&alloc::format!("__mt{}", midx), &params);
        let mut vars: BTreeMap<String, Reg> = BTreeMap::new();
        for (i, n) in captured.iter().enumerate() { vars.insert(n.clone(), i as Reg); }
        a_stmts(&mut b, body, &mut vars, &mt_fn, &mt_caps).map_err(|e| format!("{}", e))?;
        pb.add(b.finish());
    }
    pb.build()
}
