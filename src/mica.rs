//! Mica (`.mic`) — the family's **structural-typed + gradual** language (TypeScript lineage).
//!
//! Its defining mechanism is **gradual typing with structural subtyping**:
//!   * Types are **structural**: an object type is a set of required fields. `{x: Int}`
//!     is assignable to `{x: Int, y: Int}` and vice-versa iff the field sets are compatible —
//!     no nominal declarations needed. (Width subtyping: fewer required fields is a supertype.)
//!   * **Gradual**: a binding/parameter *without* a type annotation is `any` — it is checked
//!     **dynamically** at the operation site. A binding/parameter *with* `?`-annotated or
//!     concrete types is checked **statically**. Assigning a clearly-wrong concrete type
//!     to an annotated location is a compile error; untyped code runs dynamically.
//!   * Mixed: a structural mismatch on annotated code is rejected; but `any` flows freely.
//!
//! Static checks: structural field-set mismatch, primitive type mismatch on annotated
//! locations, calling a known field as a function, unknown variable.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A structural type: a set of required (field -> Type), or a primitive, or `Any` (gradual).
#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Int,
    Bool,
    Str,
    Any,
    Obj(BTreeMap<String, Ty>),
}

impl Ty {
    fn show(&self) -> String {
        match self {
            Ty::Int => "Int".into(), Ty::Bool => "Bool".into(), Ty::Str => "Str".into(), Ty::Any => "any".into(),
            Ty::Obj(m) => { let parts: Vec<String> = m.iter().map(|(k, v)| format!("{}: {}", k, v.show())).collect(); format!("{{{}}}", parts.join(", ")) }
        }
    }
    /// Gradual assignability: is `self` assignable to `to`? `Any` is compatible both ways
    /// (that's the gradual guarantee); structural objects use width+field subtyping.
    fn assignable_to(&self, to: &Ty) -> bool {
        if matches!(self, Ty::Any) || matches!(to, Ty::Any) { return true; }
        match (self, to) {
            (Ty::Int, Ty::Int) | (Ty::Bool, Ty::Bool) | (Ty::Str, Ty::Str) => true,
            (Ty::Obj(a), Ty::Obj(b)) => {
                // to is a supertype of self if every field `to` requires is present in self
                // with an assignable type (width + depth structural subtyping).
                b.iter().all(|(k, bt)| a.get(k).map(|at| at.assignable_to(bt)).unwrap_or(false))
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Bool(bool), Str(String),
    Var(String),
    Field(Box<Expr>, String),
    Object(Vec<(String, Expr)>),
    Bin(String, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
}

#[derive(Clone, Debug)]
enum Stmt {
    // `let x = e` (Any)  or `let x: T = e` (checked)
    Let { name: String, ann: Option<Ty>, init: Expr },
    Assign(String, Expr),
    Print(Expr),
    Return(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
}

#[derive(Clone, Debug)]
struct Func { name: String, params: Vec<(String, Option<Ty>)>, ret: Option<Ty>, body: Vec<Stmt> }

// ---------------- Lexer ----------------

#[derive(Clone, Debug, PartialEq)]
enum T { Id(String), Num(i64), Str(String), Sym(String), Kw(String) }

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(T::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); if i < b.len() { i += 1; } continue; }
        if c.is_ascii_digit() { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } o.push(T::Num(core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            let w = core::str::from_utf8(&b[s..i]).unwrap_or("").to_string();
            let kw = matches!(w.as_str(), "function"|"let"|"const"|"return"|"if"|"else"|"while"|"true"|"false"|"console"|"log");
            o.push(if kw { T::Kw(w) } else { T::Id(w) }); continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if matches!(two, "=="|"!="|"<="|">="|"&&"|"||"|"->"|"=>") { o.push(T::Sym(two.to_string())); i += 2; continue; }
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
            Some(T::Id(n)) if n == "Int" || n == "number" => Ok(Ty::Int),
            Some(T::Id(n)) if n == "Bool" || n == "boolean" => Ok(Ty::Bool),
            Some(T::Id(n)) if n == "Str" || n == "string" => Ok(Ty::Str),
            Some(T::Id(n)) if n == "any" => Ok(Ty::Any),
            Some(T::Sym(s)) if s == "{" => {
                let mut m = BTreeMap::new();
                while !self.at("}") {
                    let f = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("field name, got {:?}", o)) };
                    self.eat(":")?;
                    let ft = self.parse_ty()?;
                    m.insert(f, ft);
                    if self.at(",") || self.at(";") { self.bump(); }
                }
                self.eat("}")?;
                Ok(Ty::Obj(m))
            }
            o => Err(format!("expected type, got {:?}", o)),
        }
    }

    fn parse_program(&mut self) -> Result<Vec<Func>, String> {
        let mut funcs = Vec::new();
        while self.peek().is_some() {
            if self.atkw("function") {
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fn name, got {:?}", o)) };
                self.eat("(")?;
                let mut params = Vec::new();
                while !self.at(")") {
                    let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param, got {:?}", o)) };
                    let pt = if self.at(":") { self.bump(); Some(self.parse_ty()?) } else { None };
                    params.push((pn, pt));
                    if self.at(",") { self.bump(); }
                }
                self.eat(")")?;
                let ret = if self.at("->") || self.at(":") { self.bump(); Some(self.parse_ty()?) } else { None };
                self.eat("{")?;
                let body = self.parse_block()?;
                funcs.push(Func { name, params, ret, body });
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
            Some(T::Kw(k)) if k == "let" || k == "const" => {
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("let name, got {:?}", o)) };
                let ann = if self.at(":") { self.bump(); Some(self.parse_ty()?) } else { None };
                if self.at("=") { self.bump(); } else { return Err("expected =".into()); }
                let init = self.parse_expr()?;
                if self.at(";") { self.bump(); }
                Ok(Some(Stmt::Let { name, ann, init }))
            }
            // console.log(...)
            Some(T::Kw(k)) if k == "console" => {
                self.bump();
                if self.at(".") { self.bump(); }
                let _log = self.bump(); // log
                self.eat("(")?; let e = self.parse_expr()?; self.eat(")")?; if self.at(";") { self.bump(); }
                Ok(Some(Stmt::Print(e)))
            }
            Some(T::Kw(k)) if k == "return" => { self.bump(); let e = self.parse_expr()?; if self.at(";") { self.bump(); } Ok(Some(Stmt::Return(e))) }
            Some(T::Kw(k)) if k == "if" => { self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let then = self.parse_block()?; let els = if self.atkw("else") { self.bump(); self.eat("{")?; self.parse_block()? } else { Vec::new() }; Ok(Some(Stmt::If { cond, then, els })) }
            Some(T::Kw(k)) if k == "while" => { self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let body = self.parse_block()?; Ok(Some(Stmt::While { cond, body })) }
            Some(T::Id(n)) => {
                self.bump();
                if self.at("=") { self.bump(); let e = self.parse_expr()?; if self.at(";") { self.bump(); } Ok(Some(Stmt::Assign(n, e))) }
                else if self.at("(") { self.bump(); while !self.at(")") { self.bump(); } self.bump(); if self.at(";") { self.bump(); } Ok(None) }
                else { Err(format!("unexpected `{}`", n)) }
            }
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
        let mut l = self.parse_mul()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if s == "+" || s == "-" => s.clone(), _ => break }; self.bump(); let r = self.parse_mul()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_postfix()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "*"|"/"|"%") => s.clone(), _ => break }; self.bump(); let r = self.parse_postfix()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_atom()?;
        while self.at(".") { self.bump(); let f = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field, got {:?}", o)) }; e = Expr::Field(Box::new(e), f); }
        Ok(e)
    }
    fn parse_atom(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Str(s)) => Ok(Expr::Str(s)),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Sym(s)) if s == "{" => {
                let mut fields = Vec::new();
                while !self.at("}") {
                    let f = match self.bump() { Some(T::Id(n)) => n, Some(T::Str(n)) => n, o => return Err(format!("obj field, got {:?}", o)) };
                    self.eat(":")?;
                    let v = self.parse_expr()?;
                    fields.push((f, v));
                    if self.at(",") { self.bump(); }
                }
                self.eat("}")?;
                Ok(Expr::Object(fields))
            }
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr()?; self.eat(")")?; Ok(e) }
            Some(T::Id(n)) => {
                if self.at("(") { self.bump(); let mut args = Vec::new(); while !self.at(")") { args.push(self.parse_expr()?); if self.at(",") { self.bump(); } } self.eat(")")?; Ok(Expr::Call(n, args)) }
                else { Ok(Expr::Var(n)) }
            }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Gradual checker ----------------

#[derive(Clone, Debug)]
pub struct MicaErr(pub String);
impl core::fmt::Display for MicaErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "type error: {}", self.0) } }

struct Ck { vars: BTreeMap<String, Ty>, sigs: BTreeMap<String, (Vec<Option<Ty>>, Option<Ty>)>, err: Option<String> }
impl Ck {
    fn fail(&mut self, m: String) { if self.err.is_none() { self.err = Some(m); } }
    fn infer(&mut self, e: &Expr) -> Ty {
        match e {
            Expr::Int(_) => Ty::Int,
            Expr::Bool(_) => Ty::Bool,
            Expr::Str(_) => Ty::Str,
            Expr::Var(n) => match self.vars.get(n) { Some(t) => t.clone(), None => { self.fail(format!("unknown variable `{}`", n)); Ty::Any } },
            Expr::Object(fields) => {
                let mut m = BTreeMap::new();
                for (k, v) in fields { let vt = self.infer(v); m.insert(k.clone(), vt); }
                Ty::Obj(m)
            }
            Expr::Field(r, f) => {
                let rt = self.infer(r);
                match rt {
                    Ty::Any => Ty::Any, // gradual: field of any is any (dynamic)
                    Ty::Obj(ref m) => match m.get(f) { Some(t) => t.clone(), None => { self.fail(format!("no field `{}` on {}", f, rt.show())); Ty::Any } },
                    other => { self.fail(format!("field access on non-object {}", other.show())); Ty::Any }
                }
            }
            Expr::Bin(op, a, b) => {
                let ta = self.infer(a); let tb = self.infer(b);
                match op.as_str() {
                    "+"|"-"|"*"|"/"|"%" => {
                        // gradual: only reject if BOTH are concrete and incompatible with Int
                        if op == "+" && ta == Ty::Str && tb == Ty::Str { return Ty::Str; }
                        self.require_int(&ta, op); self.require_int(&tb, op);
                        Ty::Int
                    }
                    "=="|"!="|"<"|">"|"<="|">=" => {
                        if !ta.assignable_to(&tb) && !tb.assignable_to(&ta) && !matches!(ta, Ty::Any) && !matches!(tb, Ty::Any) {
                            self.fail(format!("cannot compare {} with {}", ta.show(), tb.show()));
                        }
                        Ty::Bool
                    }
                    _ => Ty::Any,
                }
            }
            Expr::Call(name, args) => {
                // structural call: if `name` is a known function
                if let Some((ps, ret)) = self.sigs.get(name).cloned() {
                    if ps.len() != args.len() { self.fail(format!("`{}` expects {} args, got {}", name, ps.len(), args.len())); }
                    for (i, a) in args.iter().enumerate() {
                        let at = self.infer(a);
                        if let Some(Some(pt)) = ps.get(i) { if !at.assignable_to(pt) { self.fail(format!("arg {} of `{}`: {} not assignable to {}", i + 1, name, at.show(), pt.show())); } }
                    }
                    return ret.unwrap_or(Ty::Any);
                }
                // otherwise it's a method on `any` (dynamic): allow
                for a in args { self.infer(a); }
                Ty::Any
            }
        }
    }
    fn require_int(&mut self, t: &Ty, op: &str) {
        // gradual: `any` passes (checked dynamically); concrete non-Int is an error.
        match t { Ty::Int | Ty::Any => {}, _ => self.fail(format!("`{}` needs Int, got {}", op, t.show())) }
    }
    fn check_stmts(&mut self, s: &[Stmt]) {
        for x in s { self.check_stmt(x); if self.err.is_some() { return; } }
    }
    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Let { name, ann, init } => {
                let it = self.infer(init);
                if let Some(t) = ann {
                    if !it.assignable_to(t) { self.fail(format!("cannot assign {} to `{}` of type {}", it.show(), name, t.show())); }
                    self.vars.insert(name.clone(), t.clone());
                } else {
                    self.vars.insert(name.clone(), it);
                }
            }
            Stmt::Assign(n, e) => { let t = self.infer(e); if let Some(d) = self.vars.get(n).cloned() { if !t.assignable_to(&d) { self.fail(format!("cannot assign {} to `{}` ({})", t.show(), n, d.show())); } } else { self.fail(format!("assign to unknown `{}`", n)); } }
            Stmt::Print(e) => { self.infer(e); }
            Stmt::Return(e) => { self.infer(e); }
            Stmt::If { cond, then, els } => { let c = self.infer(cond); if !matches!(c, Ty::Bool | Ty::Any) { self.fail("if condition must be Bool".into()); } self.check_stmts(then); self.check_stmts(els); }
            Stmt::While { cond, body } => { let c = self.infer(cond); if !matches!(c, Ty::Bool | Ty::Any) { self.fail("while condition must be Bool".into()); } self.check_stmts(body); }
        }
    }
}

pub fn check(src: &str) -> Result<(), MicaErr> {
    let mut p = P { t: lex(src).map_err(MicaErr)?, i: 0 };
    let funcs = p.parse_program().map_err(MicaErr)?;
    let mut sigs = BTreeMap::new();
    for f in &funcs { sigs.insert(f.name.clone(), (f.params.iter().map(|(_, t)| t.clone()).collect(), f.ret.clone())); }
    for f in &funcs {
        let mut ck = Ck { vars: BTreeMap::new(), sigs: sigs.clone(), err: None };
        for (n, t) in &f.params { if let Some(t) = t { ck.vars.insert(n.clone(), t.clone()); } }
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() { return Err(MicaErr(format!("in `{}`: {}", f.name, e))); }
    }
    Ok(())
}

// ---------------- Runtime (dynamic; objects are field maps) ----------------

#[derive(Clone, Debug)]
enum Val { Int(i64), Bool(bool), Str(String), Obj(BTreeMap<String, Val>) }
impl Val {
    fn show(&self) -> String {
        match self {
            Val::Int(i) => format!("{}", i), Val::Bool(b) => (if *b {"true"} else {"false"}).into(), Val::Str(s) => s.clone(),
            Val::Obj(m) => { let parts: Vec<String> = m.iter().map(|(k, v)| format!("{}: {}", k, v.show())).collect(); format!("{{{}}}", parts.join(", ")) }
        }
    }
}

struct Ev { funcs: BTreeMap<String, Func>, out: Vec<String> }
impl Ev {
    fn eval(&mut self, e: &Expr, env: &mut BTreeMap<String, Val>) -> Result<Val, String> {
        match e {
            Expr::Int(i) => Ok(Val::Int(*i)),
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::Str(s) => Ok(Val::Str(s.clone())),
            Expr::Var(n) => env.get(n).cloned().ok_or_else(|| format!("undefined `{}`", n)),
            Expr::Object(fields) => { let mut m = BTreeMap::new(); for (k, v) in fields { m.insert(k.clone(), self.eval(v, env)?); } Ok(Val::Obj(m)) }
            Expr::Field(r, f) => {
                let rv = self.eval(r, env)?;
                match rv { Val::Obj(m) => m.get(f).cloned().ok_or_else(|| format!("field `{}` not found (dynamic)", f)), _ => Err("field on non-object".into()) }
            }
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
                    _ => Err("type mismatch (dynamic)".into()),
                }
            }
            Expr::Call(name, args) => {
                let mut vals = Vec::new(); for a in args { vals.push(self.eval(a, env)?); }
                let f = self.funcs.get(name).cloned().ok_or_else(|| format!("no fn `{}`", name))?;
                let mut e2 = BTreeMap::new();
                for (i, (pn, _)) in f.params.iter().enumerate() { e2.insert(pn.clone(), vals.get(i).cloned().unwrap_or(Val::Int(0))); }
                match self.run(&f.body, &mut e2)? { Some(v) => Ok(v), None => Ok(Val::Int(0)) }
            }
        }
    }
    fn run(&mut self, stmts: &[Stmt], env: &mut BTreeMap<String, Val>) -> Result<Option<Val>, String> {
        for s in stmts {
            match s {
                Stmt::Let { name, init, .. } => { let v = self.eval(init, env)?; env.insert(name.clone(), v); }
                Stmt::Assign(n, e) => { let v = self.eval(e, env)?; env.insert(n.clone(), v); }
                Stmt::Print(e) => { let v = self.eval(e, env)?; self.out.push(v.show()); }
                Stmt::Return(e) => { return Ok(Some(self.eval(e, env)?)); }
                Stmt::If { cond, then, els } => { let c = matches!(self.eval(cond, env)?, Val::Bool(true)); let br = if c { then } else { els }; if let Some(v) = self.run(br, env)? { return Ok(Some(v)); } }
                Stmt::While { cond, body } => { while matches!(self.eval(cond, env)?, Val::Bool(true)) { if let Some(v) = self.run(body, env)? { return Ok(Some(v)); } } }
            }
        }
        Ok(None)
    }
}

pub fn run(src: &str) -> Result<Vec<String>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let funcs = p.parse_program()?;
    let mut map = BTreeMap::new();
    for f in funcs { map.insert(f.name.clone(), f); }
    let main = map.get("main").cloned().ok_or_else(|| "no `main`".to_string())?;
    let mut ev = Ev { funcs: map, out: Vec::new() };
    let mut env = BTreeMap::new();
    ev.run(&main.body, &mut env)?;
    Ok(ev.out)
}

// Language plugin (see src/plugin.rs).
crate::plugin_ssa_lang!(crate::mica::lower_ssa, crate::mica::check, crate::mica::run, MicaLang, "mica", "mic", crate::managed::GcPolicy::MarkSweep);

// ---------------- Unified lowering: Mica AST -> canonical SSA IR ----------------
//
// Architecture (A): a second template language lowering to the ONE SSA IR. Exercises
// records (objects/fields) via NewRec/FieldGet/FieldSet.

use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

fn ssa_expr_mica(b: &mut Sb, e: &Expr, fns: &alloc::collections::BTreeMap<String, u16>) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Str(s) => b.const_str(s),
        Expr::Var(n) => b.load(n).map_err(|e| format!("{}", e))?,
        Expr::Object(fields) => {
            let mut regs: Vec<(String, Reg)> = Vec::new();
            for (k, v) in fields {
                let r = ssa_expr_mica(b, v, fns)?;
                regs.push((k.clone(), r));
            }
            let refs: Vec<(&str, Reg)> = regs.iter().map(|(k, r)| (k.as_str(), *r)).collect();
            b.new_rec(&refs)
        }
        Expr::Field(r, f) => {
            let rr = ssa_expr_mica(b, r, fns)?;
            b.field_get(rr, f)
        }
        Expr::Bin(op, x, y) => {
            let a = ssa_expr_mica(b, x, fns)?;
            let c = ssa_expr_mica(b, y, fns)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
                o => return Err(format!("mica ssa: bad op {}", o)),
            };
            b.bin(o, a, c)
        }
        Expr::Call(name, args) => {
            let mut regs = Vec::new();
            for a in args { regs.push(ssa_expr_mica(b, a, fns)?); }
            // Known locally -> direct call; otherwise emit a name-resolved extern call so a
            // linked module (e.g. a Flint-written stdlib) provides it.
            match fns.get(name) {
                Some(fi) => b.call(*fi, &regs, STy::I64),
                None => b.call_extern(name, &regs, STy::I64),
            }
        }
    })
}

fn ssa_stmts_mica(b: &mut Sb, stmts: &[Stmt], fns: &alloc::collections::BTreeMap<String, u16>) -> Result<(), crate::ssa::SsaError> {
    for s in stmts {
        match s {
            Stmt::Let { name, init, .. } => {
                let r = ssa_expr_mica(b, init, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.define(name, r);
            }
            Stmt::Assign(n, e) => {
                let r = ssa_expr_mica(b, e, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.define(n, r);
            }
            Stmt::Print(e) => {
                let r = ssa_expr_mica(b, e, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.print(r);
            }
            Stmt::Return(e) => {
                let r = ssa_expr_mica(b, e, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.ret(r);
            }
            Stmt::If { cond, then, els } => {
                let c = ssa_expr_mica(b, cond, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.if_else(c,
                    |bb| ssa_stmts_mica(bb, then, fns),
                    |bb| ssa_stmts_mica(bb, els, fns))?;
            }
            Stmt::While { cond, body } => {
                let cond = cond.clone();
                let body = body.to_vec();
                b.while_loop(
                    |bb| ssa_expr_mica(bb, &cond, fns).map_err(crate::ssa::SsaError::Msg),
                    |bb| ssa_stmts_mica(bb, &body, fns))?;
            }
        }
    }
    Ok(())
}

/// Lower a Mica program to the canonical SSA IR.
pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let funcs = p.parse_program()?;
    let mut order: Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: alloc::collections::BTreeMap<String, u16> = alloc::collections::BTreeMap::new();
    for (i, f) in order.iter().enumerate() { idx.insert(f.name.clone(), i as u16); }
    let mut pb = SPB::new();
    for f in &order {
        let params: Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        ssa_stmts_mica(&mut b, &f.body, &idx).map_err(|e| format!("{}", e))?;
        pb.add(b.finish());
    }
    pb.build()
}
