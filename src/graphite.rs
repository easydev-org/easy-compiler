//! Graphite (`.gra`) — the family's **ownership/borrow** language (Rust/Nim lineage).
//!
//! Unlike the surface dialects, Graphite has a real **ownership checker** that rejects
//! the classic memory-safety errors before execution:
//!   * use after move (`let b = a; print(a)`),
//!   * double move (`let b = a; let c = a`),
//!   * use after `drop`,
//!   * moving or dropping a value while it is borrowed,
//!   * conflicting borrows (a mutable borrow overlapping any other borrow; a shared
//!     borrow overlapping a mutable one).
//!
//! `str` is the owned (move-semantics) type; `i64`/`bool` are `Copy` (never moved). Borrows
//! (`&x`, `&mut x`) end at the enclosing block's `}`. The evaluator mirrors the checker so
//! accepted programs run with the expected values.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub enum Ty { Int, Bool, Str, List(Box<Ty>), Map(Box<Ty>, Box<Ty>), Ref(Box<Ty>), RefMut(Box<Ty>) }
impl Ty {
    fn show(&self) -> String {
        match self {
            Ty::Int => "i64".into(), Ty::Bool => "bool".into(), Ty::Str => "str".into(),
            Ty::List(t) => format!("[{}]", t.show()),
            Ty::Map(k, v) => format!("{{{}: {}}}", k.show(), v.show()),
            Ty::Ref(t) => format!("&{}", t.show()), Ty::RefMut(t) => format!("&mut {}", t.show()),
        }
    }
    /// Copy types (moved-by-copy) vs move types.
    fn is_copy(&self) -> bool { matches!(self, Ty::Int | Ty::Bool | Ty::Ref(_) | Ty::RefMut(_)) }
    fn is_owned(&self) -> bool { matches!(self, Ty::Str | Ty::List(_) | Ty::Map(..)) }
}

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Str(String), Bool(bool),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Call(String, Vec<Expr>),
    /// `recv.method(args)` — string/collection methods (shared SSA builtins).
    Method(Box<Expr>, String, Vec<Expr>),
    /// `[a, b, c]` list literal.
    ListLit(Vec<Expr>),
    /// `{k: v, ...}` map literal.
    MapLit(Vec<(Expr, Expr)>),
    /// `coll[i]` index.
    Index(Box<Expr>, Box<Expr>),
    /// `|x| expr` or `|a, b| expr` — an inline lambda (used by map/filter/fold).
    Lambda(Vec<String>, Box<Expr>),
    /// A lambda lifted to a top-level function (during closure lifting); holds its function index.
    Closure(u16),
    /// `await expr` — run an async call's task to completion and yield its result.
    Await(Box<Expr>),
    Borrow(String),     // &x
    BorrowMut(String),  // &mut x
    Deref(Box<Expr>),   // *r
}

#[derive(Clone, Debug)]
enum Stmt {
    Let { name: String, mutable: bool, ty: Ty, init: Expr },
    Assign(String, Expr),
    Drop(String),
    Return(Expr),
    Print(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    Block(Vec<Stmt>),
    /// A bare expression statement, e.g. `xs.push(3);`.
    Expr(Expr),
    /// `yield e;` — suspend the enclosing generator, producing `e`.
    Yield(Expr),
}


fn stmt_has_yield(s: &Stmt) -> bool {
    match s {
        Stmt::Yield(_) => true,
        Stmt::If { then, els, .. } => then.iter().any(stmt_has_yield) || els.iter().any(stmt_has_yield),
        Stmt::While { body, .. } => body.iter().any(stmt_has_yield),
        Stmt::Block(b) => b.iter().any(stmt_has_yield),
        _ => false,
    }
}

#[derive(Clone, Debug)]
struct Func { name: String, params: Vec<(String, Ty)>, ret: Ty, body: Vec<Stmt>, is_gen: bool, is_async: bool }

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
            let kw = matches!(w.as_str(), "fn"|"let"|"mut"|"return"|"if"|"else"|"while"|"true"|"false"|"drop"|"print"|"yield"|"async"|"await");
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
    fn eat(&mut self, s: &str) -> Result<(), String> { match self.bump() { Some(T::Sym(x)) if x == s => Ok(()), o => Err(format!("expected `{}`, got {:?}", s, o)) } }
    fn at(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Sym(x)) if x == s) }
    fn atkw(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Kw(x)) if x == s) }

    fn parse_type(&mut self) -> Result<Ty, String> {
        if self.at("&") {
            self.bump();
            let m = if matches!(self.peek(), Some(T::Kw(k)) if k == "mut") { self.bump(); true } else { false };
            let inner = self.parse_type()?;
            return Ok(if m { Ty::RefMut(Box::new(inner)) } else { Ty::Ref(Box::new(inner)) });
        }
        if self.at("[") {
            self.bump();
            let inner = self.parse_type()?;
            self.eat("]")?;
            return Ok(Ty::List(Box::new(inner)));
        }
        if self.at("{") {
            self.bump();
            let k = self.parse_type()?; self.eat(":")?; let v = self.parse_type()?;
            self.eat("}")?;
            return Ok(Ty::Map(Box::new(k), Box::new(v)));
        }
        match self.bump() {
            Some(T::Id(n)) if n == "i64" => Ok(Ty::Int),
            Some(T::Id(n)) if n == "bool" => Ok(Ty::Bool),
            Some(T::Id(n)) if n == "str" => Ok(Ty::Str),
            o => Err(format!("expected type, got {:?}", o)),
        }
    }

    fn parse_program(&mut self) -> Result<Vec<Func>, String> {
        let mut funcs = Vec::new();
        while self.peek().is_some() {
            match self.bump() {
                Some(T::Kw(k)) if k == "async" => {
                    // `async fn name(...) { .. }` (the `async` token is already consumed here)
                    if !matches!(self.bump(), Some(T::Kw(x)) if x == "fn") { return Err("expected `fn` after `async`".into()); }
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fn name, got {:?}", o)) };
                    self.eat("(")?;
                    let mut params = Vec::new();
                    while !self.at(")") {
                        let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                        self.eat(":")?; let pt = self.parse_type()?; params.push((pn, pt));
                        if self.at(",") { self.bump(); }
                    }
                    self.eat(")")?;
                    let ret = if self.at("->") { self.bump(); self.parse_type()? } else { Ty::Int };
                    self.eat("{")?;
                    let body = self.parse_block()?;
                    let is_gen = body.iter().any(stmt_has_yield);
                    funcs.push(Func { name, params, ret, body, is_gen, is_async: true });
                }
                Some(T::Kw(k)) if k == "fn" => {
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fn name, got {:?}", o)) };
                    self.eat("(")?;
                    let mut params = Vec::new();
                    while !self.at(")") {
                        let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                        self.eat(":")?;
                        let pt = self.parse_type()?;
                        params.push((pn, pt));
                        if self.at(",") { self.bump(); }
                    }
                    self.eat(")")?;
                    let ret = if self.at("->") { self.bump(); self.parse_type()? } else { Ty::Int };
                    self.eat("{")?;
                    let body = self.parse_block()?;
                    let is_gen = body.iter().any(stmt_has_yield);
                    funcs.push(Func { name, params, ret, body, is_gen, is_async: false });
                }
                o => return Err(format!("unexpected at top level: {:?}", o)),
            }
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
            Some(T::Kw(k)) if k == "let" => {
                self.bump();
                let mutable = if matches!(self.peek(), Some(T::Kw(m)) if m == "mut") { self.bump(); true } else { false };
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("let name, got {:?}", o)) };
                self.eat(":")?;
                let ty = self.parse_type()?;
                self.eat("=")?;
                let init = self.parse_expr()?;
                self.eat(";")?;
                Ok(Some(Stmt::Let { name, mutable, ty, init }))
            }
            Some(T::Kw(k)) if k == "drop" => {
                self.bump(); self.eat("(")?;
                let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("drop arg, got {:?}", o)) };
                self.eat(")")?; self.eat(";")?;
                Ok(Some(Stmt::Drop(n)))
            }
            Some(T::Kw(k)) if k == "return" => {
                self.bump(); let e = self.parse_expr()?; self.eat(";")?; Ok(Some(Stmt::Return(e)))
            }
            Some(T::Kw(k)) if k == "yield" => {
                self.bump(); let e = self.parse_expr()?; self.eat(";")?; Ok(Some(Stmt::Yield(e)))
            }
            Some(T::Kw(k)) if k == "print" => {
                self.bump(); self.eat("(")?; let e = self.parse_expr()?; self.eat(")")?; self.eat(";")?;
                Ok(Some(Stmt::Print(e)))
            }
            Some(T::Kw(k)) if k == "if" => {
                self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let then = self.parse_block()?;
                let els = if self.atkw("else") { self.bump(); self.eat("{")?; self.parse_block()? } else { Vec::new() };
                Ok(Some(Stmt::If { cond, then, els }))
            }
            Some(T::Kw(k)) if k == "while" => {
                self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let body = self.parse_block()?;
                Ok(Some(Stmt::While { cond, body }))
            }
            Some(T::Sym(s)) if s == "{" => {
                self.bump(); let b = self.parse_block()?; Ok(Some(Stmt::Block(b)))
            }
            Some(T::Id(n)) => {
                // `name = expr;` assignment vs a bare expression statement (`xs.push(3);`).
                let is_assign = matches!(self.t.get(self.i + 1), Some(T::Sym(s)) if s == "=");
                if is_assign {
                    self.bump(); self.bump();
                    let e = self.parse_expr()?; self.eat(";")?;
                    Ok(Some(Stmt::Assign(n, e)))
                } else {
                    let e = self.parse_expr()?; self.eat(";")?;
                    Ok(Some(Stmt::Expr(e)))
                }
            }
            Some(_) => { self.bump(); Ok(None) }
            None => Ok(None),
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> { self.parse_or() }
    fn parse_or(&mut self) -> Result<Expr, String> { let mut l = self.parse_and()?; while self.at("||") { self.bump(); let r = self.parse_and()?; l = Expr::Bin("||".into(), Box::new(l), Box::new(r)); } Ok(l) }
    fn parse_and(&mut self) -> Result<Expr, String> { let mut l = self.parse_cmp()?; while self.at("&&") { self.bump(); let r = self.parse_cmp()?; l = Expr::Bin("&&".into(), Box::new(l), Box::new(r)); } Ok(l) }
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
        let mut l = self.parse_unary()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "*"|"/"|"%") => s.clone(), _ => break }; self.bump(); let r = self.parse_unary()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_unary(&mut self) -> Result<Expr, String> {
        if self.at("-") { self.bump(); return Ok(Expr::Neg(Box::new(self.parse_unary()?))); }
        if self.at("&") {
            self.bump();
            let m = if matches!(self.peek(), Some(T::Kw(k)) if k == "mut") { self.bump(); true } else { false };
            let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("borrow target, got {:?}", o)) };
            return Ok(if m { Expr::BorrowMut(n) } else { Expr::Borrow(n) });
        }
        if self.at("*") { self.bump(); return Ok(Expr::Deref(Box::new(self.parse_postfix()?))); }
        if matches!(self.peek(), Some(T::Kw(k)) if k == "await") { self.bump(); return Ok(Expr::Await(Box::new(self.parse_postfix()?))); }
        self.parse_postfix()
    }
    /// A primary atom followed by postfix `.method(args)` calls.
    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_primary()?;
        loop {
            if self.at(".") {
                self.bump();
                let m = match self.bump() { Some(T::Id(m)) => m, o => return Err(format!("method name, got {:?}", o)) };
                self.eat("(")?;
                let mut args = Vec::new();
                while !self.at(")") { args.push(self.parse_expr()?); if self.at(",") { self.bump(); } }
                self.eat(")")?;
                e = Expr::Method(Box::new(e), m, args);
            } else if self.at("[") {
                self.bump();
                let idx = self.parse_expr()?;
                self.eat("]")?;
                e = Expr::Index(Box::new(e), Box::new(idx));
            } else { break; }
        }
        Ok(e)
    }
    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Str(s)) => Ok(Expr::Str(s)),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Id(n)) => {
                if self.at("(") {
                    self.bump(); let mut args = Vec::new();
                    while !self.at(")") { args.push(self.parse_expr()?); if self.at(",") { self.bump(); } }
                    self.eat(")")?; Ok(Expr::Call(n, args))
                } else { Ok(Expr::Var(n)) }
            }
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr()?; self.eat(")")?; Ok(e) }
            Some(T::Sym(s)) if s == "[" => {
                let mut items = Vec::new();
                while !self.at("]") { items.push(self.parse_expr()?); if self.at(",") { self.bump(); } }
                self.eat("]")?;
                Ok(Expr::ListLit(items))
            }
            Some(T::Sym(s)) if s == "|" => {
                // `|params| expr`
                let mut params = Vec::new();
                while !self.at("|") {
                    match self.bump() { Some(T::Id(n)) => params.push(n), o => return Err(format!("lambda param, got {:?}", o)) }
                    // optional type annotation `x: T`
                    if self.at(":") { self.bump(); let _ = self.parse_type()?; }
                    if self.at(",") { self.bump(); }
                }
                self.eat("|")?;
                let body = self.parse_expr()?;
                Ok(Expr::Lambda(params, Box::new(body)))
            }
            Some(T::Sym(s)) if s == "{" => {
                let mut items = Vec::new();
                while !self.at("}") {
                    let k = self.parse_expr()?; self.eat(":")?; let v = self.parse_expr()?;
                    items.push((k, v));
                    if self.at(",") { self.bump(); }
                }
                self.eat("}")?;
                Ok(Expr::MapLit(items))
            }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Ownership / borrow checker ----------------

#[derive(Clone, Copy, PartialEq)]
enum St { Owned, Moved, Dropped }
#[derive(Clone, Copy, PartialEq)]
enum Borrow { None, Shared(u32), Mut }

#[derive(Clone)]
struct VarInfo { ty: Ty, mutable: bool, st: St, borrow: Borrow }

#[derive(Clone, Debug)]
pub struct OwErr(pub String);
impl core::fmt::Display for OwErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "ownership error: {}", self.0) } }

struct Ck {
    vars: BTreeMap<String, VarInfo>,
    sigs: BTreeMap<String, (Vec<Ty>, Ty)>,
    cur_ret: Ty,
    err: Option<String>,
}
impl Ck {
    fn fail(&mut self, m: String) { if self.err.is_none() { self.err = Some(m); } }

    fn lookup(&mut self, n: &str) -> Option<VarInfo> {
        match self.vars.get(n).cloned() { Some(v) => Some(v), None => { self.fail(format!("unknown variable `{}`", n)); None } }
    }

    /// Use a variable as a *value operand*. Reading a moved/dropped value is an error.
    /// Reading an owned value that is borrowed is fine (shared), but reading mutably-borrowed
    /// owned value is a conflict only for mutation; plain reads are allowed for shared.
    fn use_read(&mut self, n: &str) -> Ty {
        match self.lookup(n) {
            Some(v) => {
                match v.st {
                    St::Moved => self.fail(format!("use of moved value `{}`", n)),
                    St::Dropped => self.fail(format!("use of dropped value `{}`", n)),
                    St::Owned => {}
                }
                v.ty
            }
            None => Ty::Int,
        }
    }

    /// Move a variable out (by-value use of an owned type). Forbidden if borrowed; owned
    /// non-Copy type becomes Moved.
    fn move_out(&mut self, n: &str) {
        if let Some(v) = self.vars.get(n).cloned() {
            match v.borrow {
                Borrow::Shared(_) | Borrow::Mut => { self.fail(format!("cannot move `{}` while it is borrowed", n)); }
                Borrow::None => {}
            }
            match v.st {
                St::Moved => self.fail(format!("use of moved value `{}`", n)),
                St::Dropped => self.fail(format!("use of dropped value `{}`", n)),
                St::Owned => {}
            }
            if v.ty.is_owned() {
                if let Some(x) = self.vars.get_mut(n) { x.st = St::Moved; }
            }
        }
    }

    fn check_expr(&mut self, e: &Expr) -> Ty {
        match e {
            Expr::Method(r, m, args) => {
                let recv_ty = self.check_expr(r);
                // map/filter/fold take a lambda: bind its params while checking the body.
                let lam_ix = if matches!(m.as_str(), "map" | "filter" | "fold" | "forEach" | "any" | "all") {
                    args.iter().position(|a| matches!(a, Expr::Lambda(..)))
                } else { None };
                if let Some(li) = lam_ix {
                    let elem_ty = match &recv_ty { Ty::List(e) => (**e).clone(), _ => Ty::Int };
                    if let Expr::Lambda(params, body) = &args[li] {
                        let saved: Vec<(String, Option<VarInfo>)> = params.iter().map(|p| (p.clone(), self.vars.get(p).cloned())).collect();
                        for p in params { self.vars.insert(p.clone(), VarInfo { ty: elem_ty.clone(), mutable: false, st: St::Owned, borrow: Borrow::None }); }
                        let _ = self.check_expr(body);
                        for (p, old) in saved { match old { Some(v) => { self.vars.insert(p, v); }, None => { self.vars.remove(&p); } } }
                    }
                    for (i, a) in args.iter().enumerate() { if i != li { let _ = self.check_expr(a); } }
                    return match m.as_str() {
                        "map" | "filter" => Ty::List(Box::new(elem_ty)),
                        "any" | "all" => Ty::Bool,
                        _ => elem_ty,
                    };
                }
                for a in args { let _ = self.check_expr(a); }
                // string methods: upper/lower/trim/replace return str; len/find/get return i64.
                // collection: len/get/push/set are int-returning/void.
                match m.as_str() {
                    // int-returning: length, search, numeric aggregates
                    "len" | "find" | "get" | "push" | "set" | "sum" | "first" | "last"
                    | "min" | "max" | "indexOf" | "index_of" | "count" | "insert" | "put" => Ty::Int,
                    // bool-returning: membership / predicates
                    "contains" | "any" | "all" | "isEmpty" | "is_empty" => Ty::Bool,
                    // list-returning: transforms
                    "reverse" | "reversed" | "sorted" | "enumerate" | "keys" | "values" | "distinct" | "take" | "drop" | "skip" | "zip" => Ty::List(Box::new(Ty::Int)),
                    "isEmpty" => Ty::Bool,
                    // str-returning: case/trim/replace/join
                    _ => Ty::Str,
                }
            }
            Expr::Await(inner) => {
                let _ = self.check_expr(inner);
                // `await f(args)` yields f's declared return type; default Int.
                if let Expr::Call(name, _) = &**inner { if let Some((_, ret)) = self.sigs.get(name).cloned() { return ret; } }
                Ty::Int
            }
            Expr::Lambda(params, body) => {
                // Bind lambda params as i64 while checking the body (capture-free closures).
                let saved: alloc::vec::Vec<(String, Option<VarInfo>)> = params.iter().map(|p| (p.clone(), self.vars.get(p).cloned())).collect();
                for p in params { self.vars.insert(p.clone(), VarInfo { ty: Ty::Int, mutable: false, st: St::Owned, borrow: Borrow::None }); }
                let _ = self.check_expr(body);
                for (p, old) in saved { match old { Some(v) => { self.vars.insert(p, v); }, None => { self.vars.remove(&p); } } }
                Ty::Int
            }
            Expr::Closure(_) => Ty::Int, // a function handle
            Expr::MapLit(items) => {
                let (mut kt, mut vt) = (Ty::Int, Ty::Int);
                for (k, v) in items { kt = self.check_expr(k); vt = self.check_expr(v); }
                Ty::Map(Box::new(kt), Box::new(vt))
            }
            Expr::ListLit(items) => {
                let elem = if let Some(f) = items.first() { self.check_expr(f) } else { Ty::Int };
                for it in items.iter().skip(1) {
                    let t = self.check_expr(it);
                    if t != elem && !(elem.is_owned() && t.is_owned()) { self.fail(format!("list elements must share a type: `{}` vs `{}`", elem.show(), t.show())); }
                }
                Ty::List(Box::new(elem))
            }
            Expr::Index(coll, idx) => {
                let ct = self.check_expr(coll);
                let it = self.check_expr(idx);
                match ct {
                    Ty::List(e) => { if it != Ty::Int { self.fail(format!("list index must be i64, got `{}`", it.show())); } *e }
                    Ty::Map(k, v) => { if it != *k && !(k.is_owned() && it.is_owned()) { self.fail(format!("map key `{}` vs `{}`", it.show(), k.show())); } *v }
                    other => { self.fail(format!("index on non-list/map `{}`", other.show())); Ty::Int }
                }
            }
            Expr::Int(_) => Ty::Int,
            Expr::Str(_) => Ty::Str,
            Expr::Bool(_) => Ty::Bool,
            Expr::Var(n) => self.use_read(n),
            Expr::Neg(x) => { let t = self.check_expr(x); if t != Ty::Int { self.fail("neg on non-int".into()); } Ty::Int }
            Expr::Bin(op, a, b) => {
                let ta = self.check_expr(a); let tb = self.check_expr(b);
                match op.as_str() {
                    "+"|"-"|"*"|"/"|"%" => {
                        if op == "+" && ta == Ty::Str && tb == Ty::Str { return Ty::Str; }
                        if ta != Ty::Int || tb != Ty::Int { self.fail(format!("`{}` needs i64 operands, got `{}` and `{}`", op, ta.show(), tb.show())); }
                        Ty::Int
                    }
                    "=="|"!="|"<"|">"|"<="|">=" => { if ta != tb { self.fail(format!("cannot compare `{}` with `{}`", ta.show(), tb.show())); } Ty::Bool }
                    "&&"|"||" => { if ta != Ty::Bool || tb != Ty::Bool { self.fail("bool operands needed".into()); } Ty::Bool }
                    _ => Ty::Int,
                }
            }
            Expr::Call(name, args) => {
                // Cross-domain messaging on the shared EarthVM runtime.
                if name == "send" || name == "recv" {
                    for a in args { let _ = self.check_expr(a); }
                    return Ty::Int;
                }
                // Calling a closure-valued local variable f(args): treat as int-returning.
                if self.vars.contains_key(name) && !self.sigs.contains_key(name) {
                    for a in args { let _ = self.check_expr(a); }
                    return Ty::Int;
                }
                let (ps, ret) = match self.sigs.get(name).cloned() {
                    Some(x) => x,
                    None => { for a in args { let _ = self.check_expr(a); } return Ty::Int; }
                };
                if ps.len() != args.len() { self.fail(format!("`{}` expects {} args, got {}", name, ps.len(), args.len())); }
                for (i, a) in args.iter().enumerate() {
                    // passing an owned value by value MOVES it
                    if let Expr::Var(v) = a {
                        if let Some(pt) = ps.get(i) { if pt.is_owned() { self.move_out(v); } }
                    }
                    let at = self.check_expr(a);
                    if let Some(pt) = ps.get(i) { if at != *pt && !(pt.is_owned() && at.is_owned()) { self.fail(format!("arg {} of `{}`: expected `{}`, got `{}`", i + 1, name, pt.show(), at.show())); } }
                }
                ret
            }
            Expr::Borrow(n) => {
                if let Some(v) = self.vars.get(n).cloned() {
                    match v.st { St::Moved => self.fail(format!("cannot borrow moved value `{}`", n)), St::Dropped => self.fail(format!("cannot borrow dropped value `{}`", n)), St::Owned => {} }
                    match v.borrow {
                        Borrow::Mut => self.fail(format!("cannot shared-borrow `{}`: it is mutably borrowed", n)),
                        _ => { let cnt = match v.borrow { Borrow::Shared(c) => c + 1, _ => 1 }; if let Some(x) = self.vars.get_mut(n) { x.borrow = Borrow::Shared(cnt); } }
                    }
                    Ty::Ref(Box::new(v.ty))
                } else { self.fail(format!("unknown variable `{}`", n)); Ty::Int }
            }
            Expr::BorrowMut(n) => {
                if let Some(v) = self.vars.get(n).cloned() {
                    if !v.mutable { self.fail(format!("cannot mutably borrow immutable `{}`", n)); }
                    match v.st { St::Moved => self.fail(format!("cannot borrow moved value `{}`", n)), St::Dropped => self.fail(format!("cannot borrow dropped value `{}`", n)), St::Owned => {} }
                    match v.borrow {
                        Borrow::None => {}
                        Borrow::Shared(_) => self.fail(format!("cannot mutably borrow `{}`: it is already borrowed", n)),
                        Borrow::Mut => self.fail(format!("cannot mutably borrow `{}`: already mutably borrowed", n)),
                    }
                    if let Some(x) = self.vars.get_mut(n) { x.borrow = Borrow::Mut; }
                    Ty::RefMut(Box::new(v.ty))
                } else { self.fail(format!("unknown variable `{}`", n)); Ty::Int }
            }
            Expr::Deref(r) => { let t = self.check_expr(r); match t { Ty::Ref(i) | Ty::RefMut(i) => *i, other => { self.fail(format!("cannot deref non-reference `{}`", other.show())); Ty::Int } } }
        }
    }

    fn check_stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts { self.check_stmt(s); if self.err.is_some() { return; } }
    }

    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Let { name, mutable, ty, init } => {
                let it = self.check_expr(init);
                // move semantics: `let b: str = a` moves a
                if let Expr::Var(src) = init { if it.is_owned() { self.move_out(src); } }
                if it != *ty && !(ty.is_owned() && it.is_owned()) {
                    self.fail(format!("cannot init `{}` of type `{}` with `{}`", name, ty.show(), it.show()));
                }
                self.vars.insert(name.clone(), VarInfo { ty: ty.clone(), mutable: *mutable, st: St::Owned, borrow: Borrow::None });
            }
            Stmt::Assign(name, e) => {
                let t = self.check_expr(e);
                if let Expr::Var(src) = e { if t.is_owned() { self.move_out(src); } }
                match self.vars.get(name).cloned() {
                    Some(v) => {
                        if !v.mutable { self.fail(format!("cannot assign to immutable `{}`", name)); }
                        match v.borrow { Borrow::Shared(_) | Borrow::Mut => self.fail(format!("cannot assign to `{}` while borrowed", name)), Borrow::None => {} }
                        if t != v.ty && !(v.ty.is_owned() && t.is_owned()) { self.fail(format!("cannot assign `{}` to `{}`", t.show(), name)); }
                        if let Some(x) = self.vars.get_mut(name) { x.st = St::Owned; }
                    }
                    None => self.fail(format!("assignment to unknown `{}`", name)),
                }
            }
            Stmt::Drop(name) => {
                if let Some(v) = self.vars.get(name).cloned() {
                    match v.borrow { Borrow::None => {}, _ => self.fail(format!("cannot drop `{}` while borrowed", name)) }
                    match v.st { St::Moved => self.fail(format!("cannot drop moved value `{}`", name)), St::Dropped => self.fail(format!("double drop of `{}`", name)), St::Owned => {} }
                    if let Some(x) = self.vars.get_mut(name) { x.st = St::Dropped; }
                } else { self.fail(format!("drop of unknown `{}`", name)); }
            }
            Stmt::Return(e) => { let t = self.check_expr(e); if let Expr::Var(v) = e { if t.is_owned() { self.move_out(v); } } if t != self.cur_ret && !(self.cur_ret.is_owned() && t.is_owned()) { self.fail(format!("return `{}` != declared `{}`", t.show(), self.cur_ret.show())); } }
            Stmt::Print(e) => { self.check_expr(e); }
            Stmt::If { cond, then, els } => {
                let ct = self.check_expr(cond); if ct != Ty::Bool { self.fail("if cond must be bool".into()); }
                let save = self.vars.clone();
                self.check_stmts(then);
                let after_then = self.vars.clone();
                self.vars = save.clone();
                self.check_stmts(els);
                // conservatively: after the if, a var is Moved if moved on either branch
                let after_else = self.vars.clone();
                self.vars = save;
                for (n, v) in self.vars.clone() {
                    let mt = matches!(after_then.get(&n).map(|x| x.st), Some(St::Moved));
                    let me = matches!(after_else.get(&n).map(|x| x.st), Some(St::Moved));
                    if mt || me { if let Some(x) = self.vars.get_mut(&n) { x.st = St::Moved; } let _ = v; }
                }
            }
            Stmt::While { cond, body } => {
                let ct = self.check_expr(cond); if ct != Ty::Bool { self.fail("while cond must be bool".into()); }
                let save = self.vars.clone();
                self.check_stmts(body);
                // a var moved in the loop might be moved on next iteration
                let after = self.vars.clone();
                self.vars = save;
                for (n, _) in self.vars.clone() { if matches!(after.get(&n).map(|x| x.st), Some(St::Moved)) { if let Some(x) = self.vars.get_mut(&n) { x.st = St::Moved; } } }
            }
            Stmt::Expr(e) => { let _ = self.check_expr(e); }
            Stmt::Yield(e) => { let _ = self.check_expr(e); }
            Stmt::Block(body) => {
                let save = self.vars.clone();
                self.check_stmts(body);
                // borrows and let-bindings inside the block end at its close
                let inner = self.vars.clone();
                self.vars = save;
                // but moves of *outer* vars persist
                for (n, v) in self.vars.clone() {
                    if matches!(inner.get(&n).map(|x| x.st), Some(St::Moved)) { if let Some(x) = self.vars.get_mut(&n) { x.st = St::Moved; } }
                    let _ = v;
                }
            }
        }
    }
}

/// Type-check + ownership-check a Graphite program.
pub fn check(src: &str) -> Result<(), OwErr> {
    let mut p = P { t: lex(src).map_err(OwErr)?, i: 0 };
    let funcs = p.parse_program().map_err(OwErr)?;
    let mut sigs = BTreeMap::new();
    for f in &funcs {
        let ret = if f.is_gen { Ty::List(Box::new(Ty::Int)) } else { f.ret.clone() };
        sigs.insert(f.name.clone(), (f.params.iter().map(|(_, t)| t.clone()).collect(), ret));
    }
    for f in &funcs {
        let mut ck = Ck { vars: BTreeMap::new(), sigs: sigs.clone(), cur_ret: f.ret.clone(), err: None };
        for (n, t) in &f.params { ck.vars.insert(n.clone(), VarInfo { ty: t.clone(), mutable: false, st: St::Owned, borrow: Borrow::None }); }
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() { return Err(OwErr(format!("in fn `{}`: {}", f.name, e))); }
    }
    Ok(())
}

/// Type+ownership check, then run `main`.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    let prog = lower_ssa(src)?;
    crate::ssa::Interp::run_program(&prog).map_err(|e| format!("{}", e))
}

// ---------------- AOT path: ownership-check → lower to Flint → native ELF ----------------
//
// Graphite targets Rust (systems, compiled). Rather than interpret, we *check* ownership
// (the defining mechanism) and then **lower to the shared Flint backend**, which type-checks
// again and emits a native ELF. So Graphite programs run as compiled machine code, sharing
// the same backend/ELF machinery as Flint/Basalt — not a tree-walking interpreter.

/// Lower a Graphite program (already parsed) to Flint source. `str` maps to `str` (Flint's
/// heap string), `i64`/`bool` are native. Borrows `&x`/`&mut x`/`*r` are erased to `x`/`r`
/// for codegen (ownership was already verified).
fn lower_to_flint(src: &str) -> Result<String, String> {
    fn ty_s(t: &Ty) -> &'static str { match t { Ty::Int => "i64", Ty::Bool => "bool", Ty::Str => "str", Ty::List(_) => "i64", Ty::Map(..) => "i64", Ty::Ref(_) => "i64", Ty::RefMut(_) => "i64" } }
    fn ex(e: &Expr, out: &mut String) {
        match e {
            Expr::Int(i) => out.push_str(&alloc::format!("{}", i)),
            Expr::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Expr::Str(s) => { out.push('"'); out.push_str(s); out.push('"'); }
            Expr::Var(n) => out.push_str(n),
            Expr::Borrow(n) | Expr::BorrowMut(n) => out.push_str(n), // erased
            Expr::Deref(r) => ex(r, out),                            // erased
            Expr::Neg(x) => { out.push_str("(0 - "); ex(x, out); out.push(')'); }
            Expr::Bin(op, a, b) => { out.push('('); ex(a, out); out.push(' '); out.push_str(op); out.push(' '); ex(b, out); out.push(')'); }
            // Calls: str compare/len helpers map to Flint builtins; others user fns.
            Expr::Call(name, args) => {
                out.push_str(name); out.push('(');
                for (i, a) in args.iter().enumerate() { if i > 0 { out.push_str(", "); } ex(a, out); }
                out.push(')');
            }
            Expr::ListLit(items) => {
                out.push('[');
                for (i, a) in items.iter().enumerate() { if i > 0 { out.push_str(", "); } ex(a, out); }
                out.push(']');
            }
            Expr::Lambda(_, _) => out.push_str("0"), // lambdas are lowered inline for map/filter
            Expr::Closure(_) => out.push_str("0"),   // lifted closures are not on the Flint path
            Expr::Await(inner) => ex(inner, out),
            Expr::MapLit(items) => {
                out.push('{');
                for (i, (k, v)) in items.iter().enumerate() { if i > 0 { out.push_str(", "); } ex(k, out); out.push_str(": "); ex(v, out); }
                out.push('}');
            }
            Expr::Index(c, i) => { ex(c, out); out.push('['); ex(i, out); out.push(']'); }
            Expr::Method(r, m, args) => {
                // str methods -> Flint str_* helpers; e.g. s.upper() -> str_upper(s)
                let fname = match m.as_str() {
                    "upper" | "uppercase" => "str_upper", "lower" | "lowercase" => "str_lower",
                    "trim" => "str_trim", "len" => "str_len", "find" => "str_find",
                    "replace" => "str_replace", other => other,
                };
                out.push_str(fname); out.push('('); ex(r, out);
                for a in args { out.push_str(", "); ex(a, out); }
                out.push(')');
            }
        }
    }
    fn st(s: &Stmt, out: &mut String, ind: usize) {
        let pad: alloc::string::String = core::iter::repeat(' ').take(ind).collect();
        match s {
            Stmt::Let { name, ty, init, .. } => { out.push_str(&pad); out.push_str("let "); out.push_str(name); out.push_str(": "); out.push_str(ty_s(ty)); out.push_str(" = "); ex(init, out); out.push_str(";\n"); }
            Stmt::Assign(n, e) => { out.push_str(&pad); out.push_str(n); out.push_str(" = "); ex(e, out); out.push_str(";\n"); }
            Stmt::Drop(_n) => { /* erased: ownership already proven; no explicit free in Flint core */ }
            Stmt::Return(e) => { out.push_str(&pad); out.push_str("return "); ex(e, out); out.push_str(";\n"); }
            // `print(x)` lowers to returning-side-effect: we accumulate into `__out` local
            // (Flint has no print; we expose the last printed value via the exit code guard).
            Stmt::Print(e) => { out.push_str(&pad); out.push_str("__last = "); ex(e, out); out.push_str(";\n"); }
            Stmt::If { cond, then, els } => {
                out.push_str(&pad); out.push_str("if "); ex(cond, out); out.push_str(" {\n");
                for s in then { st(s, out, ind + 2); }
                out.push_str(&pad); out.push('}');
                if !els.is_empty() { out.push_str(" else {\n"); for s in els { st(s, out, ind + 2); } out.push_str(&pad); out.push('}'); }
                out.push('\n');
            }
            Stmt::While { cond, body } => { out.push_str(&pad); out.push_str("while "); ex(cond, out); out.push_str(" {\n"); for s in body { st(s, out, ind + 2); } out.push_str(&pad); out.push_str("}\n"); }
            Stmt::Block(b) => { for s in b { st(s, out, ind); } }
            Stmt::Expr(e) => { out.push_str(&pad); ex(e, out); out.push_str(";\n"); }
            Stmt::Yield(e) => { out.push_str(&pad); out.push_str("__last = "); ex(e, out); out.push_str(";\n"); }
        }
    }
    let mut p = P { t: lex(src)?, i: 0 };
    let funcs = p.parse_program()?;
    let mut out = alloc::string::String::new();
    for f in &funcs {
        out.push_str("fn "); out.push_str(&f.name); out.push('(');
        for (i, (pn, pt)) in f.params.iter().enumerate() { if i > 0 { out.push_str(", "); } out.push_str(pn); out.push_str(": "); out.push_str(ty_s(pt)); }
        out.push_str(") -> i64 {\n");
        out.push_str("  let __last: i64 = 0;\n");
        for s in &f.body { st(s, &mut out, 2); }
        // if the function is main, return the last printed value (so tests can observe it)
        if f.name == "main" { out.push_str("  return __last;\n"); }
        else { out.push_str("  return __last;\n"); }
        out.push_str("}\n");
    }
    Ok(out)
}

/// The AOT entry: ownership-check, then lower to Flint and compile to a native ELF image
/// for `target`. Graphite is a compiled language — there is no interpreter on this path.
pub fn compile(src: &str, target: easy_elf::Target) -> Result<Vec<u8>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let flint_src = lower_to_flint(src)?;
    crate::compile_source_for(&flint_src, target)
}

/// Expose the lowered Flint text (for debugging / `--graphite-flint`).
pub fn to_flint(src: &str) -> Result<String, String> {
    check(src).map_err(|e| format!("{}", e))?;
    lower_to_flint(src)
}

// ---------------- Language plugin impl (see src/plugin.rs) ----------------

/// Graphite as a `Language` plugin: Rust-like ownership, **compiled to native ELF**.
pub struct GraphiteLang;

impl crate::plugin::Language for GraphiteLang {
    fn name(&self) -> &'static str { "graphite" }
    fn ext(&self) -> &'static str { "gra" }
    fn runtime(&self) -> crate::plugin::RuntimeSpec {
        // No GC: ownership is discharged at compile time; native codegen.
        crate::plugin::RuntimeSpec { gc: crate::managed::GcPolicy::MarkSweep, kind: crate::plugin::ExecKind::NativeAot }
    }
    fn check(&self, src: &str) -> Result<(), crate::plugin::LangError> {
        check(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Ownership, alloc::format!("{}", e)))
    }
    fn lower_ssa(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        lower_ssa(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
    fn lower(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        // AOT languages don't run on the shared IR; they go straight to native via compile_aot.
        let _ = src;
        Err(crate::plugin::LangError::new(crate::plugin::Phase::Lower, "graphite is AOT-only (see compile_aot)"))
    }
    fn compile_aot(&self, src: &str, target: easy_elf::Target) -> Result<alloc::vec::Vec<u8>, crate::plugin::LangError> {
        compile(src, target).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
    fn run_typed(&self, src: &str) -> Result<alloc::vec::Vec<alloc::string::String>, crate::plugin::LangError> {
        run(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Runtime, e))
    }
}

pub fn plugin() -> alloc::boxed::Box<dyn crate::plugin::Language> { alloc::boxed::Box::new(GraphiteLang) }

// ---------------- Unified lowering: Graphite -> canonical SSA IR ----------------
//
// Graphite is ownership-checked (check() already rejects use-after-move etc). At runtime its
// values are int/bool/str and `&x` is a *copy* wrapped as a ref (deref unwraps). SSA
// expresses this directly: str is the SSA Str value, `&x` copies, `*r` is identity, `drop`
// is a no-op at IR level (ownership is a static property, not a runtime effect). This
// retires the graphine->Flint-text transpilation for runtime execution.

use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

fn g_expr(b: &mut Sb, e: &Expr, fns: &alloc::collections::BTreeMap<String, u16>, vars: &alloc::collections::BTreeMap<String, Reg>) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Str(s) => b.const_str(s),
        Expr::ListLit(items) => {
            let mut regs = alloc::vec::Vec::new();
            for it in items { regs.push(g_expr(b, it, fns, vars)?); }
            b.coll_op(crate::ssa::CollOp::NewList, &regs)
        }
        Expr::MapLit(items) => {
            let mut regs = alloc::vec::Vec::new();
            for (k, v) in items { regs.push(g_expr(b, k, fns, vars)?); regs.push(g_expr(b, v, fns, vars)?); }
            b.coll_op(crate::ssa::CollOp::NewDict, &regs)
        }
        Expr::Index(c, i) => {
            let cv = g_expr(b, c, fns, vars)?;
            let iv = g_expr(b, i, fns, vars)?;
            // DictGet faithfully reads dicts, lists and strings alike in the interpreter/native.
            b.coll_op(crate::ssa::CollOp::DictGet, &[cv, iv])
        }
        Expr::Var(n) => b.load(n).or_else(|_| vars.get(n).copied().ok_or_else(|| format!("graphite ssa: undefined `{}`", n)))?,
        Expr::Neg(x) => { let a = g_expr(b, x, fns, vars)?; b.neg(a) }
        Expr::Borrow(n) => *vars.get(n).ok_or_else(|| format!("borrow undefined `{}`", n))?, // &x = copy
        Expr::BorrowMut(n) => *vars.get(n).ok_or_else(|| format!("borrow undefined `{}`", n))?,
        Expr::Deref(r) => g_expr(b, r, fns, vars)?, // *ref = identity (ref is a copy)
        Expr::Bin(op, x, y) => {
            let a = g_expr(b, x, fns, vars)?;
            let c = g_expr(b, y, fns, vars)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
                o => return Err(format!("graphite ssa: bad op {}", o)),
            };
            b.bin(o, a, c)
        }
        Expr::Lambda(_, _) => return Err("graphite ssa: a lambda is only valid as a map/filter/fold argument".into()),
        Expr::Closure(fi) => b.make_closure(*fi, &[]),
        Expr::Await(inner) => {
            // `await f(args)` -> spawn f(args) as a task, then await its result.
            if let Expr::Call(name, args) = &**inner {
                if let Some(fi) = fns.get(name).copied() {
                    let mut regs = alloc::vec::Vec::new();
                    for a in args { regs.push(g_expr(b, a, fns, vars)?); }
                    let h = b.spawn_task(fi, &regs);
                    return Ok(b.await_task(h));
                }
            }
            g_expr(b, inner, fns, vars)?
        }
        Expr::Method(r, m, args) => {
            let rv = g_expr(b, r, fns, vars)?;
            // map/filter/fold take a lambda: lowered INLINE (no closure machinery) so both the
            // interpreter and native AOT run them. Element binds to the lambda's param in `vars`.
            let lam_ix_l = if matches!(m.as_str(), "map" | "filter" | "fold" | "forEach" | "any" | "all") {
                args.iter().position(|a| matches!(a, Expr::Lambda(..)))
            } else { None };
            if let Some(li) = lam_ix_l {
                let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => unreachable!() };
                let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                let pname = params.first().cloned().unwrap_or_else(|| "__x".to_string());
                let r2 = rv;
                let r3 = rv;
                if m == "fold" {
                    // fold(init, |acc, x| body): second arg is the init value
                    let init_ix = if li == 0 { 1 } else { 0 };
                    let init = g_expr(b, args.get(init_ix).ok_or("fold needs an initial value")?, fns, vars)?;
                    let accv = b.ref_new(init);
                    let aname = params.first().cloned().unwrap_or_else(|| "__a".to_string());
                    let xname = params.get(1).cloned().unwrap_or_else(|| "__x".to_string());
                    let body2 = body.clone();
                    let mut inner = vars.clone();
                    let pn = pname.clone(); let an = aname.clone(); let xn = xname.clone();
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[r2, i]);
                            let cur = bb.ref_get(accv);
                            // In fold, `a` is the accumulator and `x` the element — bind both; do NOT
                            // rebind `pn` (== params.first() == `a`) to the element, or `a` clobbers.
                            bb.define(&an, cur); bb.define(&xn, elem);
                            inner.insert(an.clone(), cur); inner.insert(xn.clone(), elem);
                            let r3v = g_expr(bb, &body2, fns, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            bb.ref_set(accv, r3v);
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    return Ok(b.ref_get(accv));
                }
                let mut inner = vars.clone();
                let body2 = body.clone();
                let pn = pname.clone();
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[r3, i]);
                        bb.define(&pn, elem);
                        inner.insert(pn.clone(), elem);
                        let res = g_expr(bb, &body2, fns, &inner).map_err(crate::ssa::SsaError::Msg)?;
                        match m.as_str() {
                            "map" => { bb.builtin(crate::ir::B::Append, &[acc, res], STy::Unit); }
                            "filter" => { bb.if_else(res, |c| { c.builtin(crate::ir::B::Append, &[acc, elem], STy::Unit); Ok(()) }, |_| Ok(()))?; }
                            "any" | "all" => { bb.ref_set(acc, res); }
                            _ => {}
                        }
                        let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                    },
                ).map_err(|e| format!("{}", e))?;
                if matches!(m.as_str(), "any" | "all") { return Ok(b.ref_get(acc)); }
                return Ok(acc);
            }
            let mut aregs = alloc::vec::Vec::new();
            for a in args { aregs.push(g_expr(b, a, fns, vars)?); }
            use crate::ir::B;
            match m.as_str() {
                "len" => b.coll_op(crate::ssa::CollOp::Len, &[rv]),
                "get" => b.coll_op(crate::ssa::CollOp::DictGet, &[rv, aregs[0]]),
                "insert" | "put" => { b.coll_op(crate::ssa::CollOp::DictSet, &[rv, aregs[0], aregs[1]]); rv }
                "keys" => b.builtin(B::Keys, &[rv], STy::Unit),
                "values" => b.builtin(B::Values, &[rv], STy::Unit),
                "push" => { b.builtin(B::Append, &[rv, aregs[0]], STy::Unit); rv }
                "first" => { let z = b.const_i64(0); b.coll_op(crate::ssa::CollOp::ListGet, &[rv, z]) }
                "last" => { let ln = b.coll_op(crate::ssa::CollOp::Len, &[rv]); let one = b.const_i64(1); let ix = b.bin(crate::ssa::BinOp::Sub, ln, one); b.coll_op(crate::ssa::CollOp::ListGet, &[rv, ix]) }
                "sum" => b.builtin(B::Sum, &[rv], STy::I64),
                "min" => b.builtin(B::MinList, &[rv], STy::I64),
                "max" => b.builtin(B::MaxList, &[rv], STy::I64),
                "count" => { if aregs.is_empty() { b.coll_op(crate::ssa::CollOp::Len, &[rv]) } else { b.builtin(B::Count, &[rv, aregs[0]], STy::I64) } }
                "contains" => b.builtin(B::Contains, &[rv, aregs[0]], STy::Bool),
                "indexOf" | "index_of" => b.builtin(B::IndexOf, &[rv, aregs[0]], STy::I64),
                "any" => b.builtin(B::Any, &[rv], STy::Bool),
                "all" => b.builtin(B::All, &[rv], STy::Bool),
                "reverse" | "reversed" => b.builtin(B::Reversed, &[rv], STy::Unit),
                "sorted" => b.builtin(B::Sorted, &[rv], STy::Unit),
                "enumerate" => b.builtin(B::Enumerate, &[rv], STy::Unit),
                "distinct" => {
                    // distinct: keep the first occurrence of each element.
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    let list = rv;
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
                            let idx = bb.builtin(crate::ir::B::IndexOf, &[acc, elem], STy::I64);
                            let z = bb.const_i64(0);
                            let present = bb.bin(crate::ssa::BinOp::Ge, idx, z);
                            bb.if_else(present, |_| Ok(()), |c| { c.builtin(crate::ir::B::Append, &[acc, elem], STy::Unit); Ok(()) })?;
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    acc
                }
                "take" | "drop" | "skip" => {
                    let n = aregs[0];
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let is_take = m == "take";
                    let zero = b.const_i64(0);
                    let start = if is_take { zero } else { n };
                    let list = rv;
                    let end_cell = b.ref_new(len);
                    if is_take { let lt = b.bin(crate::ssa::BinOp::Lt, n, len); b.if_else(lt, |c| { c.ref_set(end_cell, n); Ok(()) }, |c| { c.ref_set(end_cell, len); Ok(()) }).map_err(|e| format!("{}", e))?; }
                    let end = b.ref_get(end_cell);
                    let icell = b.ref_new(start);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, end)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
                            bb.builtin(crate::ir::B::Append, &[acc, elem], STy::Unit);
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    acc
                }
                "zip" => b.builtin(B::Zip, &[rv, aregs[0]], STy::Unit),
                "isEmpty" | "is_empty" => { let ln = b.coll_op(crate::ssa::CollOp::Len, &[rv]); let z = b.const_i64(0); b.bin(crate::ssa::BinOp::Eq, ln, z) }
                "join" => b.builtin(B::Join, &[aregs[0], rv], STy::Str),
                "keys" => b.builtin(B::Keys, &[rv], STy::Unit),
                "values" => b.builtin(B::Values, &[rv], STy::Unit),
                "upper" | "uppercase" => b.builtin(B::Upper, &[rv], STy::Str),
                "lower" | "lowercase" => b.builtin(B::Lower, &[rv], STy::Str),
                "trim" => b.builtin(B::Strip, &[rv], STy::Str),
                "find" => b.builtin(B::Find, &[rv, aregs[0]], STy::I64),
                "replace" => b.builtin(B::Replace, &[rv, aregs[0], aregs[1]], STy::Str),
                "split" => b.builtin(B::Split, &[rv, aregs[0]], STy::Unit),
                other => return Err(format!("graphite: unknown method `{}`", other)),
            }
        }
        Expr::Call(name, args) => {
            let mut regs = alloc::vec::Vec::new();
            for a in args { regs.push(g_expr(b, a, fns, vars)?); }
            if name == "send" {
                let v = regs.get(1).copied().unwrap_or_else(|| b.const_i64(0));
                let to = regs.first().copied().unwrap_or_else(|| b.const_i64(0));
                b.send_msg_to(to, v);
                return Ok(v);
            }
            if name == "recv" { return Ok(b.recv_msg()); }
            // A callee that is a local variable holds a closure value -> indirect call.
            if let Some(&fv) = vars.get(name) {
                if regs.len() == 1 { return Ok(b.call_ind(fv, regs[0])); }
                if regs.len() >= 2 {
                    // fold extra args by chaining call_ind2/apply where possible; support 2 args.
                    return Ok(b.call_ind2(fv, regs[0], regs[1]));
                }
                return Ok(fv);
            }
            match fns.get(name) {
                Some(fi) if b.gens.contains(fi) => {
                    // Generator call: collect all yields into a list.
                    let fi = *fi;
                    let gen = b.gen_new(fi, &regs);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |br| { let t = br.const_bool(true); Ok(t) },
                        |br| {
                            let (val, found) = br.gen_step(gen);
                            let zero = br.const_i64(0);
                            let none = br.bin(BinOp::Eq, found, zero);
                            br.if_else(none,
                                |c| { c.break_loop(); Ok(()) },
                                |c| { c.builtin(crate::ir::B::Append, &[acc, val], STy::Unit); Ok(()) })?;
                            Ok(())
                        }).map_err(|e| format!("{}", e))?;
                    acc
                }
                Some(fi) => b.call(*fi, &regs, STy::I64),
                None => b.call_extern(name, &regs, STy::I64),
            }
        }
    })
}

fn g_stmts(b: &mut Sb, stmts: &[Stmt], fns: &alloc::collections::BTreeMap<String, u16>, vars: &mut alloc::collections::BTreeMap<String, Reg>) -> Result<(), crate::ssa::SsaError> {
    macro_rules! gf { ($e:expr) => { g_expr(b, $e, fns, vars).map_err(crate::ssa::SsaError::Msg)? }; }
    for s in stmts {
        match s {
            Stmt::Let { name, init, .. } => { let r = gf!(init); b.define(name, r); vars.insert(name.clone(), r); }
            Stmt::Assign(n, e) => { let r = gf!(e); b.define(n, r); vars.insert(n.clone(), r); }
            Stmt::Drop(_n) => { /* ownership is static; no runtime effect */ }
            Stmt::Print(e) => { let r = gf!(e); b.print(r); }
            Stmt::Return(e) => { let r = gf!(e); b.ret(r); }
            Stmt::If { cond, then, els } => {
                let c = gf!(cond);
                let then2 = then.clone(); let els2 = els.clone();
                let snap = vars.clone();
                b.if_else(c,
                    |bb| { let mut v = snap.clone(); g_stmts(bb, &then2, fns, &mut v) },
                    |bb| { let mut v = snap.clone(); g_stmts(bb, &els2, fns, &mut v) },
                )?;
            }
            Stmt::While { cond, body } => {
                let cond2 = cond.clone(); let body2 = body.clone();
                let snap = vars.clone();
                b.while_loop(
                    |bb| { let v = snap.clone(); g_expr(bb, &cond2, fns, &v).map_err(crate::ssa::SsaError::Msg) },
                    |bb| { let mut v = snap.clone(); g_stmts(bb, &body2, fns, &mut v) },
                )?;
            }
            Stmt::Block(inner) => { g_stmts(b, inner, fns, vars)?; }
            Stmt::Expr(e) => { let _ = gf!(e); }
            Stmt::Yield(e) => { let r = gf!(e); b.yield_val(r); }
        }
    }
    Ok(())
}

/// Lower a Graphite program to the canonical SSA IR.

/// Build a language-independent ABI surface from a Graphite module. Functions named `export_*` are
/// exported (prefix stripped). Graphite's `Ty` maps to the shared `types::Type`; `&T`/`&mut T` are
/// borrowed refs (by pointer). Graphite has no struct declarations in its core, so the TypeEnv is
/// empty (scalar/str/ref signatures produce a valid, cross-language-comparable descriptor).
pub fn abi_surface(src: &str) -> Result<crate::library::AbiSurface, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let funcs = p.parse_program()?;
    let env = crate::types::TypeEnv::new();
    let mut exports = alloc::vec::Vec::new();
    for f in &funcs {
        let Some(abi_name) = f.name.strip_prefix("export_") else { continue };
        let mut params = alloc::vec::Vec::new();
        let mut param_refs = alloc::vec::Vec::new();
        for (pn, pt) in &f.params {
            let (ty, is_ref) = g_ty_to_shared(pt);
            params.push((pn.clone(), ty));
            param_refs.push(is_ref);
        }
        let (ret, ret_ref) = g_ty_to_shared(&f.ret);
        exports.push(crate::library::AbiExport { name: abi_name.to_string(), params, ret, param_refs, ret_ref });
    }
    Ok(crate::library::AbiSurface { exports, types: env })
}

fn g_ty_to_shared(t: &Ty) -> (crate::types::Type, bool) {
    use crate::types::Type as T;
    match t {
        Ty::Int => (T::I64, false),
        Ty::Bool => (T::Bool, false),
        Ty::Str => (T::Str, false),
        Ty::List(e) => (T::List(alloc::boxed::Box::new(g_ty_to_shared(e).0)), false),
        Ty::Map(_, _) => (T::Named("Map".into()), false), // maps cross as an opaque handle
        Ty::Ref(i) => (g_ty_to_shared(i).0, true),
        Ty::RefMut(i) => (g_ty_to_shared(i).0, true),
    }
}


/// Lift every `let name = |params| body;` closure binding into a top-level function and replace the
/// initializer with `Expr::Closure(func_idx)`. Also rewrite `name(args)` calls to indirect calls via
/// a synthesised `call_closure(name, arg)`. This gives first-class closures (assign/call/pass) for
/// capture-free lambdas. Returns the name->(func_idx, arity) map of closure variables.
fn lift_closures(funcs: &mut alloc::vec::Vec<Func>) -> alloc::collections::BTreeMap<String, (u16, usize)> {
    let mut lifted: alloc::vec::Vec<Func> = alloc::vec::Vec::new();
    let mut clos: alloc::collections::BTreeMap<String, (u16, usize)> = alloc::collections::BTreeMap::new();
    // First pass: within each function body, lift `let f = lambda`.
    let base = funcs.len();
    for f in funcs.iter_mut() {
        let body = core::mem::replace(&mut f.body, alloc::vec::Vec::new());
        let mut newbody = alloc::vec::Vec::new();
        for st in body {
            match st {
                Stmt::Let { name, mutable, ty, init: Expr::Lambda(params, body_expr) } => {
                    let fidx = (base + lifted.len()) as u16;
                    let fparams: alloc::vec::Vec<(String, Ty)> = params.iter().map(|p| (p.clone(), Ty::Int)).collect();
                    let lf = Func { name: alloc::format!("__closure_{}_{}", f.name, name), params: fparams, ret: Ty::Int, body: alloc::vec![Stmt::Return(*body_expr)], is_gen: false, is_async: false };
                    lifted.push(lf);
                    clos.insert(name.clone(), (fidx, params.len()));
                    newbody.push(Stmt::Let { name, mutable, ty, init: Expr::Closure(fidx) });
                }
                other => newbody.push(other),
            }
        }
        f.body = newbody;
    }
    funcs.extend(lifted);
    clos
}

pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let mut funcs = p.parse_program()?;
    // First-class closures: lift `let f = |x| ..` to a top-level fn; `f(..)` becomes an indirect call.
    let closure_vars = lift_closures(&mut funcs);
    let mut order: alloc::vec::Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: alloc::collections::BTreeMap<String, u16> = alloc::collections::BTreeMap::new();
    for (i, f) in order.iter().enumerate() { idx.insert(f.name.clone(), i as u16); }
    // Generator function indices: a call to one collects its yields into a list.
    let gens: alloc::collections::BTreeSet<u16> = order.iter().enumerate().filter(|(_, f)| f.is_gen).map(|(i, _)| i as u16).collect();
    let mut pb = SPB::new();
    for f in &order {
        let params: alloc::vec::Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        b.gens = gens.clone();
        let mut vars: alloc::collections::BTreeMap<String, Reg> = alloc::collections::BTreeMap::new();
        for (i, (n, _)) in f.params.iter().enumerate() { vars.insert(n.clone(), i as Reg); }
        g_stmts(&mut b, &f.body, &idx, &mut vars).map_err(|e| format!("{}", e))?;
        pb.add(b.finish());
    }
    pb.build()
}
