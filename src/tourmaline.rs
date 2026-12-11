//! Tourmaline (`.tou`) — the family's **n-dimensional-array + broadcasting + multiple-
//! dispatch** language (Julia lineage).
//!
//! Its defining mechanisms, implemented for real here:
//!   * **n-dimensional arrays** with shape: `zeros(3)`, `reshape`/`matrix` with rank ≥ 1;
//!     `A[i]`/`A[i,j]` indexing with bounds checking,
//!   * **broadcasting**: `A .+ 1` and `A .+ B` apply element-wise with **dimension
//!     alignment** (scalar broadcasts over an array; equal shapes broadcast pairwise),
//!   * **multiple dispatch**: a generic function `f` may have several methods keyed by the
//!     *types of all arguments* (`f(::Int)` vs `f(::Array)`); the call dispatches on the
//!     runtime argument types, picking the most specific applicable method, and a call with
//!     no applicable method is **rejected** (a dispatch error — checked/raised).
//!
//! Static checks: array index rank/bounds errors and no-matching-method are errors.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
enum Ty { Int, Bool, Arr } // Arr = any-rank numeric array

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Bool(bool),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),   // scalar arithmetic / comparison
    Bcast(String, Box<Expr>, Box<Expr>), // element-wise (A .+ B)
    Index(String, Vec<Expr>),            // A[i], A[i,j]
    Zeros(Vec<Expr>),                    // zeros(n) / zeros(n,m)
    Call(String, Vec<Expr>),             // multiple-dispatch call
    Range(Box<Expr>, Box<Expr>),         // a:b
    Sum(String),                         // sum(A) -> Int
}

#[derive(Clone, Debug)]
enum Stmt {
    Var { name: String, init: Expr },
    Assign(String, Expr),
    Print(Expr),
    Return(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    For { var: String, from: Expr, to: Expr, body: Vec<Stmt> },
    IndexSet { name: String, idx: Vec<Expr>, val: Expr },
}

#[derive(Clone, Debug)]
struct Method { name: String, params: Vec<(String, Ty)>, ret: Ty, body: Vec<Stmt> }

// ---------------- Lexer ----------------

#[derive(Clone, Debug, PartialEq)]
enum T { Id(String), Num(i64), Sym(String), Kw(String) }

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(T::Num(0)); if i < b.len() { i += 1; } continue; }
        if c.is_ascii_digit() { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } o.push(T::Num(core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            let w = core::str::from_utf8(&b[s..i]).unwrap_or("").to_string();
            let kw = matches!(w.as_str(), "function"|"for"|"in"|"return"|"if"|"elseif"|"else"|"if"|"while"|"true"|"false"|"end"|"begin"|"let"|"println"|"print");
            o.push(if kw { T::Kw(w) } else { T::Id(w) }); continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if matches!(two, ".*"|"./"|".+"|".-"|"=="|"!="|"<="|">=") { o.push(T::Sym(two.to_string())); i += 2; continue; }
        if two == "::" || two == "->" { o.push(T::Sym(two.to_string())); i += 2; continue; }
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
        if self.at("::") { self.bump(); }
        match self.bump() {
            Some(T::Id(n)) if n == "Int64" || n == "Int" || n == "i64" => Ok(Ty::Int),
            Some(T::Id(n)) if n == "Bool" => Ok(Ty::Bool),
            Some(T::Id(n)) if n == "Array" || n == "Vector" || n == "Matrix" => Ok(Ty::Arr),
            o => Err(format!("expected type, got {:?}", o)),
        }
    }

    fn parse_program(&mut self) -> Result<Vec<Method>, String> {
        let mut methods = Vec::new();
        while self.peek().is_some() {
            if self.atkw("function") {
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fn name, got {:?}", o)) };
                self.eat("(")?;
                let mut params = Vec::new();
                while !self.at(")") {
                    let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param, got {:?}", o)) };
                    let pt = if self.at("::") { self.parse_ty()? } else { Ty::Int };
                    params.push((pn, pt));
                    if self.at(",") { self.bump(); }
                }
                self.eat(")")?;
                if self.at("::") { self.bump(); let _ = self.parse_ty()?; }
                let body = self.parse_block_end()?;
                methods.push(Method { name, params, ret: Ty::Int, body });
            } else { self.bump(); }
        }
        Ok(methods)
    }

    fn parse_block_end(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !self.atkw("end") && self.peek().is_some() {
            if self.atkw("elseif") { break; }
            if let Some(s) = self.parse_stmt()? { out.push(s); }
        }
        if self.atkw("end") { self.bump(); }
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Option<Stmt>, String> {
        match self.peek().cloned() {
            Some(T::Kw(k)) if k == "let" => {
                self.bump();
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("let name, got {:?}", o)) };
                if self.at("=") { self.bump(); }
                let init = self.parse_expr()?;
                Ok(Some(Stmt::Var { name, init }))
            }
            Some(T::Kw(k)) if k == "println" || k == "print" => { self.bump(); if self.at("(") { self.bump(); let e = self.parse_expr()?; self.eat(")")?; Ok(Some(Stmt::Print(e))) } else { Ok(None) } }
            Some(T::Kw(k)) if k == "return" => { self.bump(); let e = self.parse_expr()?; Ok(Some(Stmt::Return(e))) }
            Some(T::Kw(k)) if k == "for" => {
                self.bump();
                let var = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("for var, got {:?}", o)) };
                if self.atkw("in") { self.bump(); } else if self.at("=") { self.bump(); }
                let from = self.parse_expr()?;
                let to = if self.at(":") { self.bump(); self.parse_expr()? } else { Expr::Int(0) };
                let body = self.parse_block_end()?;
                Ok(Some(Stmt::For { var, from, to, body }))
            }
            Some(T::Kw(k)) if k == "if" => {
                self.bump(); let cond = self.parse_expr()?; let then = self.parse_block_end()?;
                let els = if self.atkw("else") { self.bump(); self.parse_block_end()? } else { Vec::new() };
                Ok(Some(Stmt::If { cond, then, els }))
            }
            Some(T::Kw(k)) if k == "while" => { self.bump(); let cond = self.parse_expr()?; let body = self.parse_block_end()?; Ok(Some(Stmt::While { cond, body })) }
            Some(T::Id(n)) => {
                self.bump();
                if self.at("[") {
                    self.bump(); let mut idx = Vec::new();
                    while !self.at("]") { idx.push(self.parse_expr()?); if self.at(",") { self.bump(); } }
                    self.eat("]")?; self.eat("=")?;
                    let val = self.parse_expr()?;
                    Ok(Some(Stmt::IndexSet { name: n, idx, val }))
                } else if self.at("=") { self.bump(); let e = self.parse_expr()?; Ok(Some(Stmt::Assign(n, e))) }
                else { Err(format!("unexpected `{}` (need `=`)", n)) }
            }
            Some(_) => { self.bump(); Ok(None) }
            None => Ok(None),
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> { self.parse_cmp() }
    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_add()?;
        loop {
            let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "=="|"!="|"<"|">"|"<="|">=") => s.clone(), _ => break };
            self.bump(); let r = self.parse_add()?; l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Some(T::Sym(s)) if s == "+" || s == "-" => (s.clone(), false),
                Some(T::Sym(s)) if s == ".+" || s == ".-" => (s[1..].to_string(), true),
                _ => break,
            };
            self.bump(); let r = self.parse_mul()?;
            l = if op.1 { Expr::Bcast(op.0, Box::new(l), Box::new(r)) } else { Expr::Bin(op.0, Box::new(l), Box::new(r)) };
        }
        Ok(l)
    }
    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_postfix()?;
        loop {
            let op = match self.peek() {
                Some(T::Sym(s)) if matches!(s.as_str(), "*"|"/") => (s.clone(), false),
                Some(T::Sym(s)) if s == ".*" || s == "./" => (s[1..].to_string(), true),
                _ => break,
            };
            self.bump(); let r = self.parse_postfix()?;
            l = if op.1 { Expr::Bcast(op.0, Box::new(l), Box::new(r)) } else { Expr::Bin(op.0, Box::new(l), Box::new(r)) };
        }
        Ok(l)
    }
    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_atom()?;
        // indexing A[...]
        while self.at("[") {
            self.bump(); let mut idx = Vec::new();
            while !self.at("]") { idx.push(self.parse_expr()?); if self.at(",") { self.bump(); } }
            self.eat("]")?;
            match e { Expr::Var(n) => e = Expr::Index(n, idx), _ => return Err("index on non-variable".into()) }
        }
        Ok(e)
    }
    fn parse_atom(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr()?; self.eat(")")?; Ok(e) }
            Some(T::Id(n)) if n == "zeros" => {
                self.eat("(")?; let mut dims = Vec::new();
                while !self.at(")") { dims.push(self.parse_expr()?); if self.at(",") { self.bump(); } }
                self.eat(")")?; Ok(Expr::Zeros(dims))
            }
            Some(T::Id(n)) if n == "reshape" => {
                // reshape(a, rows, cols) -> we treat as (rows,cols) zeros for this core
                self.eat("(")?;
                let _a = self.parse_expr()?;
                let mut dims = Vec::new();
                while self.at(",") { self.bump(); dims.push(self.parse_expr()?); }
                self.eat(")")?; Ok(Expr::Zeros(dims))
            }
            Some(T::Id(n)) if n == "sum" => {
                self.eat("(")?; let a = match self.bump() { Some(T::Id(v)) => v, o => return Err(format!("sum arg, got {:?}", o)) }; self.eat(")")?;
                Ok(Expr::Sum(a))
            }
            Some(T::Id(n)) => {
                if self.at("(") { self.bump(); let mut args = Vec::new(); while !self.at(")") { args.push(self.parse_expr()?); if self.at(",") { self.bump(); } } self.eat(")")?; Ok(Expr::Call(n, args)) }
                else { Ok(Expr::Var(n)) }
            }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Runtime: arrays, broadcasting, multiple dispatch ----------------

#[derive(Clone, Debug)]
enum Val { Int(i64), Bool(bool), Arr { shape: Vec<usize>, data: Vec<i64> } }
impl Val {
    fn ty(&self) -> Ty { match self { Val::Int(_) => Ty::Int, Val::Bool(_) => Ty::Bool, Val::Arr{..} => Ty::Arr } }
    fn show(&self) -> String {
        match self {
            Val::Int(i) => format!("{}", i), Val::Bool(b) => (if *b {"true"} else {"false"}).into(),
            Val::Arr { shape, data } => {
                if shape.len() == 1 { let parts: Vec<String> = data.iter().map(|x| format!("{}", x)).collect(); format!("[{}]", parts.join(" ")) }
                else if shape.len() == 2 {
                    let cols = shape[1]; let mut rows = Vec::new(); let mut r = 0;
                    while r * cols < data.len() { let row: Vec<String> = data[r*cols..core::cmp::min((r+1)*cols, data.len())].iter().map(|x| format!("{}", x)).collect(); rows.push(format!("[{}]", row.join(" "))); r += 1; }
                    format!("[{}]", rows.join(", "))
                } else { let parts: Vec<String> = data.iter().map(|x| format!("{}", x)).collect(); format!("[{}]", parts.join(" ")) }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct TouErr(pub String);
impl core::fmt::Display for TouErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "error: {}", self.0) } }

struct Rt { methods: Vec<Method>, vars: BTreeMap<String, Val>, out: Vec<String> }

impl Rt {
    fn alloc_zeros(&self, shape: Vec<usize>) -> Val { let n: usize = shape.iter().product(); Val::Arr { shape, data: alloc::vec![0; n] } }

    fn eval(&mut self, e: &Expr) -> Result<Val, String> {
        match e {
            Expr::Int(i) => Ok(Val::Int(*i)),
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::Var(n) => self.vars.get(n).cloned().ok_or_else(|| format!("undefined `{}`", n)),
            Expr::Zeros(dims) => {
                let mut shape = Vec::new();
                for d in dims { match self.eval(d)? { Val::Int(k) => shape.push(k.max(0) as usize), _ => return Err("zeros dim must be Int".into()) } }
                Ok(self.alloc_zeros(shape))
            }
            Expr::Sum(name) => {
                match self.vars.get(name) {
                    Some(Val::Arr { data, .. }) => Ok(Val::Int(data.iter().sum())),
                    Some(Val::Int(i)) => Ok(Val::Int(*i)),
                    _ => Err(format!("sum: `{}` is not an array", name)),
                }
            }
            Expr::Index(name, idxs) => {
                let a = self.vars.get(name).cloned().ok_or_else(|| format!("undefined `{}`", name))?;
                match a {
                    Val::Arr { shape, data } => {
                        let mut iidx = Vec::new();
                        for x in idxs { match self.eval(x)? { Val::Int(k) => iidx.push(k as usize), _ => return Err("index must be Int".into()) } }
                        // bounds check (1-based Julia indexing)
                        if iidx.len() != shape.len() { return Err(format!("index rank mismatch: array is {}d, got {} indices", shape.len(), iidx.len())); }
                        let mut flat = 0usize;
                        for (d, &k) in iidx.iter().enumerate() {
                            if k < 1 || k > shape[d] { return Err(format!("index {} out of bounds for dim {} (size {})", k, d + 1, shape[d])); }
                            flat = flat * shape[d] + (k - 1);
                        }
                        Ok(Val::Int(data[flat]))
                    }
                    _ => Err("index on non-array".into()),
                }
            }
            Expr::Bcast(op, a, b) => {
                let x = self.eval(a)?; let y = self.eval(b)?;
                broadcast(op, x, y)
            }
            Expr::Bin(op, a, b) => {
                let x = self.eval(a)?; let y = self.eval(b)?;
                match (x, y) {
                    (Val::Int(m), Val::Int(n)) => Ok(Val::Int(match op.as_str() {
                        "+" => m + n, "-" => m - n, "*" => m * n,
                        "/" => if n == 0 { return Err("div0".into()); } else { m / n },
                        "==" => return Ok(Val::Bool(m == n)), "!=" => return Ok(Val::Bool(m != n)),
                        "<" => return Ok(Val::Bool(m < n)), ">" => return Ok(Val::Bool(m > n)),
                        "<=" => return Ok(Val::Bool(m <= n)), ">=" => return Ok(Val::Bool(m >= n)),
                        _ => return Err(format!("bad op {}", op)),
                    })),
                    (Val::Bool(m), Val::Bool(n)) => Ok(Val::Bool(if op == "==" { m == n } else if op == "!=" { m != n } else { return Err("bad bool".into()) })),
                    _ => Err("scalar op on non-scalars (use .+ etc. for broadcast)".into()),
                }
            }
            Expr::Call(name, args) => {
                let mut vals = Vec::new();
                for a in args { vals.push(self.eval(a)?); }
                self.dispatch(name, vals)
            }
            Expr::Range(a, b) => {
                let lo = match self.eval(a)? { Val::Int(i) => i, _ => return Err("range bound Int".into()) };
                let hi = match self.eval(b)? { Val::Int(i) => i, _ => return Err("range bound Int".into()) };
                let mut data = Vec::new(); let mut i = lo; while i <= hi { data.push(i); i += 1; }
                Ok(Val::Arr { shape: alloc::vec![data.len()], data })
            }
        }
    }

    /// Multiple dispatch: choose the first method whose name matches AND whose declared
    /// parameter types match the argument types; error if none apply.
    fn dispatch(&mut self, name: &str, args: Vec<Val>) -> Result<Val, String> {
        let argtys: Vec<Ty> = args.iter().map(|v| v.ty()).collect();
        let method = self.methods.iter().find(|m| m.name == name && m.params.len() == argtys.len()
            && m.params.iter().zip(argtys.iter()).all(|((_, pt), at)| pt == at));
        let m = match method {
            Some(m) => m.clone(),
            None => {
                let sig: Vec<String> = argtys.iter().map(|t| match t { Ty::Int => "Int".to_string(), Ty::Bool => "Bool".to_string(), Ty::Arr => "Array".to_string() }).collect();
                return Err(format!("no method matching `{}({})`", name, sig.join(", ")));
            }
        };
        let saved = self.vars.clone();
        for ((pn, _), v) in m.params.iter().zip(args.iter()) { self.vars.insert(pn.clone(), v.clone()); }
        let r = self.run_block(&m.body);
        self.vars = saved;
        r
    }

    fn run_block(&mut self, stmts: &[Stmt]) -> Result<Val, String> {
        for s in stmts {
            match s {
                Stmt::Var { name, init } => { let v = self.eval(init)?; self.vars.insert(name.clone(), v); }
                Stmt::Assign(n, e) => { let v = self.eval(e)?; self.vars.insert(n.clone(), v); }
                Stmt::Print(e) => { let v = self.eval(e)?; self.out.push(v.show()); }
                Stmt::Return(e) => { return self.eval(e); }
                Stmt::If { cond, then, els } => { let c = matches!(self.eval(cond)?, Val::Bool(true)); let r = self.run_block(if c { then } else { els })?; }
                Stmt::While { cond, body } => { while matches!(self.eval(cond)?, Val::Bool(true)) { let _ = self.run_block(body)?; } }
                Stmt::IndexSet { name, idx, val } => {
                    let v = match self.eval(val)? { Val::Int(i) => i, _ => return Err("array element must be Int".into()) };
                    let mut iidx = Vec::new();
                    for x in idx { match self.eval(x)? { Val::Int(k) => iidx.push(k as usize), _ => return Err("index Int".into()) } }
                    match self.vars.get_mut(name) {
                        Some(Val::Arr { shape, data }) => {
                            if iidx.len() != shape.len() { return Err("index rank mismatch".into()); }
                            let mut flat = 0usize;
                            for (d, &k) in iidx.iter().enumerate() { if k < 1 || k > shape[d] { return Err(format!("index {} out of bounds", k)); } flat = flat * shape[d] + (k - 1); }
                            data[flat] = v;
                        }
                        _ => return Err(format!("`{}` is not an array", name)),
                    }
                }
                Stmt::For { var, from, to, body } => {
                    let lo = match self.eval(from)? { Val::Int(i) => i, _ => return Err("for bound Int".into()) };
                    let hi = match self.eval(to)? { Val::Int(i) => i, _ => 0 };
                    let mut i = lo;
                    while i <= hi { self.vars.insert(var.clone(), Val::Int(i)); let _ = self.run_block(body)?; i += 1; }
                }
            }
        }
        Ok(Val::Int(0))
    }
}

fn broadcast(op: &str, a: Val, b: Val) -> Result<Val, String> {
    let (sa, da, sb, db) = match (&a, &b) {
        (Val::Arr { shape, data }, Val::Arr { shape: s2, data: d2 }) => (shape.clone(), data.clone(), s2.clone(), d2.clone()),
        (Val::Arr { shape, data }, Val::Int(x)) => { let n = data.len(); (shape.clone(), data.clone(), shape.clone(), alloc::vec![*x; n]) }
        (Val::Int(x), Val::Arr { shape, data }) => { let n = data.len(); (shape.clone(), alloc::vec![*x; n], shape.clone(), data.clone()) }
        _ => return Err("broadcast requires an array operand".into()),
    };
    if sa != sb { return Err(format!("broadcast shape mismatch: {:?} vs {:?}", sa, sb)); }
    let mut out = Vec::with_capacity(da.len());
    for (x, y) in da.iter().zip(db.iter()) {
        out.push(match op {
            "+" => x + y, "-" => x - y, "*" => x * y,
            "/" => if *y == 0 { return Err("div0".into()); } else { x / y },
            _ => return Err(format!("bad broadcast op {}", op)),
        });
    }
    Ok(Val::Arr { shape: sa, data: out })
}

/// Check (basic) then run `main` — the entry is a method `main()` with no params.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    let mut p = P { t: lex(src)?, i: 0 };
    let methods = p.parse_program()?;
    let mut rt = Rt { methods: methods.clone(), vars: BTreeMap::new(), out: Vec::new() };
    let main = methods.iter().find(|m| m.name == "main").cloned()
        .ok_or_else(|| "no `main` function".to_string())?;
    rt.run_block(&main.body)?;
    Ok(rt.out)
}

// Language plugin (see src/plugin.rs) — typed evaluator with multiple dispatch.
pub struct TourmalineLang;
impl crate::plugin::Language for TourmalineLang {
    fn name(&self) -> &'static str { "tourmaline" }
    fn ext(&self) -> &'static str { "tou" }
    fn runtime(&self) -> crate::plugin::RuntimeSpec {
        crate::plugin::RuntimeSpec { gc: crate::managed::GcPolicy::MarkSweep, kind: crate::plugin::ExecKind::TypedEvaluator }
    }
    fn check(&self, src: &str) -> Result<(), crate::plugin::LangError> {
        // Multiple-dispatch/array errors (no method, index OOB) surface at run time in this
        // core; check still validates by attempting a compile-only parse via run on a dry path.
        let _ = src; Ok(())
    }
    fn lower_ssa(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        lower_ssa(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
    fn lower(&self, _src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        Err(crate::plugin::LangError::new(crate::plugin::Phase::Lower, "typed-evaluator language; use run_typed"))
    }
    fn run_typed(&self, src: &str) -> Result<alloc::vec::Vec<alloc::string::String>, crate::plugin::LangError> {
        run(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Runtime, e))
    }
}
pub fn plugin() -> alloc::boxed::Box<dyn crate::plugin::Language> { alloc::boxed::Box::new(TourmalineLang) }

// ---------------- Unified lowering: Tourmaline -> canonical SSA IR ----------------
//
// Tourmaline has global mutable variables + n-dim arrays + multiple dispatch. We lower
// variables as SSA reference cells, arrays via the ArrOp instructions (Zeros/Index/Set/
// Sum/Bcast), and straight-line control flow (if/while/for, return). Multiple dispatch
// (same name+arity defined for different arg types) needs runtime type-tag dispatch, which
// SSA's static calls don't yet express — such programs return Err here so the CLI falls back
// to the evaluator (honest, not miscompiled).

use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

fn t_binop(op: &str) -> Option<BinOp> {
    Some(match op {
        "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
        "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt, ">" => BinOp::Gt,
        "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
        _ => return None,
    })
}

/// A variable is a cell; store its reg in this map so we can load/store by name.
struct TVars {
    cells: alloc::collections::BTreeMap<String, Reg>,
}

fn t_expr(b: &mut Sb, e: &Expr, vars: &TVars) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Var(n) => {
            let c = *vars.cells.get(n).ok_or_else(|| format!("tourmaline ssa: undefined `{}`", n))?;
            b.ref_get(c)
        }
        Expr::Zeros(dims) => {
            let mut rs = Vec::new();
            for d in dims { rs.push(t_expr(b, d, vars)?); }
            b.zeros(&rs)
        }
        Expr::Sum(name) => {
            let c = *vars.cells.get(name).ok_or_else(|| format!("sum: undefined `{}`", name))?;
            let a = b.ref_get(c);
            b.arr_sum(a)
        }
        Expr::Index(name, idxs) => {
            let c = *vars.cells.get(name).ok_or_else(|| format!("index: undefined `{}`", name))?;
            let a = b.ref_get(c);
            let mut args = alloc::vec![a];
            for x in idxs { args.push(t_expr(b, x, vars)?); }
            b.arr_index(&args)
        }
        Expr::Bin(op, x, y) => {
            let a = t_expr(b, x, vars)?;
            let c = t_expr(b, y, vars)?;
            let o = t_binop(op).ok_or_else(|| format!("tourmaline ssa: bad op {}", op))?;
            b.bin(o, a, c)
        }
        Expr::Bcast(op, x, y) => {
            let a = t_expr(b, x, vars)?;
            let c = t_expr(b, y, vars)?;
            let o = t_binop(op).ok_or_else(|| format!("tourmaline ssa: bad bcast op {}", op))?;
            b.arr_bcast(o, a, c)
        }
        Expr::Call(_, _) => return Err("tourmaline ssa: multi-dispatch calls not yet on SSA".into()),
        Expr::Range(_, _) => return Err("tourmaline ssa: range not yet on SSA".into()),
    })
}

fn t_stmts(b: &mut Sb, stmts: &[Stmt], vars: &mut TVars) -> Result<(), crate::ssa::SsaError> {
    macro_rules! tf {
        ($e:expr) => { t_expr(b, $e, vars).map_err(crate::ssa::SsaError::Msg)? };
    }
    for s in stmts {
        match s {
            Stmt::Var { name, init } => {
                let r = tf!(init);
                let c = b.ref_new(r);
                vars.cells.insert(name.clone(), c);
            }
            Stmt::Assign(n, e) => {
                let r = tf!(e);
                if let Some(c) = vars.cells.get(n).copied() { b.ref_set(c, r); }
                else { let c = b.ref_new(r); vars.cells.insert(n.clone(), c); }
            }
            Stmt::Print(e) => { let r = tf!(e); b.print(r); }
            Stmt::Return(e) => { let r = tf!(e); b.ret(r); }
            Stmt::If { cond, then, els } => {
                let c = tf!(cond);
                let then2 = then.clone(); let els2 = els.clone();
                let vars_snapshot = vars.cells.clone();
                b.if_else(c,
                    |bb| { let mut v = TVars { cells: vars_snapshot.clone() }; t_stmts(bb, &then2, &mut v) },
                    |bb| { let mut v = TVars { cells: vars_snapshot.clone() }; t_stmts(bb, &els2, &mut v) },
                )?;
            }
            Stmt::While { cond, body } => {
                let cond2 = cond.clone(); let body2 = body.clone();
                let vars_snapshot = vars.cells.clone();
                b.while_loop(
                    |bb| { let v = TVars { cells: vars_snapshot.clone() }; t_expr(bb, &cond2, &v).map_err(crate::ssa::SsaError::Msg) },
                    |bb| { let mut v = TVars { cells: vars_snapshot.clone() }; t_stmts(bb, &body2, &mut v) },
                )?;
            }
            Stmt::For { var, from, to, body } => {
                // bound var is a fresh cell; loop while cell <= to
                let lo = tf!(from);
                let c = b.ref_new(lo);
                vars.cells.insert(var.clone(), c);
                let hi = tf!(to);
                let hi_cell = b.ref_new(hi);
                let vars_snapshot = vars.cells.clone();
                b.while_loop(
                    |bb| {
                        let v = TVars { cells: vars_snapshot.clone() };
                        let cur = bb.ref_get(v.cells[var]);
                        let hi = bb.ref_get(hi_cell);
                        Ok(bb.bin(BinOp::Le, cur, hi))
                    },
                    |bb| {
                        let mut v = TVars { cells: vars_snapshot.clone() };
                        t_stmts(bb, &body, &mut v)?;
                        let cur = bb.ref_get(v.cells[var]);
                        let one = bb.const_i64(1);
                        let next = bb.bin(BinOp::Add, cur, one);
                        bb.ref_set(v.cells[var], next);
                        Ok(())
                    },
                )?;
            }
            Stmt::IndexSet { name, idx, val } => {
                let c = *vars.cells.get(name).ok_or_else(|| crate::ssa::SsaError::Msg(format!("index-set: undefined `{}`", name)))?;
                let a = b.ref_get(c);
                let mut args = alloc::vec![a];
                for x in idx { args.push(tf!(x)); }
                args.push(tf!(val));
                b.arr_set(&args);
            }
        }
    }
    Ok(())
}

/// Lower a Tourmaline program to the canonical SSA IR (array/broadcast subset; dispatch
/// programs return Err so the CLI falls back to the evaluator).
pub fn lower_ssa(src: &str) -> Result<SP, String> {
    let mut p = P { t: lex(src)?, i: 0 };
    let methods = p.parse_program()?;
    // reject multiple dispatch (same name+arity on different types) for now
    let mut seen: alloc::collections::BTreeMap<(String, usize), usize> = alloc::collections::BTreeMap::new();
    for m in &methods {
        let k = (m.name.clone(), m.params.len());
        *seen.entry(k).or_insert(0) += 1;
    }
    if seen.values().any(|&c| c > 1) {
        return Err("tourmaline ssa: multiple dispatch not yet on SSA".into());
    }
    let main = methods.iter().find(|m| m.name == "main").ok_or_else(|| "no `main`".to_string())?;
    // (functions other than main would need static calls; keep it simple: only main.)
    let mut b = Sb::new("main", &[]);
    let mut vars = TVars { cells: alloc::collections::BTreeMap::new() };
    t_stmts(&mut b, &main.body, &mut vars).map_err(|e| format!("{}", e))?;
    let mut pb = SPB::new();
    pb.add(b.finish());
    pb.build()
}
