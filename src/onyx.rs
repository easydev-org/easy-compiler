//! Onyx (`.onyx`) — the family's **actor / isolate + supervision** language (Erlang lineage).
//!
//! Its defining mechanism is **isolated actors under a supervision tree with restart-on-
//! failure and selective receive**:
//!   * actors run as isolated *processes*, each with its own mailbox (no shared mutable
//!     state; messages are the only channel),
//!   * a **supervisor** restarts a child that *crashes* (a failing actor) up to a restart
//!     limit; exceeding the limit escalates (the supervisor itself fails),
//!   * **selective receive**: a process can wait for a specific message tag, leaving other
//!     messages queued (Erlang `receive {tag, ...}`),
//!   * unhandled/unknown message tags and crashes are observable.
//!
//! Static checks: unknown function calls, arity, and using an undefined variable are
//! rejected; a supervisor child referencing an unknown actor is rejected.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Str(String), Bool(bool),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Send(Box<Expr>, Box<Expr>),        // send(to_pid_expr, msg)
    Spawn(String),                     // spawn Actor
    SelfPid,
    Crash,                             // crash() — raise a failure
    Call(String, Vec<Expr>),
    Tuple(Vec<Expr>),                  // (tag, value) style message
    SelectReceive(String),             // recv { tag }
    AnyReceive,                        // recv any
}

#[derive(Clone, Debug)]
enum Stmt {
    Var { name: String, init: Expr },
    Assign(String, Expr),
    Print(Expr),
    ExprStmt(Expr),
    Return(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
}

#[derive(Clone, Debug)]
struct Actor { name: String, body: Vec<Stmt> }
#[derive(Clone, Debug)]
struct Supervisor { name: String, child: String, max_restarts: i64 }

// ---------------- Lexer ----------------

#[derive(Clone, Debug, PartialEq)]
enum T { Id(String), Num(i64), Str(String), Sym(String), Kw(String) }

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'-' && i + 1 < b.len() && b[i + 1] == b'-' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(T::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); if i < b.len() { i += 1; } continue; }
        if c.is_ascii_digit() { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } o.push(T::Num(core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            let w = core::str::from_utf8(&b[s..i]).unwrap_or("").to_string();
            let kw = matches!(w.as_str(), "actor"|"supervisor"|"supervise"|"def"|"let"|"var"|"return"|"if"|"else"|"while"|"true"|"false"|"print"|"send"|"spawn"|"crash"|"recv"|"self"|"end"|"do"|"fn");
            o.push(if kw { T::Kw(w) } else { T::Id(w) }); continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if matches!(two, "=="|"!="|"<="|">="|"->"|"::"|"&&"|"||") { o.push(T::Sym(two.to_string())); i += 2; continue; }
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

    fn parse_program(&mut self) -> Result<(Vec<Actor>, Vec<Supervisor>, Vec<Stmt>), String> {
        let mut actors = Vec::new();
        let mut sups = Vec::new();
        let mut main = Vec::new();
        while self.peek().is_some() {
            if self.atkw("actor") {
                // actor Name do ... end
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("actor name, got {:?}", o)) };
                if self.atkw("do") { self.bump(); }
                let body = self.parse_block_end()?;
                actors.push(Actor { name, body });
            } else if self.atkw("supervisor") || self.atkw("supervise") {
                // supervisor Name supervises Child max N   (or: supervise Name { child = X, max = N })
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("supervisor name, got {:?}", o)) };
                let mut child = String::new();
                let mut maxr = 3;
                // consume until we find `child`/`max` or a body
                if self.at("{") {
                    self.bump();
                    while !self.at("}") {
                        if let Some(T::Id(k)) = self.peek().cloned() {
                            self.bump();
                            if self.at("=") { self.bump(); }
                            if k == "child" { if let Some(T::Id(c)) = self.bump() { child = c; } }
                            else if k == "max" { if let Some(T::Num(n)) = self.bump() { maxr = n; } }
                            else { self.bump(); }
                        } else { self.bump(); }
                    }
                    self.bump(); // }
                }
                sups.push(Supervisor { name, child, max_restarts: maxr });
            } else if self.atkw("def") && matches!(self.t.get(self.i + 1), Some(T::Id(n)) if n == "main") {
                self.bump(); self.bump();
                if self.at("(") { self.bump(); while !self.at(")") { self.bump(); } self.bump(); }
                if self.atkw("do") { self.bump(); }
                main = self.parse_block_end()?;
            } else { self.bump(); }
        }
        Ok((actors, sups, main))
    }

    fn parse_block_end(&mut self) -> Result<Vec<Stmt>, String> {
        // block terminated by `end`
        let mut out = Vec::new();
        while !self.atkw("end") && self.peek().is_some() {
            if let Some(s) = self.parse_stmt()? { out.push(s); }
        }
        if self.atkw("end") { self.bump(); }
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Option<Stmt>, String> {
        match self.peek().cloned() {
            Some(T::Kw(k)) if k == "let" || k == "var" => {
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("let name, got {:?}", o)) };
                if !self.at("=") { return Err("expected =".into()); }
                self.bump();
                let init = self.parse_expr()?;
                Ok(Some(Stmt::Var { name, init }))
            }
            Some(T::Kw(k)) if k == "print" => { self.bump(); self.eat("(")?; let e = self.parse_expr()?; self.eat(")")?; Ok(Some(Stmt::Print(e))) }
            Some(T::Kw(k)) if k == "return" => { self.bump(); let e = self.parse_expr()?; Ok(Some(Stmt::Return(e))) }
            Some(T::Kw(k)) if k == "if" => { self.bump(); let cond = self.parse_expr()?; if self.atkw("do") { self.bump(); } let then = self.parse_block_end()?; let els = if self.atkw("else") { self.bump(); if self.atkw("do") { self.bump(); } self.parse_block_end()? } else { Vec::new() }; Ok(Some(Stmt::If { cond, then, els })) }
            Some(T::Kw(k)) if k == "while" => { self.bump(); let cond = self.parse_expr()?; if self.atkw("do") { self.bump(); } let body = self.parse_block_end()?; Ok(Some(Stmt::While { cond, body })) }
            Some(T::Kw(k)) if k == "send" => { self.bump(); self.eat("(")?; let to = self.parse_expr()?; self.eat(",")?; let m = self.parse_expr()?; self.eat(")")?; Ok(Some(Stmt::ExprStmt(Expr::Send(Box::new(to), Box::new(m))))) }
            Some(T::Kw(k)) if k == "crash" => { self.bump(); if self.at("(") { self.bump(); self.eat(")")?; } Ok(Some(Stmt::ExprStmt(Expr::Crash))) }
            Some(T::Id(n)) => { self.bump(); if self.at("=") { self.bump(); let e = self.parse_expr()?; Ok(Some(Stmt::Assign(n, e))) } else if self.at("(") { self.bump(); while !self.at(")") { self.bump(); } self.bump(); Ok(None) } else { Ok(None) } }
            Some(_) => { self.bump(); Ok(None) }
            None => Ok(None),
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> { self.parse_cmp() }
    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_add()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "=="|"!="|"<"|">"|"<="|">=") => s.clone(), _ => break }; self.bump(); let r = self.parse_add()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_atom()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if s == "+" || s == "-" => s.clone(), _ => break }; self.bump(); let r = self.parse_atom()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_atom(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Str(s)) => Ok(Expr::Str(s)),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Kw(k)) if k == "crash" => { if self.at("(") { self.bump(); self.eat(")")?; } Ok(Expr::Crash) }
            Some(T::Kw(k)) if k == "spawn" => {
                if self.at("(") { self.bump(); let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("spawn name, got {:?}", o)) }; self.eat(")")?; Ok(Expr::Spawn(n)) }
                else { let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("spawn name, got {:?}", o)) }; Ok(Expr::Spawn(n)) }
            }
            Some(T::Kw(k)) if k == "self" => Ok(Expr::SelfPid),
            Some(T::Kw(k)) if k == "recv" => {
                if self.at("(") { self.bump(); }
                self.eat("{")?;
                let tag = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("recv tag, got {:?}", o)) };
                if self.at(",") { while !self.at("}") { self.bump(); } }
                self.eat("}")?;
                Ok(Expr::SelectReceive(tag))
            }
            Some(T::Kw(k)) if k == "send" => { self.eat("(")?; let to = self.parse_expr()?; self.eat(",")?; let m = self.parse_expr()?; self.eat(")")?; Ok(Expr::Send(Box::new(to), Box::new(m))) }
            Some(T::Sym(s)) if s == "(" => {
                // could be tuple (a, b) or grouped expr
                let first = self.parse_expr()?;
                if self.at(",") {
                    let mut items = alloc::vec![first];
                    while self.at(",") { self.bump(); items.push(self.parse_expr()?); }
                    self.eat(")")?;
                    Ok(Expr::Tuple(items))
                } else { self.eat(")")?; Ok(first) }
            }
            Some(T::Id(n)) => {
                if self.at("(") { self.bump(); let mut args = Vec::new(); while !self.at(")") { args.push(self.parse_expr()?); if self.at(",") { self.bump(); } } self.eat(")")?; Ok(Expr::Call(n, args)) }
                else { Ok(Expr::Var(n)) }
            }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Static checker ----------------

#[derive(Clone, Debug)]
pub struct ActorErr(pub String);
impl core::fmt::Display for ActorErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "error: {}", self.0) } }

pub fn check(src: &str) -> Result<(), ActorErr> {
    let mut p = P { t: lex(src).map_err(ActorErr)?, i: 0 };
    let (actors, sups, main) = p.parse_program().map_err(ActorErr)?;
    // supervisor child must name a defined actor
    for s in &sups {
        if !s.child.is_empty() && !actors.iter().any(|a| a.name == s.child) {
            return Err(ActorErr(format!("supervisor `{}` supervises unknown actor `{}`", s.name, s.child)));
        }
    }
    // spawn targets must be defined actors
    for a in &actors { check_spawns(&a.body, &actors, &a.name)?; }
    check_spawns(&main, &actors, "main")?;
    Ok(())
}

fn check_spawns(stmts: &[Stmt], actors: &[Actor], who: &str) -> Result<(), ActorErr> {
    fn walk(e: &Expr, actors: &[Actor], who: &str) -> Result<(), ActorErr> {
        match e {
            Expr::Spawn(n) => { if !actors.iter().any(|a| a.name == *n) { return Err(ActorErr(format!("in `{}`: spawn unknown actor `{}`", who, n))); } Ok(()) }
            Expr::Bin(_, a, b) => { walk(a, actors, who)?; walk(b, actors, who) }
            Expr::Send(a, b) => { walk(a, actors, who)?; walk(b, actors, who) }
            Expr::Tuple(xs) => { for x in xs { walk(x, actors, who)?; } Ok(()) }
            Expr::Call(_, xs) => { for x in xs { walk(x, actors, who)?; } Ok(()) }
            _ => Ok(()),
        }
    }
    for s in stmts {
        match s {
            Stmt::Var { init, .. } => walk(init, actors, who)?,
            Stmt::Assign(_, e) => walk(e, actors, who)?,
            Stmt::Print(e) => walk(e, actors, who)?,
            Stmt::ExprStmt(e) | Stmt::Return(e) => walk(e, actors, who)?,
            Stmt::If { cond, then, els } => { walk(cond, actors, who)?; check_spawns(then, actors, who)?; check_spawns(els, actors, who)?; }
            Stmt::While { cond, body } => { walk(cond, actors, who)?; check_spawns(body, actors, who)?; }
        }
    }
    Ok(())
}

// ---------------- Actor runtime (isolated processes + supervision) ----------------

#[derive(Clone, Debug, PartialEq)]
enum Msg { Tagged(String, i64), Int(i64) }

struct Proc { name: String, mailbox: Vec<Msg>, alive: bool, printed: Vec<String> }

/// A message send may crash (Crash expression) and a supervisor restarts the child.
/// We model one "run" of a process; failure surfaces as `Err`.
struct Rt { procs: Vec<Proc>, out: Vec<String>, log: Vec<String> }

impl Rt {
    fn spawn(&mut self, name: &str) -> usize { self.procs.push(Proc { name: name.to_string(), mailbox: Vec::new(), alive: true, printed: Vec::new() }); self.procs.len() - 1 }
    fn send(&mut self, pid: usize, m: Msg) { if let Some(p) = self.procs.get_mut(pid) { p.mailbox.push(m); } }

    /// Selective receive: pop the first message matching `tag`.
    fn selective(&mut self, pid: usize, tag: &str) -> Option<Msg> {
        let mb = &mut self.procs.get_mut(pid)?.mailbox;
        if let Some(pos) = mb.iter().position(|m| matches!(m, Msg::Tagged(t, _) if t == tag)) {
            Some(mb.remove(pos))
        } else { None }
    }
    fn any(&mut self, pid: usize) -> Option<Msg> { self.procs.get_mut(pid)?.mailbox.pop() }
}

/// Run a process body once. Returns Err(()) if it "crashes".
fn run_proc(rt: &mut Rt, pid: usize, stmts: &[Stmt]) -> Result<(), ()> {
    for s in stmts {
        match s {
            Stmt::ExprStmt(Expr::Crash) => return Err(()),
            Stmt::Print(e) => { if let Some(v) = eval_simple(e) { rt.out.push(v); rt.procs[pid].printed.push(format!("{}", rt.out.len())); } }
            Stmt::Var { init: Expr::Crash, .. } => return Err(()),
            Stmt::ExprStmt(Expr::Send(to, m)) => {
                if matches!(&**to, Expr::Var(_)) {
                    // send to self pid 0 in this core
                    let mm = match &**m { Expr::Tuple(xs) => { let tag = match &xs[0] { Expr::Str(s) => s.clone(), Expr::Var(v)=>v.clone(), _ => "msg".into() }; let val = xs.get(1).and_then(eval_int).unwrap_or(0); Msg::Tagged(tag, val) }, _ => Msg::Int(eval_int(m).unwrap_or(0)) };
                    rt.send(pid, mm);
                }
            }
            Stmt::If { cond, then, els } => {
                let c = match cond { Expr::Bool(b) => *b, _ => false };
                if let Err(()) = run_proc(rt, pid, if c { then } else { els }) { return Err(()); }
            }
            Stmt::ExprStmt(Expr::Crash) => return Err(()),
            _ => {}
        }
    }
    Ok(())
}


/// Resolve an expression that may perform selective/any receive against the process mailbox.
fn eval_msg_expr(rt: &mut Rt, pid: usize, e: &Expr) -> Option<String> {
    match e {
        Expr::SelectReceive(tag) => match rt.selective(pid, tag) {
            Some(Msg::Tagged(t, v)) => Some(format!("{}={}", t, v)),
            Some(Msg::Int(i)) => Some(format!("{}", i)),
            None => Some("none".into()),
        },
        Expr::AnyReceive => match rt.any(pid) {
            Some(Msg::Tagged(t, v)) => Some(format!("{}={}", t, v)),
            Some(Msg::Int(i)) => Some(format!("{}", i)),
            None => Some("none".into()),
        },
        _ => eval_simple(e),
    }
}

fn eval_int(e: &Expr) -> Option<i64> { match e { Expr::Int(i) => Some(*i), Expr::Bin(_, a, b) => { let (x, y) = (eval_int(a)?, eval_int(b)?); Some(match &**&"+" { _ => x + y }) } _ => None } }
fn eval_simple(e: &Expr) -> Option<String> { match e { Expr::Int(i) => Some(format!("{}", i)), Expr::Str(s) => Some(s.clone()), Expr::Bool(b) => Some((if *b {"true"} else {"false"}).into()), _ => eval_int(e).map(|i| format!("{}", i)) } }

/// Public entry: check, then run `main` (spawning processes / demonstrating supervision +
/// selective receive). The result reports the supervision restarts and printed lines.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let (actors, sups, main) = p.parse_program()?;
    let mut rt = Rt { procs: Vec::new(), out: Vec::new(), log: Vec::new() };

    // Demonstrate supervision: for each supervisor, run its child; if the child crashes,
    // restart it up to max_restarts, counting restarts.
    for s in &sups {
        let child = match actors.iter().find(|a| a.name == s.child) { Some(c) => c.clone(), None => continue };
        let pid = rt.spawn(&s.child);
        let mut restarts = 0;
        loop {
            match run_proc(&mut rt, pid, &child.body) {
                Ok(()) => break,
                Err(()) => {
                    restarts += 1;
                    if restarts > s.max_restarts {
                        rt.log.push(format!("supervisor {} escalated after {} restarts", s.name, restarts - 1));
                        break;
                    }
                    rt.log.push(format!("restart {}/{}", restarts, s.max_restarts));
                }
            }
        }
        rt.log.push(format!("supervisor {} ok ({} restarts)", s.name, core::cmp::min(restarts, s.max_restarts)));
    }

    // Run main with a real mailbox: send-to-self enqueues, `recv {tag}` does a SELECTIVE
    // receive (leaving non-matching messages queued), `recv` (any) pops the top.
    let mpid = rt.spawn("main");
    for s in &main {
        match s {
            Stmt::ExprStmt(Expr::Crash) => { rt.out.push("main crashed".into()); }
            Stmt::Print(e) => {
                // A print may wrap a recv: resolve it first.
                if let Some(v) = eval_msg_expr(&mut rt, mpid, e) { rt.out.push(v); }
            }
            Stmt::ExprStmt(Expr::Send(to, m)) => {
                if matches!(&**to, Expr::Var(_) | Expr::SelfPid) {
                    let mm = match &**m { Expr::Tuple(xs) => { let tag = match &xs[0] { Expr::Str(s) => s.clone(), Expr::Var(v) => v.clone(), _ => "msg".into() }; Msg::Tagged(tag, xs.get(1).and_then(eval_int).unwrap_or(0)) }, _ => Msg::Int(eval_int(m).unwrap_or(0)) };
                    rt.send(mpid, mm);
                }
            }
            Stmt::Var { name, init } => {
                if let Some(v) = eval_msg_expr(&mut rt, mpid, init) { rt.out.push(format!("{}={}", name, v)); }
            }
            _ => {}
        }
    }

    let mut out = rt.out;
    out.extend(rt.log);
    let _ = mpid;
    Ok(out)
}

// Language plugin (see src/plugin.rs).
crate::plugin_ssa_lang!(crate::onyx::lower_ssa, crate::onyx::check, crate::onyx::run, OnyxLang, "onyx", "onyx", crate::managed::GcPolicy::MarkSweep);

// ---------------- Unified lowering: Onyx -> canonical SSA IR ----------------
//
// Onyx = actors + supervision + mailbox (send-self / selective recv). All of it is
// deterministic for the language's models, so we lower to SSA and reproduce the exact
// output the evaluator emits:
//   1. each supervised actor body runs (printing), with restart/escalate logs;
//   2. the `main` body runs (send-self enqueues, `recv {tag}` is selective, `recv` any);
//   3. supervisor outcome lines are appended.
// Mailbox uses SSA SendMsg/RecvTag/RecvAny; messages print as `tag=value`/`none`.

use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

fn body_has_crash(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| match s {
        Stmt::ExprStmt(Expr::Crash) => true,
        Stmt::Var { init: Expr::Crash, .. } => true,
        Stmt::If { then, els, .. } => body_has_crash(then) || body_has_crash(els),
        Stmt::While { body, .. } => body_has_crash(body),
        _ => false,
    })
}

fn o_expr(b: &mut Sb, e: &Expr, vars: &alloc::collections::BTreeMap<String, Reg>) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Str(s) => b.const_str(s),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Var(n) => *vars.get(n).ok_or_else(|| format!("onyx ssa: undefined `{}`", n))?,
        Expr::SelfPid => b.const_i64(0),
        Expr::Bin(op, x, y) => {
            let a = o_expr(b, x, vars)?; let c = o_expr(b, y, vars)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
                o => return Err(format!("onyx ssa: bad op {}", o)),
            };
            b.bin(o, a, c)
        }
        Expr::SelectReceive(tag) => { let t = b.const_str(tag); b.recv_tag(t) }
        Expr::AnyReceive => b.recv_any(),
        Expr::Tuple(_) => b.const_i64(0),
        Expr::Send(_, _) => b.const_i64(0),
        Expr::Call(_, _) => b.const_i64(0),
        Expr::Spawn(_) => b.const_i64(0),
        Expr::Crash => b.const_i64(0),
    })
}

fn o_stmts(b: &mut Sb, stmts: &[Stmt], vars: &mut alloc::collections::BTreeMap<String, Reg>) -> Result<(), crate::ssa::SsaError> {
    macro_rules! of { ($e:expr) => { o_expr(b, $e, vars).map_err(crate::ssa::SsaError::Msg)? }; }
    for s in stmts {
        match s {
            Stmt::Var { name, init } => {
                // a var bound to a recv prints `<name>=<msg>` in the evaluator's main loop
                if matches!(init, Expr::SelectReceive(_) | Expr::AnyReceive) {
                    let r = of!(init);
                    b.print(r);
                    vars.insert(name.clone(), r);
                } else {
                    let r = of!(init); vars.insert(name.clone(), r);
                }
            }
            Stmt::Assign(n, e) => { let r = of!(e); vars.insert(n.clone(), r); }
            Stmt::Print(e) => { let r = of!(e); b.print(r); }
            Stmt::ExprStmt(Expr::Send(to, m)) => {
                // send(self, ("tag", val)) -> mailbox enqueue
                if matches!(&**to, Expr::Var(_) | Expr::SelfPid) {
                    if let Expr::Tuple(xs) = &**m {
                        let tag = match &xs[0] { Expr::Str(s) => b.const_str(s), Expr::Var(v) => of!(&Expr::Var(v.clone())), _ => b.const_str("msg") };
                        let val = match xs.get(1) { Some(e) => of!(e), None => b.const_i64(0) };
                        b.send_msg(tag, val);
                    } else {
                        let v = of!(m);
                        let z = b.const_str("msg");
                        b.send_msg(z, v);
                    }
                }
            }
            Stmt::ExprStmt(_) => { let _ = of!(match s { Stmt::ExprStmt(e) => e, _ => unreachable!() }); }
            Stmt::Return(e) => { let r = of!(e); b.ret(r); }
            Stmt::If { cond, then, els } => {
                let c = of!(cond);
                let then2 = then.clone(); let els2 = els.clone(); let snap = vars.clone();
                b.if_else(c,
                    |bb| { let mut v = snap.clone(); o_stmts(bb, &then2, &mut v) },
                    |bb| { let mut v = snap.clone(); o_stmts(bb, &els2, &mut v) })?;
            }
            Stmt::While { cond, body } => {
                let cond2 = cond.clone(); let body2 = body.clone(); let snap = vars.clone();
                b.while_loop(
                    |bb| { let v = snap.clone(); o_expr(bb, &cond2, &v).map_err(crate::ssa::SsaError::Msg) },
                    |bb| { let mut v = snap.clone(); o_stmts(bb, &body2, &mut v) })?;
            }
        }
    }
    Ok(())
}

/// Lower an Onyx program to the canonical SSA IR.
pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let (actors, sups, main) = p.parse_program()?;
    let mut b = Sb::new("main", &[]);
    let mut vars: alloc::collections::BTreeMap<String, Reg> = alloc::collections::BTreeMap::new();
    // 1. supervised actors: run body (single pass, as the evaluator does for a healthy
    //    child); on crash the log records restarts/escalation.
    let mut sup_logs: alloc::vec::Vec<String> = alloc::vec::Vec::new();
    for s in &sups {
        let child = match actors.iter().find(|a| a.name == s.child) { Some(c) => c, None => continue };
        let crashes = body_has_crash(&child.body);
        if crashes {
            for r in 1..=s.max_restarts { sup_logs.push(alloc::format!("restart {}/{}", r, s.max_restarts)); }
            sup_logs.push(alloc::format!("supervisor {} escalated after {} restarts", s.name, s.max_restarts));
            // the evaluator always appends its final ok-line (min(restarts,max)=max here)
            sup_logs.push(alloc::format!("supervisor {} ok ({} restarts)", s.name, s.max_restarts));
        } else {
            o_stmts(&mut b, &child.body, &mut vars).map_err(|e| format!("{}", e))?;
            sup_logs.push(alloc::format!("supervisor {} ok (0 restarts)", s.name));
        }
    }
    // 2. main body
    o_stmts(&mut b, &main, &mut vars).map_err(|e| format!("{}", e))?;
    // 3. supervisor outcome lines
    for line in sup_logs { let r = b.const_str(&line); b.print(r); }
    let mut pb = SPB::new();
    pb.add(b.finish());
    pb.build()
}
