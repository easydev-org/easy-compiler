//! Jade (`.jad`) — the modern nominal-OO family language: **static strong typing** with
//! `T?` nullability, `Result<T,E>`-only error handling and the `?` propagation operator.
//!
//! Unlike the surface-only dialects in `dialects.rs`, Jade has a **real type checker**
//! that runs before execution and rejects ill-typed programs:
//!   * arithmetic/comparison operands must be `i64`/`bool`,
//!   * a value of type `T?` cannot be used where `T` is required (must be null-checked,
//!     which *narrows* it inside `if x != null { ... }`),
//!   * a `Result<T,E>` cannot be used where `T` is required (must use `?` or it is an
//!     error), and `?` is only legal inside a function returning a `Result`,
//!   * function call arity/argument types and `return` types are checked.
//!
//! Runtime: a typed tree-walking evaluator. `?` performs real propagation — on an `Err`
//! it unwinds to the enclosing function, returning `Err(e)` from that function.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

// ---------------- AST ----------------

#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Int,
    Bool,
    Str,
    Nullable(Box<Ty>),
    Result(Box<Ty>, Box<Ty>),
    Void,
}

impl Ty {
    fn show(&self) -> String {
        match self {
            Ty::Int => "i64".into(),
            Ty::Bool => "bool".into(),
            Ty::Str => "str".into(),
            Ty::Nullable(t) => format!("{}?", t.show()),
            Ty::Result(a, b) => format!("Result<{}, {}>", a.show(), b.show()),
            Ty::Void => "void".into(),
        }
    }
    fn is_result(&self) -> bool { matches!(self, Ty::Result(..)) }
}

#[derive(Clone, Debug)]
enum Expr {
    Int(i64),
    Str(String),
    Bool(bool),
    Null,
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Call(String, Vec<Expr>),
    Ok(Box<Expr>),
    Err(Box<Expr>),
    Try(Box<Expr>),
}

#[derive(Clone, Debug)]
enum Stmt {
    Val { name: String, ty: Ty, init: Expr },
    Assign(String, Expr),
    Return(Expr),
    Print(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
}

#[derive(Clone, Debug)]
struct Func {
    name: String,
    params: Vec<(String, Ty)>,
    ret: Ty,
    body: Vec<Stmt>,
}

// ---------------- Lexer ----------------

#[derive(Clone, Debug, PartialEq)]
enum T {
    Id(String),
    Num(i64),
    Str(String),
    Sym(String),
    Kw(String),
}

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c == b'\n' || c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(T::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); if i < b.len() { i += 1; } continue; }
        if c.is_ascii_digit() { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } o.push(T::Num(core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            let w = core::str::from_utf8(&b[s..i]).unwrap_or("").to_string();
            let kw = matches!(w.as_str(), "fun" | "val" | "var" | "return" | "if" | "else" | "while" | "null" | "true" | "false" | "Ok" | "Err");
            o.push(if kw { T::Kw(w) } else { T::Id(w) });
            continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if matches!(two, "->" | "==" | "!=" | "<=" | ">=" | "&&" | "||") { o.push(T::Sym(two.to_string())); i += 2; continue; }
        o.push(T::Sym((c as char).to_string()));
        i += 1;
    }
    Ok(o)
}

// ---------------- Parser ----------------

struct P { t: Vec<T>, i: usize }
impl P {
    fn peek(&self) -> Option<&T> { self.t.get(self.i) }
    fn bump(&mut self) -> Option<T> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn eat_sym(&mut self, s: &str) -> Result<(), String> {
        match self.bump() { Some(T::Sym(x)) if x == s => Ok(()), o => Err(format!("expected `{}`, got {:?}", s, o)) }
    }
    fn at_sym(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Sym(x)) if x == s) }
    fn at_kw(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Kw(x)) if x == s) }

    fn parse_type(&mut self) -> Result<Ty, String> {
        let mut base = match self.bump() {
            Some(T::Id(n)) if n == "i64" => Ty::Int,
            Some(T::Id(n)) if n == "bool" => Ty::Bool,
            Some(T::Id(n)) if n == "str" => Ty::Str,
            Some(T::Id(n)) if n == "Result" => {
                self.eat_sym("<")?;
                let a = self.parse_type()?;
                self.eat_sym(",")?;
                let b = self.parse_type()?;
                self.eat_sym(">")?;
                Ty::Result(Box::new(a), Box::new(b))
            }
            o => return Err(format!("expected type, got {:?}", o)),
        };
        if self.at_sym("?") { self.bump(); base = Ty::Nullable(Box::new(base)); }
        Ok(base)
    }

    fn parse_program(&mut self) -> Result<Vec<Func>, String> {
        let mut funcs = Vec::new();
        while self.peek().is_some() {
            match self.bump() {
                Some(T::Kw(k)) if k == "fun" => {
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fun name, got {:?}", o)) };
                    self.eat_sym("(")?;
                    let mut params = Vec::new();
                    while !self.at_sym(")") {
                        let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                        self.eat_sym(":")?;
                        let pt = self.parse_type()?;
                        params.push((pn, pt));
                        if self.at_sym(",") { self.bump(); }
                    }
                    self.eat_sym(")")?;
                    let ret = if self.at_sym("->") { self.bump(); self.parse_type()? } else { Ty::Void };
                    self.eat_sym("{")?;
                    let body = self.parse_block()?;
                    funcs.push(Func { name, params, ret, body });
                }
                Some(T::Kw(k)) if k == "val" || k == "var" => {
                    // top-level script: wrap into main later (reject for simplicity)
                    return Err("top-level statements: use `fun main() { ... }`".into());
                }
                other => return Err(format!("unexpected at top level: {:?}", other)),
            }
        }
        Ok(funcs)
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !self.at_sym("}") && self.peek().is_some() {
            if let Some(s) = self.parse_stmt()? { out.push(s); }
        }
        self.eat_sym("}")?;
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Option<Stmt>, String> {
        match self.peek().cloned() {
            Some(T::Kw(k)) if k == "val" || k == "var" => {
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("val name, got {:?}", o)) };
                let ty = if self.at_sym(":") { self.bump(); self.parse_type()? }
                    else { return Err(format!("val `{}` must have an explicit type annotation", name)); };
                self.eat_sym("=")?;
                let init = self.parse_expr()?;
                Ok(Some(Stmt::Val { name, ty, init }))
            }
            Some(T::Kw(k)) if k == "return" => {
                self.bump();
                let e = self.parse_expr()?;
                Ok(Some(Stmt::Return(e)))
            }
            Some(T::Kw(k)) if k == "if" => {
                self.bump();
                let cond = self.parse_expr()?;
                self.eat_sym("{")?;
                let then = self.parse_block()?;
                let els = if self.at_kw("else") { self.bump(); self.eat_sym("{")?; self.parse_block()? } else { Vec::new() };
                Ok(Some(Stmt::If { cond, then, els }))
            }
            Some(T::Kw(k)) if k == "while" => {
                self.bump();
                let cond = self.parse_expr()?;
                self.eat_sym("{")?;
                let body = self.parse_block()?;
                Ok(Some(Stmt::While { cond, body }))
            }
            Some(T::Id(n)) if n == "print" => {
                self.bump();
                self.eat_sym("(")?;
                let e = self.parse_expr()?;
                self.eat_sym(")")?;
                Ok(Some(Stmt::Print(e)))
            }
            Some(T::Id(_)) => {
                // assignment `name = expr`
                let name = match self.bump() { Some(T::Id(n)) => n, _ => unreachable!() };
                if self.at_sym("=") {
                    self.bump();
                    let e = self.parse_expr()?;
                    Ok(Some(Stmt::Assign(name, e)))
                } else {
                    Err(format!("unexpected identifier `{}` (expected `=` or a call)", name))
                }
            }
            Some(_) => { self.bump(); Ok(None) }
            None => Ok(None),
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> { self.parse_or() }
    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_and()?;
        while self.at_sym("||") { self.bump(); let r = self.parse_and()?; l = Expr::Bin("||".into(), Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_cmp()?;
        while self.at_sym("&&") { self.bump(); let r = self.parse_cmp()?; l = Expr::Bin("&&".into(), Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_add()?;
        loop {
            let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "=="|"!="|"<"|">"|"<="|">=") => s.clone(), _ => break };
            self.bump();
            let r = self.parse_add()?;
            l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_mul()?;
        loop {
            let op = match self.peek() { Some(T::Sym(s)) if s == "+" || s == "-" => s.clone(), _ => break };
            self.bump();
            let r = self.parse_mul()?;
            l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_unary()?;
        loop {
            let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "*"|"/"|"%") => s.clone(), _ => break };
            self.bump();
            let r = self.parse_unary()?;
            l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn parse_unary(&mut self) -> Result<Expr, String> {
        if self.at_sym("-") { self.bump(); return Ok(Expr::Neg(Box::new(self.parse_unary()?))); }
        let mut e = self.parse_primary()?;
        // postfix `?`
        while self.at_sym("?") { self.bump(); e = Expr::Try(Box::new(e)); }
        Ok(e)
    }
    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Str(s)) => Ok(Expr::Str(s)),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Kw(k)) if k == "null" => Ok(Expr::Null),
            Some(T::Kw(k)) if k == "Ok" => { self.eat_sym("(")?; let e = self.parse_expr()?; self.eat_sym(")")?; Ok(Expr::Ok(Box::new(e))) }
            Some(T::Kw(k)) if k == "Err" => { self.eat_sym("(")?; let e = self.parse_expr()?; self.eat_sym(")")?; Ok(Expr::Err(Box::new(e))) }
            Some(T::Id(n)) => {
                if self.at_sym("(") {
                    self.bump();
                    let mut args = Vec::new();
                    while !self.at_sym(")") {
                        args.push(self.parse_expr()?);
                        if self.at_sym(",") { self.bump(); }
                    }
                    self.eat_sym(")")?;
                    Ok(Expr::Call(n, args))
                } else { Ok(Expr::Var(n)) }
            }
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr()?; self.eat_sym(")")?; Ok(e) }
            o => Err(format!("unexpected in expression: {:?}", o)),
        }
    }
}

// ---------------- Type checker ----------------

#[derive(Clone, Debug)]
pub struct TypeError(pub String);

impl core::fmt::Display for TypeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "type error: {}", self.0) }
}

struct Checker {
    sigs: BTreeMap<String, (Vec<Ty>, Ty)>,
    cur_ret: Ty,
    vars: BTreeMap<String, Ty>,
    err: Option<String>,
}

impl Checker {
    fn fail(&mut self, msg: String) { if self.err.is_none() { self.err = Some(msg); } }

    fn assignable(&self, from: &Ty, to: &Ty) -> bool {
        if from == to { return true; }
        // T is assignable to T? (a non-null value widens to nullable).
        if let Ty::Nullable(inner) = to {
            if &**inner == from { return true; }
        }
        false
    }

    fn check_expr(&mut self, e: &Expr) -> Ty {
        match e {
            Expr::Int(_) => Ty::Int,
            Expr::Str(_) => Ty::Str,
            Expr::Bool(_) => Ty::Bool,
            Expr::Null => Ty::Nullable(Box::new(Ty::Int)), // `null` has type `T?` for any T; we model as i64?
            Expr::Var(n) => match self.vars.get(n) {
                Some(t) => t.clone(),
                None => { self.fail(format!("unknown variable `{}`", n)); Ty::Int }
            },
            Expr::Neg(x) => { let t = self.check_expr(x); if t != Ty::Int { self.fail(format!("unary `-` on non-integer `{}`", t.show())); } Ty::Int }
            Expr::Bin(op, a, b) => {
                let ta = self.check_expr(a); let tb = self.check_expr(b);
                match op.as_str() {
                    "+" | "-" | "*" | "/" | "%" => {
                        // allow string concatenation with `+`
                        if op == "+" && ta == Ty::Str && tb == Ty::Str { return Ty::Str; }
                        if ta != Ty::Int || tb != Ty::Int {
                            self.fail(format!("cannot apply `{}` to `{}` and `{}`", op, ta.show(), tb.show()));
                        }
                        Ty::Int
                    }
                    "==" | "!=" | "<" | ">" | "<=" | ">=" => {
                        if ta != tb {
                            self.fail(format!("cannot compare `{}` with `{}`", ta.show(), tb.show()));
                        }
                        Ty::Bool
                    }
                    "&&" | "||" => {
                        if ta != Ty::Bool || tb != Ty::Bool { self.fail(format!("`{}` needs bool operands", op)); }
                        Ty::Bool
                    }
                    _ => Ty::Void,
                }
            }
            Expr::Call(name, args) => {
                let (ps, ret) = match self.sigs.get(name).cloned() {
                    Some(x) => x,
                    // unknown => external (linked module)
                    None => { for a in args { self.check_expr(a); } return Ty::Int; }
                };
                if ps.len() != args.len() {
                    self.fail(format!("`{}` expects {} args, got {}", name, ps.len(), args.len()));
                }
                for (i, a) in args.iter().enumerate() {
                    let at = self.check_expr(a);
                    if let Some(pt) = ps.get(i) {
                        if !self.assignable(&at, pt) {
                            self.fail(format!("arg {} of `{}`: expected `{}`, got `{}`", i + 1, name, pt.show(), at.show()));
                        }
                    }
                }
                ret
            }
            Expr::Ok(x) => { let t = self.check_expr(x); Ty::Result(Box::new(t), Box::new(Ty::Str)) }
            Expr::Err(x) => { let t = self.check_expr(x); Ty::Result(Box::new(Ty::Int), Box::new(t)) }
            Expr::Try(x) => {
                let t = self.check_expr(x);
                match t {
                    Ty::Result(ok, _err) => {
                        if !self.cur_ret.is_result() {
                            self.fail("`?` used in a function whose return type is not a Result".into());
                        }
                        *ok
                    }
                    other => { self.fail(format!("`?` applied to non-Result `{}`", other.show())); Ty::Int }
                }
            }
        }
    }

    fn check_stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts { self.check_stmt(s); if self.err.is_some() { return; } }
    }

    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Val { name, ty, init } => {
                let it = self.check_expr(init);
                // `T?` accepts `null`; otherwise types must match exactly.
                let ok = self.assignable(&it, ty) || (*ty == Ty::Nullable(Box::new(it.clone())) && matches!(init, Expr::Null));
                if !ok {
                    self.fail(format!("cannot assign `{}` to `{}` of type `{}`", it.show(), name, ty.show()));
                }
                self.vars.insert(name.clone(), ty.clone());
            }
            Stmt::Assign(name, e) => {
                let t = self.check_expr(e);
                match self.vars.get(name).cloned() {
                    Some(decl) if self.assignable(&t, &decl) => {}
                    Some(decl) => self.fail(format!("cannot assign `{}` to `{}` of type `{}`", t.show(), name, decl.show())),
                    None => self.fail(format!("assignment to unknown variable `{}`", name)),
                }
            }
            Stmt::Return(e) => {
                let t = self.check_expr(e);
                if !self.assignable(&t, &self.cur_ret) {
                    self.fail(format!("return type `{}` does not match declared `{}`", t.show(), self.cur_ret.show()));
                }
            }
            Stmt::Print(e) => { self.check_expr(e); }
            Stmt::If { cond, then, els } => {
                let ct = self.check_expr(cond);
                if ct != Ty::Bool { self.fail(format!("`if` condition must be bool, got `{}`", ct.show())); }
                // null narrowing: `if x != null { ... }` narrows x from T? to T inside `then`.
                let mut narrowed: Vec<(String, Option<Ty>)> = Vec::new();
                if let Expr::Bin(op, a, b) = cond {
                    if op == "!=" {
                        let var = match (&**a, &**b) {
                            (Expr::Var(v), Expr::Null) | (Expr::Null, Expr::Var(v)) => Some(v.clone()),
                            _ => None,
                        };
                        if let Some(v) = var {
                            if let Some(Ty::Nullable(inner)) = self.vars.get(&v).cloned() {
                                narrowed.push((v.clone(), Some(*inner.clone())));
                                self.vars.insert(v, *inner);
                            }
                        }
                    }
                }
                self.check_stmts(then);
                // restore narrowing before checking else
                for (v, orig) in narrowed.drain(..).rev() { if let Some(t) = orig { self.vars.insert(v, t); } }
                self.check_stmts(els);
            }
            Stmt::While { cond, body } => {
                let ct = self.check_expr(cond);
                if ct != Ty::Bool { self.fail(format!("`while` condition must be bool, got `{}`", ct.show())); }
                self.check_stmts(body);
            }
        }
    }
}

/// Type-check a Jade program. Returns `Err(TypeError)` if any rule is violated.
pub fn check(src: &str) -> Result<(), TypeError> {
    let mut p = P { t: lex(src).map_err(TypeError)?, i: 0 };
    let funcs = p.parse_program().map_err(TypeError)?;
    let mut sigs = BTreeMap::new();
    for f in &funcs {
        if sigs.contains_key(&f.name) { return Err(TypeError(format!("duplicate function `{}`", f.name))); }
        sigs.insert(f.name.clone(), (f.params.iter().map(|(_, t)| t.clone()).collect(), f.ret.clone()));
    }
    let mut ck = Checker { sigs, cur_ret: Ty::Void, vars: BTreeMap::new(), err: None };
    for f in &funcs {
        ck.vars.clear();
        for (n, t) in &f.params { ck.vars.insert(n.clone(), t.clone()); }
        ck.cur_ret = f.ret.clone();
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() {
            return Err(TypeError(format!("in function `{}`: {}", f.name, e)));
        }
    }
    Ok(())
}

// ---------------- Evaluator ----------------

#[derive(Clone, Debug)]
enum Value { Int(i64), Bool(bool), Str(String), Null, Result(bool, Box<Value>) }

impl Value {
    fn show(&self) -> String {
        match self {
            Value::Int(i) => format!("{}", i),
            Value::Bool(b) => (if *b { "true" } else { "false" }).into(),
            Value::Str(s) => s.clone(),
            Value::Null => "null".into(),
            Value::Result(ok, v) => format!("{}({})", if *ok { "Ok" } else { "Err" }, v.show()),
        }
    }
}

/// Outcome of evaluating an expression: a plain value, or a propagating `Err` (from `?`)
/// that unwinds to the enclosing function.
enum Ev { Val(Value), Prop(Value) }

struct Eval<'a> {
    funcs: &'a BTreeMap<String, Func>,
    out: Vec<String>,
}

impl<'a> Eval<'a> {
    fn eval_expr(&mut self, e: &Expr, env: &mut BTreeMap<String, Value>) -> Result<Ev, String> {
        match e {
            Expr::Int(i) => Ok(Ev::Val(Value::Int(*i))),
            Expr::Str(s) => Ok(Ev::Val(Value::Str(s.clone()))),
            Expr::Bool(b) => Ok(Ev::Val(Value::Bool(*b))),
            Expr::Null => Ok(Ev::Val(Value::Null)),
            Expr::Var(n) => Ok(Ev::Val(env.get(n).cloned().ok_or_else(|| format!("undefined `{}`", n))?)),
            Expr::Neg(x) => match self.eval_expr(x, env)? { Ev::Val(Value::Int(i)) => Ok(Ev::Val(Value::Int(-i))), Ev::Val(_) => Err("neg on non-int".into()), p => Ok(p) },
            Expr::Ok(x) => match self.eval_expr(x, env)? { Ev::Val(v) => Ok(Ev::Val(Value::Result(true, Box::new(v)))), p => Ok(p) },
            Expr::Err(x) => match self.eval_expr(x, env)? { Ev::Val(v) => Ok(Ev::Val(Value::Result(false, Box::new(v)))), p => Ok(p) },
            Expr::Try(x) => {
                match self.eval_expr(x, env)? {
                    Ev::Val(Value::Result(true, v)) => Ok(Ev::Val(*v)),
                    Ev::Val(Value::Result(false, e)) => Ok(Ev::Prop(*e)), // propagate
                    Ev::Val(other) => Err(format!("? on non-result {}", other.show())),
                    p => Ok(p),
                }
            }
            Expr::Bin(op, a, b) => {
                // short-circuit
                if op == "&&" || op == "||" {
                    let av = as_bool(self.eval_expr(a, env)?)?;
                    if op == "&&" && !av { return Ok(Ev::Val(Value::Bool(false))); }
                    if op == "||" && av { return Ok(Ev::Val(Value::Bool(true))); }
                    let bv = as_bool(self.eval_expr(b, env)?)?;
                    return Ok(Ev::Val(Value::Bool(bv)));
                }
                let av = match self.eval_expr(a, env)? { Ev::Val(v) => v, p => return Ok(p) };
                let bv = match self.eval_expr(b, env)? { Ev::Val(v) => v, p => return Ok(p) };
                Ok(Ev::Val(eval_bin(op, av, bv)?))
            }
            Expr::Call(name, args) => {
                let mut vals = Vec::new();
                for a in args { match self.eval_expr(a, env)? { Ev::Val(v) => vals.push(v), p => return Ok(p) } }
                let f = self.funcs.get(name).ok_or_else(|| format!("no fn `{}`", name))?.clone();
                self.call(&f, vals).map(Ev::Val)
            }
        }
    }

    fn call(&mut self, f: &Func, args: Vec<Value>) -> Result<Value, String> {
        let mut env = BTreeMap::new();
        for (i, (n, _)) in f.params.iter().enumerate() { env.insert(n.clone(), args.get(i).cloned().unwrap_or(Value::Null)); }
        match self.run_stmts(&f.body, &mut env)? {
            Flow::Ret(v) => Ok(v),
            Flow::Prop(e) => Ok(Value::Result(false, Box::new(e))), // `?` writes Err out of this fn
            Flow::None => Ok(Value::Null),
        }
    }

    fn run_stmts(&mut self, stmts: &[Stmt], env: &mut BTreeMap<String, Value>) -> Result<Flow, String> {
        for s in stmts {
            match s {
                Stmt::Val { name, init, .. } => {
                    match self.eval_expr(init, env)? {
                        Ev::Val(v) => { env.insert(name.clone(), v); }
                        Ev::Prop(e) => return Ok(Flow::Prop(e)),
                    }
                }
                Stmt::Assign(name, e) => {
                    match self.eval_expr(e, env)? {
                        Ev::Val(v) => { env.insert(name.clone(), v); }
                        Ev::Prop(e) => return Ok(Flow::Prop(e)),
                    }
                }
                Stmt::Print(e) => {
                    match self.eval_expr(e, env)? {
                        Ev::Val(v) => self.out.push(v.show()),
                        Ev::Prop(e) => return Ok(Flow::Prop(e)),
                    }
                }
                Stmt::Return(e) => {
                    match self.eval_expr(e, env)? {
                        Ev::Val(v) => return Ok(Flow::Ret(v)),
                        Ev::Prop(e) => return Ok(Flow::Prop(e)),
                    }
                }
                Stmt::If { cond, then, els } => {
                    let c = match self.eval_expr(cond, env)? { Ev::Val(v) => v, p => return prop_flow(p) };
                    let take_then = matches!(c, Value::Bool(true));
                    let branch = if take_then { then } else { els };
                    match self.run_stmts(branch, env)? {
                        Flow::None => {}
                        other => return Ok(other),
                    }
                }
                Stmt::While { cond, body } => {
                    loop {
                        let c = match self.eval_expr(cond, env)? { Ev::Val(v) => v, p => return prop_flow(p) };
                        if !matches!(c, Value::Bool(true)) { break; }
                        match self.run_stmts(body, env)? {
                            Flow::None => {}
                            other => return Ok(other),
                        }
                    }
                }
            }
        }
        Ok(Flow::None)
    }
}

enum Flow { None, Ret(Value), Prop(Value) }

fn prop_flow(p: Ev) -> Result<Flow, String> { match p { Ev::Prop(e) => Ok(Flow::Prop(e)), _ => Ok(Flow::None) } }

fn as_bool(ev: Ev) -> Result<bool, String> {
    match ev { Ev::Val(Value::Bool(b)) => Ok(b), Ev::Val(v) => Err(format!("expected bool, got {}", v.show())), Ev::Prop(_) => Err("propagation in bool context".into()) }
}

fn eval_bin(op: &str, a: Value, b: Value) -> Result<Value, String> {
    if op == "+" {
        if let (Value::Str(x), Value::Str(y)) = (&a, &b) { return Ok(Value::Str(format!("{}{}", x, y))); }
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Ok(Value::Int(match op {
            "+" => x + y, "-" => x - y, "*" => x * y,
            "/" => if y == 0 { return Err("division by zero".into()); } else { x / y },
            "%" => if y == 0 { return Err("mod by zero".into()); } else { x % y },
            "==" => return Ok(Value::Bool(x == y)), "!=" => return Ok(Value::Bool(x != y)),
            "<" => return Ok(Value::Bool(x < y)), ">" => return Ok(Value::Bool(x > y)),
            "<=" => return Ok(Value::Bool(x <= y)), ">=" => return Ok(Value::Bool(x >= y)),
            _ => return Err(format!("bad op {}", op)),
        })),
        (Value::Bool(x), Value::Bool(y)) => match op {
            "==" => Ok(Value::Bool(x == y)), "!=" => Ok(Value::Bool(x != y)), _ => Err("bad bool op".into()),
        },
        (Value::Str(x), Value::Str(y)) => match op {
            "==" => Ok(Value::Bool(x == y)), "!=" => Ok(Value::Bool(x != y)), _ => Err("bad str op".into()),
        },
        // null comparisons: `x == null` / `x != null`
        (Value::Null, Value::Null) => Ok(Value::Bool(op == "==")),
        (Value::Null, _) | (_, Value::Null) => Ok(Value::Bool(op == "!=" || op == "==")),
        _ => Err("type mismatch in binary (should have been caught by checker)".into()),
    }
}

/// Run a Jade program: type-check first (rejecting ill-typed code), then evaluate `main`.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src).map_err(|e| e)?, i: 0 };
    let funcs = p.parse_program()?;
    let mut map: BTreeMap<String, Func> = BTreeMap::new();
    for f in funcs { map.insert(f.name.clone(), f); }
    let main = map.get("main").cloned().ok_or_else(|| "no `main` function".to_string())?;
    let mut ev = Eval { funcs: &map, out: Vec::new() };
    ev.call(&main, Vec::new())?;
    Ok(ev.out)
}

/// Frontend entry (compile-to-IR is not wired for Jade's typed semantics yet; Jade runs on
/// its own typed evaluator). Kept for API symmetry with other languages.
pub fn check_and_run(src: &str) -> Result<Vec<String>, String> { run(src) }

// ---------------- Language plugin impl (see src/plugin.rs) ----------------

/// Jade as a `Language` plugin: static typing + `T?` + Result/`?`, on a typed evaluator.
pub struct JadeLang;

impl crate::plugin::Language for JadeLang {
    fn name(&self) -> &'static str { "jade" }
    fn ext(&self) -> &'static str { "jad" }
    fn runtime(&self) -> crate::plugin::RuntimeSpec {
        crate::plugin::RuntimeSpec { gc: crate::managed::GcPolicy::MarkSweep, kind: crate::plugin::ExecKind::TypedEvaluator }
    }
    fn check(&self, src: &str) -> Result<(), crate::plugin::LangError> {
        check(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
    }
    fn lower_ssa(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        lower_ssa(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
    fn lower(&self, _src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        // Jade's full semantics (T?, Result/?, null narrowing) live in the typed evaluator;
        // the shared-IR lowering covers a subset. For now the plugin reports it via run_typed.
        Err(crate::plugin::LangError::new(crate::plugin::Phase::Lower, "jade runs on its typed evaluator (see run_typed)"))
    }
    fn run_typed(&self, src: &str) -> Result<alloc::vec::Vec<alloc::string::String>, crate::plugin::LangError> {
        run(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Runtime, e))
    }
}

/// Factory used by the registry.
pub fn plugin() -> alloc::boxed::Box<dyn crate::plugin::Language> { alloc::boxed::Box::new(JadeLang) }

// ---------------- Unified lowering: Jade AST -> canonical SSA IR ----------------
//
// Jade lowers to the ONE SSA IR. Result/`?` is modeled with the family Result builtins:
// `Ok(e)`/`Err(e)` build a Result value; `expr?` checks `IsErr` and, on Err, returns the
// Result from the enclosing function (matching the evaluator's propagation), else unwraps.

use crate::ir::B;
use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

fn jssa_expr(b: &mut Sb, e: &Expr, fns: &alloc::collections::BTreeMap<String, u16>) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Str(s) => b.const_str(s),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Null => b.const_i64(0),
        Expr::Var(n) => b.load(n).map_err(|e| format!("{}", e))?,
        Expr::Neg(x) => { let a = jssa_expr(b, x, fns)?; b.neg(a) }
        Expr::Ok(x) => { let a = jssa_expr(b, x, fns)?; b.builtin(B::OkNew, &[a], STy::Unit) }
        Expr::Err(x) => { let a = jssa_expr(b, x, fns)?; b.builtin(B::ErrNew, &[a], STy::Unit) }
        Expr::Try(x) => {
            let r = jssa_expr(b, x, fns)?;
            // if IsErr(r) { return r } else { unwrap(r) }
            let is_err = b.builtin(B::IsErr, &[r], STy::Bool);
            // capture r in a slot so both arms see it
            b.define("__try", r);
            // We need the value AFTER the branch; use if_else with a merge reg.
            let is_err2 = is_err;
            let mut merged: Option<Reg> = None;
            b.if_else(
                is_err2,
                |bb| { let rv = bb.load("__try").map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?; bb.ret(rv); Ok(()) },
                |bb| { let rv = bb.load("__try").map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?; let u = bb.builtin(B::Unwrap, &[rv], STy::I64); bb.define("__try", u); Ok(()) },
            ).map_err(|e| format!("{}", e))?;
            merged = Some(b.load("__try").map_err(|e| format!("{}", e))?);
            merged.unwrap()
        }
        Expr::Bin(op, x, y) => {
            let a = jssa_expr(b, x, fns)?;
            let c = jssa_expr(b, y, fns)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
                o => return Err(format!("jade ssa: bad op {}", o)),
            };
            b.bin(o, a, c)
        }
        Expr::Call(name, args) => {
            let mut regs = Vec::new();
            for a in args { regs.push(jssa_expr(b, a, fns)?); }
            match fns.get(name) {
                Some(fi) => b.call(*fi, &regs, STy::I64),
                None => b.call_extern(name, &regs, STy::I64),
            }
        }
    })
}

fn jssa_stmts(b: &mut Sb, stmts: &[Stmt], fns: &alloc::collections::BTreeMap<String, u16>) -> Result<(), crate::ssa::SsaError> {
    for s in stmts {
        match s {
            Stmt::Val { name, init, .. } => {
                let r = jssa_expr(b, init, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.define(name, r);
            }
            Stmt::Assign(n, e) => {
                let r = jssa_expr(b, e, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.define(n, r);
            }
            Stmt::Print(e) => {
                let r = jssa_expr(b, e, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.print(r);
            }
            Stmt::Return(e) => {
                let r = jssa_expr(b, e, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.ret(r);
            }
            Stmt::If { cond, then, els } => {
                let c = jssa_expr(b, cond, fns).map_err(crate::ssa::SsaError::Msg)?;
                b.if_else(c,
                    |bb| jssa_stmts(bb, then, fns),
                    |bb| jssa_stmts(bb, els, fns))?;
            }
            Stmt::While { cond, body } => {
                let cond = cond.clone();
                let body = body.to_vec();
                b.while_loop(
                    |bb| jssa_expr(bb, &cond, fns).map_err(crate::ssa::SsaError::Msg),
                    |bb| jssa_stmts(bb, &body, fns))?;
            }
        }
    }
    Ok(())
}

/// Lower a Jade program to the canonical SSA IR.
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
        jssa_stmts(&mut b, &f.body, &idx).map_err(|e| format!("{}", e))?;
        pb.add(b.finish());
    }
    pb.build()
}
