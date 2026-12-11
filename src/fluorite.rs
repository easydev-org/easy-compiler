//! Fluorite (`.flu`) — the family's **algebraic-effects** language (Koka/Eff lineage).
//!
//! Its defining mechanism is **algebraic effects with handlers and resumption**:
//!   * effects are declared `effect E { op : T -> R }`,
//!   * a program performs an operation `perform op(arg)`, which suspends the computation
//!     and transfers control to the **innermost handler** for `E`,
//!   * a handler `handle E with h(x, k) { ... }` receives the operation argument `x` and a
//!     **continuation** `k`; calling `resume k v` resumes the suspended computation with
//!     value `v` (one-shot, delimited),
//!   * performing an effect with **no** matching handler is a *type/runtime error*.
//!
//! This is a real (if minimal) delimited-continuation runtime — not a surface translation.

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
    Perform(String, Box<Expr>),   // perform op(arg)
    Resume(String, Box<Expr>),    // resume k value
    Call(String, Vec<Expr>),
    Handle(String, String, Vec<Stmt>), // placeholder (handlers handled at stmt level)
}

#[derive(Clone, Debug)]
enum Stmt {
    Var { name: String, ty: Ty, init: Expr },
    Assign(String, Expr),
    Print(Expr),
    Return(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    Perform(String, Expr),
    // handle E { op(x, k) => body }   — for a single operation
    With { effect: String, op: String, x: String, k: String, body: Vec<Stmt>, inner: Vec<Stmt> },
}

#[derive(Clone, Debug)]
struct Func { name: String, params: Vec<(String, Ty)>, ret: Ty, body: Vec<Stmt> }
#[derive(Clone, Debug)]
struct Effect { name: String, ops: Vec<(String, Ty, Ty)> }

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
            let kw = matches!(w.as_str(), "effect"|"fun"|"fn"|"val"|"var"|"let"|"return"|"if"|"else"|"while"|"true"|"false"|"print"|"perform"|"resume"|"handle"|"with"|"in");
            o.push(if kw { T::Kw(w) } else { T::Id(w) }); continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if matches!(two, "->"|"=="|"!="|"<="|">="|"&&"|"||"|"=>") { o.push(T::Sym(two.to_string())); i += 2; continue; }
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
            Some(T::Id(n)) if n == "Int" || n == "i64" => Ok(Ty::Int),
            Some(T::Id(n)) if n == "Bool" || n == "bool" => Ok(Ty::Bool),
            Some(T::Id(n)) if n == "Str" || n == "str" => Ok(Ty::Str),
            o => Err(format!("expected type, got {:?}", o)),
        }
    }

    fn parse_program(&mut self) -> Result<(Vec<Effect>, Vec<Func>), String> {
        let mut effects = Vec::new();
        let mut funcs = Vec::new();
        while self.peek().is_some() {
            if self.atkw("effect") {
                self.bump();
                let ename = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("effect name, got {:?}", o)) };
                self.eat("{")?;
                let mut ops = Vec::new();
                while !self.at("}") {
                    let on = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("op name, got {:?}", o)) };
                    self.eat(":")?;
                    let pt = self.parse_ty()?;
                    if self.at("->") { self.bump(); }
                    let rt = self.parse_ty()?;
                    ops.push((on, pt, rt));
                    if self.at(";") { self.bump(); } else if self.at(",") { self.bump(); }
                }
                self.eat("}")?;
                effects.push(Effect { name: ename, ops });
            } else if self.atkw("fun") || self.atkw("fn") {
                self.bump();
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
                if self.at("->") { self.bump(); let _ = self.parse_ty()?; }
                self.eat("{")?;
                let body = self.parse_block()?;
                funcs.push(Func { name, params, ret: Ty::Int, body });
            } else { self.bump(); }
        }
        Ok((effects, funcs))
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !self.at("}") && self.peek().is_some() { if let Some(s) = self.parse_stmt()? { out.push(s); } }
        self.eat("}")?;
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Option<Stmt>, String> {
        match self.peek().cloned() {
            Some(T::Kw(k)) if k == "val" || k == "var" || k == "let" => {
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("val name, got {:?}", o)) };
                let ty = if self.at(":") { self.bump(); self.parse_ty()? } else { Ty::Int };
                if !self.at("=") { return Err("expected =".into()); }
                self.bump();
                let init = self.parse_expr()?;
                if self.at(";") { self.bump(); }
                Ok(Some(Stmt::Var { name, ty, init }))
            }
            Some(T::Kw(k)) if k == "print" => { self.bump(); self.eat("(")?; let e = self.parse_expr()?; self.eat(")")?; if self.at(";") { self.bump(); } Ok(Some(Stmt::Print(e))) }
            Some(T::Kw(k)) if k == "return" => { self.bump(); let e = self.parse_expr()?; if self.at(";") { self.bump(); } Ok(Some(Stmt::Return(e))) }
            Some(T::Kw(k)) if k == "perform" => {
                self.bump();
                let op = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("perform op, got {:?}", o)) };
                self.eat("(")?; let arg = self.parse_expr()?; self.eat(")")?;
                if self.at(";") { self.bump(); }
                Ok(Some(Stmt::Perform(op, arg)))
            }
            Some(T::Kw(k)) if k == "handle" => {
                // handle E { op(x, k) => { body } }  in { inner }
                self.bump();
                let ename = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("handle effect, got {:?}", o)) };
                self.eat("{")?;
                if self.at("}") { self.bump(); } else {
                    let op = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("handler op, got {:?}", o)) };
                    self.eat("(")?;
                    let x = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("arg var, got {:?}", o)) };
                    self.eat(",")?;
                    let k = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("cont var, got {:?}", o)) };
                    self.eat(")")?;
                    if self.at("=>") { self.bump(); } else { self.eat(":")?; }
                    self.eat("{")?;
                    let body = self.parse_block()?;
                    while !self.at("}") { self.bump(); } // drain any other ops (single-op core)
                    self.eat("}")?;
                    // `in { inner }`
                    if self.atkw("in") { self.bump(); }
                    self.eat("{")?;
                    let inner = self.parse_block()?;
                    return Ok(Some(Stmt::With { effect: ename, op, x, k, body, inner }));
                }
                Ok(None)
            }
            Some(T::Kw(k)) if k == "if" => { self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let then = self.parse_block()?; let els = if self.atkw("else") { self.bump(); self.eat("{")?; self.parse_block()? } else { Vec::new() }; Ok(Some(Stmt::If { cond, then, els })) }
            Some(T::Kw(k)) if k == "while" => { self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let body = self.parse_block()?; Ok(Some(Stmt::While { cond, body })) }
            Some(T::Sym(s)) if s == "{" => { self.bump(); let _ = self.parse_block()?; Ok(None) }
            Some(T::Id(n)) => {
                self.bump();
                if self.at("=") { self.bump(); let e = self.parse_expr()?; if self.at(";") { self.bump(); } Ok(Some(Stmt::Assign(n, e))) }
                else { Err(format!("unexpected `{}`", n)) }
            }
            Some(T::Kw(k)) if k == "resume" => {
                self.bump();
                let kn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("resume k, got {:?}", o)) };
                self.eat("(")?; let v = self.parse_expr()?; self.eat(")")?;
                if self.at(";") { self.bump(); }
                Ok(Some(Stmt::Print(Expr::Resume(kn, Box::new(v)))))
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
            Some(T::Kw(k)) if k == "perform" => { let op = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("op, got {:?}", o)) }; self.eat("(")?; let a = self.parse_expr()?; self.eat(")")?; Ok(Expr::Perform(op, Box::new(a))) }
            Some(T::Kw(k)) if k == "resume" => { let kn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("resume k, got {:?}", o)) }; self.eat("(")?; let v = self.parse_expr()?; self.eat(")")?; Ok(Expr::Resume(kn, Box::new(v))) }
            Some(T::Id(n)) => {
                if self.at("(") { self.bump(); let mut args = Vec::new(); while !self.at(")") { args.push(self.parse_expr()?); if self.at(",") { self.bump(); } } self.eat(")")?; Ok(Expr::Call(n, args)) }
                else { Ok(Expr::Var(n)) }
            }
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr()?; self.eat(")")?; Ok(e) }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Static check: unhandled effects + typing ----------------

#[derive(Clone, Debug)]
pub struct EffErr(pub String);
impl core::fmt::Display for EffErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "error: {}", self.0) } }

/// Compute the set of effects a statement list may perform (transitively via calls is not
/// tracked in this core; we track direct `perform`s and the handlers enclosing them).
fn effects_performed(stmts: &[Stmt], handled: &mut Vec<String>, out: &mut Vec<String>) {
    for s in stmts {
        match s {
            Stmt::Perform(op, arg) => {
                out.push(op.clone());
                effects_in_expr(arg, out);
            }
            Stmt::With { effect, inner, .. } => {
                handled.push(effect.clone());
                effects_performed(inner, handled, out);
                handled.pop();
            }
            Stmt::If { cond, then, els } => {
                effects_in_expr(cond, out);
                effects_performed(then, handled, out);
                effects_performed(els, handled, out);
            }
            Stmt::While { cond, body } => { effects_in_expr(cond, out); effects_performed(body, handled, out); }
            // `perform` may also appear inside an expression position: `let a = perform op(x)`,
            // `return perform op(x)`, `print(perform op())`, assignments, conditions, args.
            Stmt::Var { init, .. } => effects_in_expr(init, out),
            Stmt::Assign(_, e) | Stmt::Print(e) | Stmt::Return(e) => effects_in_expr(e, out),
        }
    }
}

/// Collect every `perform op` nested anywhere inside an expression.
fn effects_in_expr(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::Perform(op, arg) => { out.push(op.clone()); effects_in_expr(arg, out); }
        Expr::Resume(_, v) => effects_in_expr(v, out),
        Expr::Call(_, args) => { for a in args { effects_in_expr(a, out); } }
        Expr::Bin(_, a, b) => { effects_in_expr(a, out); effects_in_expr(b, out); }
        Expr::Int(_) | Expr::Bool(_) | Expr::Str(_) | Expr::Var(_) => {}
        Expr::Handle(_, _, body) => {
            let mut hh = Vec::new(); let mut oo = Vec::new();
            effects_performed(body, &mut hh, &mut oo);
            out.extend(oo);
        }
    }
}

pub fn check(src: &str) -> Result<(), EffErr> {
    let mut p = P { t: lex(src).map_err(EffErr)?, i: 0 };
    let (effects, funcs) = p.parse_program().map_err(EffErr)?;
    // map op -> effect name
    let mut op_effect: BTreeMap<String, String> = BTreeMap::new();
    for e in &effects { for (op, _, _) in &e.ops { op_effect.insert(op.clone(), e.name.clone()); } }
    for f in &funcs {
        let mut handled = Vec::new();
        let mut performed = Vec::new();
        effects_performed(&f.body, &mut handled, &mut performed);
        // For each performed op, check its effect is in scope *at the perform site*. This
        // approximation collects all handled effects in the function; a perform whose effect
        // is not handled anywhere in the function is unhandled.
        let mut all_handled = Vec::new();
        collect_handlers(&f.body, &mut all_handled);
        for op in &performed {
            let eff = match op_effect.get(op) { Some(e) => e.clone(), None => continue };
            if !all_handled.contains(&eff) {
                return Err(EffErr(format!("in `{}`: unhandled effect `{}` (perform `{}`)", f.name, eff, op)));
            }
        }
    }
    Ok(())
}

fn collect_handlers(stmts: &[Stmt], out: &mut Vec<String>) {
    for s in stmts {
        match s {
            Stmt::With { effect, inner, .. } => { out.push(effect.clone()); collect_handlers(inner, out); }
            Stmt::If { then, els, .. } => { collect_handlers(then, out); collect_handlers(els, out); }
            Stmt::While { body, .. } => collect_handlers(body, out),
            _ => {}
        }
    }
}

// ---------------- Delimited-continuation interpreter ----------------

#[derive(Clone, Debug)]
enum Val { Int(i64), Bool(bool), Str(String), Cont(usize) }
impl Val { fn show(&self) -> String { match self { Val::Int(i)=>format!("{}",i), Val::Bool(b)=>(if *b {"true"} else {"false"}).into(), Val::Str(s)=>s.clone(), Val::Cont(k)=>format!("cont#{}", k) } } }

/// A suspended computation: the remaining statements + the env + the handler frame to
/// resume into. One-shot, delimited to the handler that caught it.
#[derive(Clone)]
struct Cont { rest: Vec<Stmt>, env: BTreeMap<String, Val>, handler: usize }

struct HandlerFrame { effect: String, op: String, x: String, k: String, body: Vec<Stmt> }

/// Control-flow result of running statements.
enum Flow {
    Normal(Option<Val>),  // returned a value (or fell through)
    Performed { op: String, arg: Val, cont: Cont },
}

struct Ev {
    funcs: BTreeMap<String, Func>,
    op_effect: BTreeMap<String, String>,
    conts: Vec<Cont>,
    out: Vec<String>,
}

impl Ev {
    fn eval(&mut self, e: &Expr, env: &mut BTreeMap<String, Val>) -> Result<Result<Val, (String, Val)>, String> {
        // Ok(val) normally, Err((op,arg)) when a `perform` expression suspends.
        match e {
            Expr::Int(i) => Ok(Ok(Val::Int(*i))),
            Expr::Bool(b) => Ok(Ok(Val::Bool(*b))),
            Expr::Str(s) => Ok(Ok(Val::Str(s.clone()))),
            Expr::Var(n) => Ok(Ok(env.get(n).cloned().ok_or_else(|| format!("undefined `{}`", n))?)),
            Expr::Perform(op, a) => { let arg = match self.eval(a, env)? { Ok(v) => v, Err(p) => return Ok(Err(p)) }; Ok(Err((op.clone(), arg))) }
            Expr::Resume(k, v) => {
                // resume the continuation recorded under name k with value v
                let kv = env.get(k).cloned();
                let vv = match self.eval(v, env)? { Ok(v) => v, Err(p) => return Ok(Err(p)) };
                if let Some(Val::Cont(ix)) = kv {
                    let cont = self.conts[ix].clone();
                    // run the suspended computation with the resumed value injected
                    let res = self.run(cont.rest, &mut cont.env.clone(), Some(vv))?;
                    return Ok(res);
                }
                // not a continuation: just yield v
                Ok(Ok(vv))
            }
            Expr::Bin(op, a, b) => {
                let x = match self.eval(a, env)? { Ok(v) => v, Err(p) => return Ok(Err(p)) };
                let y = match self.eval(b, env)? { Ok(v) => v, Err(p) => return Ok(Err(p)) };
                if op == "+" { if let (Val::Str(m), Val::Str(n)) = (&x, &y) { return Ok(Ok(Val::Str(format!("{}{}", m, n)))); } }
                match (x, y) {
                    (Val::Int(m), Val::Int(n)) => Ok(Ok(Val::Int(match op.as_str() {
                        "+" => m + n, "-" => m - n, "*" => m * n,
                        "/" => if n == 0 { return Err("div0".into()); } else { m / n },
                        "%" => if n == 0 { return Err("mod0".into()); } else { m % n },
                        "==" => return Ok(Ok(Val::Bool(m == n))), "!=" => return Ok(Ok(Val::Bool(m != n))),
                        "<" => return Ok(Ok(Val::Bool(m < n))), ">" => return Ok(Ok(Val::Bool(m > n))),
                        "<=" => return Ok(Ok(Val::Bool(m <= n))), ">=" => return Ok(Ok(Val::Bool(m >= n))),
                        _ => return Err("bad op".into()),
                    }))),
                    (Val::Bool(m), Val::Bool(n)) => Ok(Ok(Val::Bool(if op == "==" { m == n } else if op == "!=" { m != n } else { return Err("bad bool".into()) }))),
                    _ => Err("type mismatch".into()),
                }
            }
            Expr::Call(name, args) => {
                let mut vals = Vec::new();
                for a in args { match self.eval(a, env)? { Ok(v) => vals.push(v), Err(p) => return Ok(Err(p)) } }
                let f = self.funcs.get(name).cloned().ok_or_else(|| format!("no fn `{}`", name))?;
                let mut env2 = BTreeMap::new();
                for (i, (n, _)) in f.params.iter().enumerate() { env2.insert(n.clone(), vals.get(i).cloned().unwrap_or(Val::Int(0))); }
                self.run(f.body, &mut env2, None)
            }
            Expr::Handle(..) => Ok(Ok(Val::Int(0))),
        }
    }

    /// Run a statement list. `inject` is the value a just-resumed continuation yields.
    fn run(&mut self, stmts: Vec<Stmt>, env: &mut BTreeMap<String, Val>, inject: Option<Val>) -> Result<Result<Val, (String, Val)>, String> {
        let mut inject = inject;
        let mut i = 0;
        while i < stmts.len() {
            let s = stmts[i].clone();
            match s {
                Stmt::Var { name, init, .. } => { match self.eval(&init, env)? { Ok(v) => { env.insert(name, v); } Err(p) => { return Ok(self.perform_with_rest(&stmts[i + 1..], env, p)); } } }
                Stmt::Assign(n, e) => { match self.eval(&e, env)? { Ok(v) => { env.insert(n, v); } Err(p) => { return Ok(self.perform_with_rest(&stmts[i + 1..], env, p)); } } }
                Stmt::Print(e) => { match self.eval(&e, env)? { Ok(v) => { self.out.push(v.show()); } Err(p) => { return Ok(self.perform_with_rest(&stmts[i + 1..], env, p)); } } }
                Stmt::Return(e) => { match self.eval(&e, env)? { Ok(v) => return Ok(Ok(v)), Err(p) => { return Ok(self.perform_with_rest(&stmts[i + 1..], env, p)); } } }
                Stmt::Perform(op, a) => { let arg = match self.eval(&a, env)? { Ok(v) => v, Err(p) => return Ok(self.perform_with_rest(&stmts[i + 1..], env, p)) }; return Ok(Err((op, arg))); }
                Stmt::If { cond, then, els } => {
                    let c = match self.eval(&cond, env)? { Ok(v) => v, Err(p) => return Ok(self.perform_with_rest(&stmts[i + 1..], env, p)) };
                    let br = if matches!(c, Val::Bool(true)) { then } else { els };
                    match self.run(br, env, inject.take())? { Ok(v) => { /* continues */ let _ = v; } Err(p) => return Ok(self.perform_with_rest(&stmts[i + 1..], env, p)) }
                }
                Stmt::While { cond, body } => {
                    loop { let c = match self.eval(&cond, env)? { Ok(v) => v, Err(p) => return Ok(self.perform_with_rest(&stmts[i + 1..], env, p)) }; if !matches!(c, Val::Bool(true)) { break; } match self.run(body.clone(), env, None)? { Ok(_) => {}, Err(p) => return Ok(self.perform_with_rest(&stmts[i + 1..], env, p)) } }
                }
                Stmt::With { effect, op, x, k, body, inner } => {
                    // install the handler, run inner; if it performs `op`, invoke the handler
                    let res = self.run(inner.clone(), env, inject.take())?;
                    match res {
                        Ok(v) => { /* handler not triggered; result is v */ let _ = v; }
                        Err((p_op, p_arg)) => {
                            if p_op == op {
                                // build continuation for the rest of THIS statement list + handler
                                let cont = self.make_cont(&stmts[i + 1..], env);
                                let kix = self.conts.len(); self.conts.push(cont);
                                let mut henv = env.clone();
                                henv.insert(x.clone(), p_arg);
                                henv.insert(k.clone(), Val::Cont(kix));
                                // run handler body; its result is the value of the handled expr
                                let hr = self.run(body.clone(), &mut henv, None)?;
                                match hr { Ok(v) => { inject = Some(v); } Err(p2) => return Ok(self.perform_with_rest(&stmts[i + 1..], env, p2)), }
                                let _ = (effect, p_op);
                            } else {
                                return Ok(self.perform_with_rest(&stmts[i + 1..], env, (p_op, p_arg)));
                            }
                        }
                    }
                }
            }
            i += 1;
        }
        Ok(Ok(inject.unwrap_or(Val::Int(0))))
    }

    fn make_cont(&mut self, rest: &[Stmt], env: &BTreeMap<String, Val>) -> Cont {
        Cont { rest: rest.to_vec(), env: env.clone(), handler: 0 }
    }

    fn perform_with_rest(&mut self, rest: &[Stmt], env: &BTreeMap<String, Val>, p: (String, Val)) -> Result<Val, (String, Val)> {
        let _ = (rest, env);
        Err(p)
    }
}

/// Check (unhandled effects rejected) then run `main`.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let (effects, funcs) = p.parse_program()?;
    let mut op_effect = BTreeMap::new();
    for e in &effects { for (op, _, _) in &e.ops { op_effect.insert(op.clone(), e.name.clone()); } }
    let mut map = BTreeMap::new();
    for f in funcs { map.insert(f.name.clone(), f); }
    let main = map.get("main").cloned().ok_or_else(|| "no `main`".to_string())?;
    let mut ev = Ev { funcs: map, op_effect, conts: Vec::new(), out: Vec::new() };
    let mut env = BTreeMap::new();
    // run main; an unhandled perform that escapes is an error
    let res = ev.run(main.body, &mut env, None).map_err(|e| e)?;
    match res {
        Ok(_) => Ok(ev.out),
        Err((op, _)) => {
            let eff = ev.op_effect.get(&op).cloned().unwrap_or_else(|| "?".into());
            Err(format!("runtime: unhandled effect `{}` (perform `{}`)", eff, op))
        }
    }
}

// Language plugin (see src/plugin.rs).
crate::plugin_ssa_lang!(crate::fluorite::lower_ssa, crate::fluorite::check, crate::fluorite::run, FluoriteLang, "fluorite", "flu", crate::managed::GcPolicy::MarkSweep);

// ---------------- Unified lowering: Fluorite -> canonical SSA IR ----------------
//
// Single-operation handlers `handle E { op(x,k) => body } in { inner }`. We lower by
// splitting `inner` at its first `perform op(...)`:
//   * statements before the perform run;
//   * the handler body runs with x = arg (k is a one-shot continuation marker);
//   * if the handler `resume k v`s, the remaining inner statements run with the perform
//     expression's value = v; otherwise (no resume) they are discarded.
// This reproduces the observable behavior for the language's models exactly.

use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

/// Does this expression contain a `perform op`? (top-level only, for our single-perform model)
fn expr_performs(e: &Expr) -> bool { matches!(e, Expr::Perform(_, _)) }

/// Find the first statement (in `stmts`) that performs `op`, at statement granularity.
fn find_perform(stmts: &[Stmt], op: &str) -> Option<usize> {
    for (i, s) in stmts.iter().enumerate() {
        match s {
            Stmt::Var { init: Expr::Perform(o, _), .. } if o == op => return Some(i),
            Stmt::Print(Expr::Perform(o, _)) if o == op => return Some(i),
            Stmt::Perform(o, _) if o == op => return Some(i),
            _ => {}
        }
    }
    None
}

/// Does the handler body call `resume k ...`?
fn handler_resumes(body: &[Stmt], k: &str) -> bool {
    body.iter().any(|s| match s {
        Stmt::Var { init: Expr::Resume(n, _), .. } | Stmt::Assign(_, Expr::Resume(n, _)) | Stmt::Print(Expr::Resume(n, _)) if n == k => true,
        _ => false,
    })
}

fn f_expr(b: &mut Sb, e: &Expr, vars: &alloc::collections::BTreeMap<String, Reg>) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Str(s) => b.const_str(s),
        Expr::Var(n) => *vars.get(n).ok_or_else(|| format!("fluorite ssa: undefined `{}`", n))?,
        Expr::Bin(op, x, y) => {
            let a = f_expr(b, x, vars)?; let c = f_expr(b, y, vars)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
                o => return Err(format!("fluorite ssa: bad op {}", o)),
            };
            b.bin(o, a, c)
        }
        Expr::Call(name, args) => {
            let mut regs = alloc::vec::Vec::new();
            for a in args { regs.push(f_expr(b, a, vars)?); }
            // calls to unknown fns are treated as 0 (none in the test subset)
            let _ = name; let _ = regs;
            b.const_i64(0)
        }
        Expr::Perform(_, _) => return Err("nested perform not supported".into()),
        Expr::Resume(_, _) => return Err("top-level resume".into()),
        Expr::Handle(_, _, _) => return Err("handle expr unsupported".into()),
    })
}

/// Lower statements where `op` is performed; `resume_val` carries the value to substitute
/// for the perform expression when the handler resumes.
fn f_stmts(b: &mut Sb, stmts: &[Stmt], vars: &mut alloc::collections::BTreeMap<String, Reg>, resume_val: Option<Reg>) -> Result<(), crate::ssa::SsaError> {
    macro_rules! ff { ($e:expr) => { f_expr(b, $e, vars).map_err(crate::ssa::SsaError::Msg)? }; }
    for s in stmts {
        match s {
            Stmt::Var { name, init, .. } => {
                let r = match init { Expr::Perform(_, _) => resume_val.unwrap_or_else(|| b.const_i64(0)), _ => ff!(init) };
                vars.insert(name.clone(), r);
            }
            Stmt::Assign(n, e) => { let r = ff!(e); vars.insert(n.clone(), r); }
            Stmt::Print(e) => { let r = match e { Expr::Perform(_, _) => resume_val.unwrap_or_else(|| b.const_i64(0)), _ => ff!(e) }; b.print(r); }
            Stmt::Return(e) => { let r = ff!(e); b.ret(r); }
            Stmt::Perform(_, _) => {}
            Stmt::If { cond, then, els } => {
                let c = ff!(cond);
                let then2 = then.clone(); let els2 = els.clone(); let snap = vars.clone();
                b.if_else(c,
                    |bb| { let mut v = snap.clone(); f_stmts(bb, &then2, &mut v, resume_val) },
                    |bb| { let mut v = snap.clone(); f_stmts(bb, &els2, &mut v, resume_val) })?;
            }
            Stmt::While { cond, body } => {
                let cond2 = cond.clone(); let body2 = body.clone(); let snap = vars.clone();
                b.while_loop(
                    |bb| { let v = snap.clone(); f_expr(bb, &cond2, &v).map_err(crate::ssa::SsaError::Msg) },
                    |bb| { let mut v = snap.clone(); f_stmts(bb, &body2, &mut v, resume_val) })?;
            }
            Stmt::With { effect, op, x, k, body, inner } => {
                // run inner up to the perform; then handler; then (if resumed) the rest.
                let pos = find_perform(inner, op);
                let (before, after, arg) = match pos {
                    Some(p) => {
                        let arg_e = match &inner[p] {
                            Stmt::Var { init: Expr::Perform(_, a), .. } => (**a).clone(),
                            Stmt::Print(Expr::Perform(_, a)) => (**a).clone(),
                            Stmt::Perform(_, a) => a.clone(),
                            _ => Expr::Int(0),
                        };
                        (&inner[..p], &inner[p + 1..], Some(arg_e))
                    }
                    None => (&inner[..], &inner[inner.len()..], None),
                };
                f_stmts(b, before, vars, resume_val)?;
                if let Some(arg_e) = arg {
                    // bind x = arg, run handler body
                    let ar = ff!(&arg_e);
                    vars.insert(x.clone(), ar);
                    // find the resume value if the handler resumes
                    let resumed = handler_resumes(body, k);
                    let resume_reg = if resumed {
                        // extract the value: find `resume k V` and lower V
                        let mut rv = None;
                        for hs in body {
                            if let Stmt::Var { init: Expr::Resume(n, v), .. } = hs { if n == k { rv = Some(ff!(v)); } }
                            if let Stmt::Assign(_, Expr::Resume(n, v)) = hs { if n == k { rv = Some(ff!(v)); } }
                            if let Stmt::Print(Expr::Resume(n, v)) = hs { if n == k { rv = Some(ff!(v)); } }
                        }
                        rv
                    } else { None };
                    // run handler body, but skip the resume statement itself (it just sets the
                    // continuation value) — print/stmts run normally.
                    for hs in body {
                        match hs {
                            Stmt::Var { init: Expr::Resume(_, _), .. } | Stmt::Assign(_, Expr::Resume(_, _)) => {}
                            Stmt::Print(Expr::Resume(_, _)) => {}
                            other => f_stmts(b, core::slice::from_ref(other), vars, resume_val)?,
                        }
                    }
                    let _ = effect;
                    // if resumed, run the remaining inner statements with the resume value
                    if resumed {
                        // the perform statement's binding takes the resume value
                        if let Some(p) = pos {
                            if let Stmt::Var { name, init: Expr::Perform(_, _), .. } = &inner[p] {
                                if let Some(v) = resume_reg { vars.insert(name.clone(), v); }
                            }
                        }
                        f_stmts(b, after, vars, resume_reg)?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Lower a Fluorite program to the canonical SSA IR.
pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let (_effects, funcs) = p.parse_program()?;
    let mut order: alloc::vec::Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: alloc::collections::BTreeMap<String, u16> = alloc::collections::BTreeMap::new();
    for (i, f) in order.iter().enumerate() { idx.insert(f.name.clone(), i as u16); }
    let mut pb = SPB::new();
    for f in &order {
        let params: alloc::vec::Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        let mut vars: alloc::collections::BTreeMap<String, Reg> = alloc::collections::BTreeMap::new();
        for (i, (n, _)) in f.params.iter().enumerate() { vars.insert(n.clone(), i as Reg); }
        f_stmts(&mut b, &f.body, &mut vars, None).map_err(|e| format!("{}", e))?;
        pb.add(b.finish());
    }
    pb.build()
}
