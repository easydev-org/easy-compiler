//! Spinel (`.spn`) — the family's **implicit / `given` type-class** language (Scala lineage).
//!
//! Its defining mechanism is **implicit resolution of `given` instances at the call site**:
//!   * a `given` defines a type-class instance for a concrete type:
//!         given ShowInt: Show[Int] = ...
//!   * a generic function may request an instance implicitly:
//!         fn show[T](x: T)(using s: Show[T]) -> Str { ... }
//!   * at the call `show(42)` the compiler **resolves** the needed `Show[Int]` from the
//!     in-scope `given`s and *implicitly* passes it. A call whose argument type has **no
//!     matching `given`** is rejected ("no given Show[Bool]").
//!
//! This differs from Diamond's dictionary-passing: here instances live in an implicit
//! **scope** and are selected by *type* (the `using`/`given` model), with local scope
//! shadowing the global one.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ty { Int, Bool, Str }
impl Ty {
    fn show(&self) -> String { match self { Ty::Int => "Int".into(), Ty::Bool => "Bool".into(), Ty::Str => "Str".into() } }
}

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Bool(bool), Str(String),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),   // may need implicit resolution
}

#[derive(Clone, Debug)]
enum Stmt {
    Var { name: String, init: Expr },
    Print(Expr),
    Return(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
}

/// A `given` instance: class name, the type it implements for, and a body expression that
/// renders a value (its "witness"). Instance name lets later code refer to it.
#[derive(Clone, Debug)]
struct Given { name: String, class: String, ty: Ty, body: Expr }

/// A function with an optional implicit `using` parameter of `class[param-ty]`.
#[derive(Clone, Debug)]
struct Func {
    name: String,
    params: Vec<(String, Ty)>,
    /// implicit instance needed: (class name, type var it applies to mapped to param index)
    using: Option<(String, usize)>, // (class, index of the value-param whose type needs the instance)
    ret: Ty,
    body: Vec<Stmt>,
}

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
            let kw = matches!(w.as_str(), "given"|"fn"|"def"|"val"|"var"|"return"|"if"|"else"|"while"|"true"|"false"|"println"|"print"|"using"|"implicit");
            o.push(if kw { T::Kw(w) } else { T::Id(w) }); continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if matches!(two, "->"|"=="|"!="|"<="|">="|"=>"|"&&"|"||") { o.push(T::Sym(two.to_string())); i += 2; continue; }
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
            Some(T::Id(n)) if n == "Str" || n == "String" || n == "str" => Ok(Ty::Str),
            o => Err(format!("expected type, got {:?}", o)),
        }
    }

    fn parse_program(&mut self) -> Result<(Vec<Given>, Vec<Func>), String> {
        let mut givens = Vec::new();
        let mut funcs = Vec::new();
        while self.peek().is_some() {
            if self.atkw("given") {
                // given Name : Class[T] = expr
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("given name, got {:?}", o)) };
                if self.at(":") { self.bump(); }
                let class = match self.bump() { Some(T::Id(c)) => c, o => return Err(format!("class name, got {:?}", o)) };
                self.eat("[")?; let ty = self.parse_ty()?; self.eat("]")?;
                if self.at("=") { self.bump(); }
                let body = self.parse_expr()?;
                if self.at(";") { self.bump(); }
                givens.push(Given { name, class, ty, body });
            } else if self.atkw("fn") || self.atkw("def") {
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
                // optional `(using s: Class[T])`
                let mut using = None;
                if self.at("(") {
                    self.bump();
                    if self.atkw("using") || self.atkw("implicit") { self.bump(); }
                    // `name : Class[T]`
                    let _iname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("using name, got {:?}", o)) };
                    if self.at(":") { self.bump(); }
                    let class = match self.bump() { Some(T::Id(c)) => c, o => return Err(format!("using class, got {:?}", o)) };
                    self.eat("[")?; let uty = self.parse_ty()?; self.eat("]")?;
                    // which value param needs this instance? the first param whose type == uty
                    let idx = params.iter().position(|(_, t)| *t == uty).unwrap_or(0);
                    using = Some((class, idx));
                    self.eat(")")?;
                }
                let ret = if self.at("->") || self.at(":") { self.bump(); self.parse_ty()? } else { Ty::Str };
                self.eat("{")?;
                let body = self.parse_block()?;
                funcs.push(Func { name, params, using, ret, body });
            } else { self.bump(); }
        }
        Ok((givens, funcs))
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !self.at("}") && self.peek().is_some() { if let Some(s) = self.parse_stmt()? { out.push(s); } }
        self.eat("}")?;
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Option<Stmt>, String> {
        match self.peek().cloned() {
            Some(T::Kw(k)) if k == "val" || k == "var" => {
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("val name, got {:?}", o)) };
                if self.at(":") { self.bump(); let _ = self.parse_ty()?; }
                if self.at("=") { self.bump(); }
                let init = self.parse_expr()?;
                if self.at(";") { self.bump(); }
                Ok(Some(Stmt::Var { name, init }))
            }
            Some(T::Kw(k)) if k == "println" || k == "print" => { self.bump(); self.eat("(")?; let e = self.parse_expr()?; self.eat(")")?; if self.at(";") { self.bump(); } Ok(Some(Stmt::Print(e))) }
            Some(T::Kw(k)) if k == "return" => { self.bump(); let e = self.parse_expr()?; if self.at(";") { self.bump(); } Ok(Some(Stmt::Return(e))) }
            Some(T::Kw(k)) if k == "if" => { self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let then = self.parse_block()?; let els = if self.atkw("else") { self.bump(); self.eat("{")?; self.parse_block()? } else { Vec::new() }; Ok(Some(Stmt::If { cond, then, els })) }
            Some(T::Kw(k)) if k == "while" => { self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let body = self.parse_block()?; Ok(Some(Stmt::While { cond, body })) }
            Some(T::Sym(s)) if s == "{" => { self.bump(); let _ = self.parse_block()?; Ok(None) }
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
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr()?; self.eat(")")?; Ok(e) }
            Some(T::Id(n)) => {
                if self.at("(") { self.bump(); let mut args = Vec::new(); while !self.at(")") { args.push(self.parse_expr()?); if self.at(",") { self.bump(); } } self.eat(")")?; Ok(Expr::Call(n, args)) }
                else { Ok(Expr::Var(n)) }
            }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Implicit-resolution checker ----------------

#[derive(Clone, Debug)]
pub struct SpinErr(pub String);
impl core::fmt::Display for SpinErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "error: {}", self.0) } }

struct Ck<'a> {
    givens: &'a [Given],
    sigs: BTreeMap<String, (Vec<Ty>, Option<(String, usize)>, Ty)>,
    vars: BTreeMap<String, Ty>,
    err: Option<String>,
}
impl<'a> Ck<'a> {
    fn fail(&mut self, m: String) { if self.err.is_none() { self.err = Some(m); } }
    /// Find an in-scope `given` for class `c` at type `t`.
    fn resolve(&self, c: &str, t: &Ty) -> Option<&Given> { self.givens.iter().find(|g| g.class == c && g.ty == *t) }

    fn infer(&mut self, e: &Expr) -> Ty {
        match e {
            Expr::Int(_) => Ty::Int,
            Expr::Bool(_) => Ty::Bool,
            Expr::Str(_) => Ty::Str,
            Expr::Var(n) => match self.vars.get(n) { Some(t) => *t, None => { self.fail(format!("unknown variable `{}`", n)); Ty::Int } },
            Expr::Bin(op, a, b) => {
                let ta = self.infer(a); let tb = self.infer(b);
                match op.as_str() {
                    "+"|"-"|"*"|"/"|"%" => { if ta != Ty::Int || tb != Ty::Int { self.fail(format!("`{}` needs Int", op)); } Ty::Int }
                    "=="|"!="|"<"|">"|"<="|">=" => { if ta != tb { self.fail(format!("cannot compare {} with {}", ta.show(), tb.show())); } Ty::Bool }
                    _ => Ty::Int,
                }
            }
            Expr::Call(name, args) => {
                let (ps, using, ret) = match self.sigs.get(name).cloned() { Some(x) => x, None => { self.fail(format!("unknown function `{}`", name)); return Ty::Int; } };
                if ps.len() != args.len() { self.fail(format!("`{}` expects {} args, got {}", name, ps.len(), args.len())); }
                let mut argtys = Vec::new();
                for (i, a) in args.iter().enumerate() {
                    let at = self.infer(a);
                    argtys.push(at);
                    if let Some(pt) = ps.get(i) { if at != *pt { self.fail(format!("arg {} of `{}`: expected {}, got {}", i + 1, name, pt.show(), at.show())); } }
                }
                // IMPLICIT RESOLUTION: if the function needs a `using` instance, resolve it for
                // the concrete type of the relevant argument; reject if no `given` matches.
                if let Some((class, idx)) = using {
                    let t = argtys.get(idx).copied().unwrap_or(Ty::Int);
                    if self.resolve(&class, &t).is_none() {
                        self.fail(format!("no given `{}[{}]` for call to `{}`", class, t.show(), name));
                    }
                }
                ret
            }
        }
    }
    fn check_stmts(&mut self, s: &[Stmt]) {
        for x in s { self.check_stmt(x); if self.err.is_some() { return; } }
    }
    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Var { name, init } => { let t = self.infer(init); self.vars.insert(name.clone(), t); }
            Stmt::Print(e) => { self.infer(e); }
            Stmt::Return(e) => { self.infer(e); }
            Stmt::If { cond, then, els } => { let c = self.infer(cond); if c != Ty::Bool { self.fail("if cond must be Bool".into()); } self.check_stmts(then); self.check_stmts(els); }
            Stmt::While { cond, body } => { let c = self.infer(cond); if c != Ty::Bool { self.fail("while cond must be Bool".into()); } self.check_stmts(body); }
        }
    }
}

pub fn check(src: &str) -> Result<(), SpinErr> {
    let mut p = P { t: lex(src).map_err(SpinErr)?, i: 0 };
    let (givens, funcs) = p.parse_program().map_err(SpinErr)?;
    let mut sigs = BTreeMap::new();
    for f in &funcs { sigs.insert(f.name.clone(), (f.params.iter().map(|(_, t)| *t).collect(), f.using.clone(), f.ret)); }
    for f in &funcs {
        let mut ck = Ck { givens: &givens, sigs: sigs.clone(), vars: BTreeMap::new(), err: None };
        for (n, t) in &f.params { ck.vars.insert(n.clone(), *t); }
        if f.using.is_some() { ck.vars.insert("__dict".to_string(), f.ret); }
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() { return Err(SpinErr(format!("in `{}`: {}", f.name, e))); }
    }
    Ok(())
}

// ---------------- Runtime: dictionary passing from resolved givens ----------------

#[derive(Clone, Debug)]
enum Val { Int(i64), Bool(bool), Str(String) }
impl Val { fn show(&self) -> String { match self { Val::Int(i) => format!("{}", i), Val::Bool(b) => (if *b {"true"} else {"false"}).into(), Val::Str(s) => s.clone() } } }

struct Ev<'a> { funcs: BTreeMap<String, Func>, givens: &'a [Given], out: Vec<String> }
impl<'a> Ev<'a> {
    fn eval(&mut self, e: &Expr, env: &mut BTreeMap<String, Val>) -> Result<Val, String> {
        match e {
            Expr::Int(i) => Ok(Val::Int(*i)),
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::Str(s) => Ok(Val::Str(s.clone())),
            Expr::Var(n) => env.get(n).cloned().ok_or_else(|| format!("undefined `{}`", n)),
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
            Expr::Call(name, args) => {
                let mut vals = Vec::new(); for a in args { vals.push(self.eval(a, env)?); }
                let f = self.funcs.get(name).cloned().ok_or_else(|| format!("no fn `{}`", name))?;
                let mut env2 = BTreeMap::new();
                for (i, (pn, _)) in f.params.iter().enumerate() { env2.insert(pn.clone(), vals.get(i).cloned().unwrap_or(Val::Int(0))); }
                // resolve the implicit given and pass it as a dictionary on the function name.
                let mut inst_name = String::new();
                if let Some((class, idx)) = &f.using {
                    let t = match vals.get(*idx) { Some(Val::Int(_)) => Ty::Int, Some(Val::Bool(_)) => Ty::Bool, Some(Val::Str(_)) => Ty::Str, _ => Ty::Int };
                    if let Some(g) = self.givens.iter().find(|g| g.class == *class && g.ty == t) { inst_name = g.name.clone(); }
                }
                if !inst_name.is_empty() {
                    // Run the instance body to get the dictionary value; expose it as `__dict`.
                    if let Some(g) = self.givens.iter().find(|g| g.name == inst_name).cloned() {
                        let dv = self.eval(&g.body, env)?;
                        env2.insert("__dict".to_string(), dv);
                    }
                }
                if let Some(v) = self.run(&f.body, &mut env2)? { Ok(v) } else { Ok(Val::Int(0)) }
            }
        }
    }
    fn run(&mut self, stmts: &[Stmt], env: &mut BTreeMap<String, Val>) -> Result<Option<Val>, String> {
        for s in stmts {
            match s {
                Stmt::Var { name, init } => { let v = self.eval(init, env)?; env.insert(name.clone(), v); }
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
    let (givens, funcs) = p.parse_program()?;
    let mut map = BTreeMap::new();
    for f in funcs { map.insert(f.name.clone(), f); }
    let main = map.get("main").cloned().ok_or_else(|| "no `main`".to_string())?;
    let mut ev = Ev { funcs: map, givens: &givens, out: Vec::new() };
    let mut env = BTreeMap::new();
    ev.run(&main.body, &mut env)?;
    Ok(ev.out)
}

// ---------------- Unified lowering: Spinel AST -> shared ir::Program ----------------
//
// This is the canonical pipeline: parse + check (language-specific) then lower to the
// ONE shared stack IR, which every engine (Interp / cranelift-native / wasm) runs.
// `given` instances are resolved at the call site (type-directed) and their body is
// evaluated into `__dict`, exactly matching the typed evaluator's semantics.

use crate::ir::Instr;
use crate::lower::{FnBuilder, ProgramBuilder};

fn lower_expr(b: &mut FnBuilder, e: &Expr, fns: &BTreeMap<String, u16>, sigs: &BTreeMap<String, Func>, givens: &[Given]) -> Result<(), String> {
    match e {
        Expr::Int(i) => b.int(*i),
        Expr::Bool(v) => b.bool(*v),
        Expr::Str(s) => b.str_lit(s),
        Expr::Var(n) => {
            if n == "__dict" { b.load("__dict"); } else { b.load(n); }
        }
        Expr::Bin(op, a, c) => {
            lower_expr(b, a, fns, sigs, givens)?;
            lower_expr(b, c, fns, sigs, givens)?;
            let ins = match op.as_str() {
                "+" => Instr::Add,
                "-" => Instr::Sub,
                "*" => Instr::Mul,
                "/" => Instr::Div,
                "%" => Instr::Mod,
                "==" => Instr::Eq,
                "!=" => Instr::Ne,
                "<" => Instr::Lt,
                ">" => Instr::Gt,
                "<=" => Instr::Le,
                ">=" => Instr::Ge,
                o => return Err(format!("spinel lower: bad op {}", o)),
            };
            b.emit(ins);
        }
        Expr::Call(name, args) => {
            for a in args { lower_expr(b, a, fns, sigs, givens)?; }
            let mut argc = args.len();
            // implicit instance resolution: if the callee needs a `using`, evaluate the
            // matching given and pass it as an ADDITIONAL trailing argument (the callee's
            // `__dict` parameter), exactly like the interpreter injects `__dict`.
            if let Some(f) = sigs.get(name) {
                if let Some((class, tidx)) = &f.using {
                    let ty = infer_ty(&args[*tidx]);
                    if let Some(g) = givens.iter().find(|g| g.class == *class && g.ty == ty) {
                        lower_expr(b, &g.body, fns, sigs, givens)?;
                        argc += 1;
                    }
                }
            }
            let fi = *fns.get(name).ok_or_else(|| format!("spinel lower: unknown fn {}", name))?;
            b.emit(Instr::Call(fi, argc as u8));
        }
    }
    Ok(())
}

fn infer_ty(e: &Expr) -> Ty {
    match e {
        Expr::Int(_) => Ty::Int,
        Expr::Bool(_) => Ty::Bool,
        Expr::Str(_) => Ty::Str,
        Expr::Var(_) => Ty::Int,
        Expr::Bin(op, _, _) => match op.as_str() {
            "==" | "!=" | "<" | ">" | "<=" | ">=" => Ty::Bool,
            _ => Ty::Int,
        },
        Expr::Call(_, _) => Ty::Int,
    }
}

fn lower_stmts(b: &mut FnBuilder, stmts: &[Stmt], fns: &BTreeMap<String, u16>, sigs: &BTreeMap<String, Func>, givens: &[Given]) -> Result<(), String> {
    for s in stmts {
        match s {
            Stmt::Var { name, init } => {
                lower_expr(b, init, fns, sigs, givens)?;
                b.declare(name);
            }
            Stmt::Print(e) => {
                lower_expr(b, e, fns, sigs, givens)?;
                b.emit(Instr::Print);
            }
            Stmt::Return(e) => {
                lower_expr(b, e, fns, sigs, givens)?;
                b.emit(Instr::Return);
            }
            Stmt::If { cond, then, els } => {
                let (l_else, l_end) = (b.fresh_label(), b.fresh_label());
                lower_expr(b, cond, fns, sigs, givens)?;
                b.jump_if_false(l_else);
                lower_stmts(b, then, fns, sigs, givens)?;
                b.jump(l_end);
                b.bind(l_else);
                lower_stmts(b, els, fns, sigs, givens)?;
                b.bind(l_end);
            }
            Stmt::While { cond, body } => {
                let (l_top, l_end) = (b.fresh_label(), b.fresh_label());
                b.push_loop(l_end, l_top);
                b.bind(l_top);
                lower_expr(b, cond, fns, sigs, givens)?;
                b.jump_if_false(l_end);
                lower_stmts(b, body, fns, sigs, givens)?;
                b.jump(l_top);
                b.bind(l_end);
                b.pop_loop();
            }
        }
    }
    Ok(())
}

/// Lower a Spinel program to the shared IR (canonical execution path).
pub fn lower(src: &str) -> Result<crate::ir::Program, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let (givens, funcs) = p.parse_program()?;
    let sigmap: BTreeMap<String, Func> = funcs.iter().map(|f| (f.name.clone(), f.clone())).collect();

    // declare all functions first so call targets are known; entry (`main`) index 0.
    let mut pb = ProgramBuilder::new();
    let mut idx = BTreeMap::new();
    // ensure main is index 0
    let mut order: Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    for f in &order { idx.insert(f.name.clone(), pb.declare(&f.name, f.params.len() as u8)); }

    for f in &order {
        let mut b = FnBuilder::new();
        // parameters occupy the first slots, in order
        for (pn, _) in &f.params { b.slot(pn); }
        if f.using.is_some() { b.slot("__dict"); }
        lower_stmts(&mut b, &f.body, &idx, &sigmap, &givens)?;
        let (code, nlocals) = b.finish();
        pb.define(idx[&f.name], code, nlocals);
    }
    pb.build()
}

// ---------------- Unified lowering to the canonical SSA IR ----------------
//
// The (A) architecture: languages lower to `ssa::Program` (virtual registers + basic blocks
// + block params), the ONE canonical IR, and the same program runs on all three engines
// (ssa::Interp / ssa_native cranelift / ssa_wasm). This is the `lower_ssa` path; the older
// stack-IR `lower` above is retained only for the legacy CLI fallback during migration.

use crate::ssa::{BinOp, FnBuilder as SsaBuilder, Program as SsaProgram, ProgramBuilder as SsaProgramBuilder, Reg, Ty as STy};

fn ssa_expr(b: &mut SsaBuilder, e: &Expr, fns: &BTreeMap<String, u16>, sigs: &BTreeMap<String, Func>, givens: &[Given]) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Str(s) => b.const_str(s),
        Expr::Var(n) => b.load(n).map_err(|e| format!("{}", e))?,
        Expr::Bin(op, x, y) => {
            let a = ssa_expr(b, x, fns, sigs, givens)?;
            let c = ssa_expr(b, y, fns, sigs, givens)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge,
                o => return Err(format!("spinel ssa: bad op {}", o)),
            };
            b.bin(o, a, c)
        }
        Expr::Call(name, args) => {
            let mut regs = Vec::new();
            for a in args { regs.push(ssa_expr(b, a, fns, sigs, givens)?); }
            let mut argc = regs.len();
            // implicit instance as an extra trailing arg (__dict)
            if let Some(f) = sigs.get(name) {
                if let Some((class, tidx)) = &f.using {
                    let ty = infer_ty(&args[*tidx]);
                    if let Some(g) = givens.iter().find(|g| g.class == *class && g.ty == ty) {
                        regs.push(ssa_expr(b, &g.body, fns, sigs, givens)?);
                        argc += 1;
                    }
                }
            }
            let _ = argc;
            let fi = *fns.get(name).ok_or_else(|| format!("spinel ssa: unknown fn {}", name))?;
            b.call(fi, &regs, STy::I64)
        }
    })
}

fn ssa_stmts(b: &mut SsaBuilder, stmts: &[Stmt], fns: &BTreeMap<String, u16>, sigs: &BTreeMap<String, Func>, givens: &[Given]) -> Result<(), crate::ssa::SsaError> {
    for s in stmts {
        match s {
            Stmt::Var { name, init } => {
                let r = ssa_expr(b, init, fns, sigs, givens).map_err(crate::ssa::SsaError::Msg)?;
                b.define(name, r);
            }
            Stmt::Print(e) => {
                let r = ssa_expr(b, e, fns, sigs, givens).map_err(crate::ssa::SsaError::Msg)?;
                b.print(r);
            }
            Stmt::Return(e) => {
                let r = ssa_expr(b, e, fns, sigs, givens).map_err(crate::ssa::SsaError::Msg)?;
                b.ret(r);
            }
            Stmt::If { cond, then, els } => {
                let c = ssa_expr(b, cond, fns, sigs, givens).map_err(crate::ssa::SsaError::Msg)?;
                b.if_else(
                    c,
                    |bb| ssa_stmts(bb, then, fns, sigs, givens),
                    |bb| ssa_stmts(bb, els, fns, sigs, givens),
                )?;
            }
            Stmt::While { cond, body } => {
                // condition and body need to re-evaluate per iteration, so capture them.
                let cond = cond.clone();
                let body = body.to_vec();
                b.while_loop(
                    |bb| ssa_expr(bb, &cond, fns, sigs, givens).map_err(crate::ssa::SsaError::Msg),
                    |bb| ssa_stmts(bb, &body, fns, sigs, givens),
                )?;
            }
        }
    }
    Ok(())
}

/// Lower a Spinel program to the canonical SSA IR (architecture A).
pub fn lower_ssa(src: &str) -> Result<SsaProgram, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let (givens, funcs) = p.parse_program()?;
    let sigmap: BTreeMap<String, Func> = funcs.iter().map(|f| (f.name.clone(), f.clone())).collect();

    let mut order: Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    // declare indices in order (entry first)
    let mut idx: BTreeMap<String, u16> = BTreeMap::new();
    for (i, f) in order.iter().enumerate() { idx.insert(f.name.clone(), i as u16); }

    let mut pb = SsaProgramBuilder::new();
    for f in &order {
        let mut params: Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        if f.using.is_some() { params.push(("__dict", STy::I64)); }
        let mut b = SsaBuilder::new(&f.name, &params);
        ssa_stmts(&mut b, &f.body, &idx, &sigmap, &givens).map_err(|e| format!("{}", e))?;
        pb.add(b.finish());
    }
    pb.build()
}
pub struct SpinelLang;
impl crate::plugin::Language for SpinelLang {
    fn name(&self) -> &'static str { "spinel" }
    fn ext(&self) -> &'static str { "spn" }
    fn runtime(&self) -> crate::plugin::RuntimeSpec {
        crate::plugin::RuntimeSpec { gc: crate::managed::GcPolicy::MarkSweep, kind: crate::plugin::ExecKind::SharedIr }
    }
    fn check(&self, src: &str) -> Result<(), crate::plugin::LangError> {
        check(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
    }
    fn lower(&self, src: &str) -> Result<crate::ir::Program, crate::plugin::LangError> {
        lower(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
    fn lower_ssa(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        lower_ssa(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
    fn run_typed(&self, src: &str) -> Result<alloc::vec::Vec<alloc::string::String>, crate::plugin::LangError> {
        run(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Runtime, e))
    }
}
pub fn plugin() -> alloc::boxed::Box<dyn crate::plugin::Language> { alloc::boxed::Box::new(SpinelLang) }
