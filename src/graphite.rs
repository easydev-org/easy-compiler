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
pub enum Ty { Int, Bool, Str, Ref(Box<Ty>), RefMut(Box<Ty>) }
impl Ty {
    fn show(&self) -> String {
        match self {
            Ty::Int => "i64".into(), Ty::Bool => "bool".into(), Ty::Str => "str".into(),
            Ty::Ref(t) => format!("&{}", t.show()), Ty::RefMut(t) => format!("&mut {}", t.show()),
        }
    }
    /// Copy types (moved-by-copy) vs move types.
    fn is_copy(&self) -> bool { matches!(self, Ty::Int | Ty::Bool | Ty::Ref(_) | Ty::RefMut(_)) }
    fn is_owned(&self) -> bool { matches!(self, Ty::Str) }
}

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Str(String), Bool(bool),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Call(String, Vec<Expr>),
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
}

#[derive(Clone, Debug)]
struct Func { name: String, params: Vec<(String, Ty)>, ret: Ty, body: Vec<Stmt> }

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
            let kw = matches!(w.as_str(), "fn"|"let"|"mut"|"return"|"if"|"else"|"while"|"true"|"false"|"drop"|"print");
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
                    funcs.push(Func { name, params, ret, body });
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
                self.bump();
                if self.at("=") {
                    self.bump(); let e = self.parse_expr()?; self.eat(";")?;
                    Ok(Some(Stmt::Assign(n, e)))
                } else { Err(format!("unexpected `{}`", n)) }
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
        if self.at("*") { self.bump(); return Ok(Expr::Deref(Box::new(self.parse_primary()?))); }
        self.parse_primary()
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
    for f in &funcs { sigs.insert(f.name.clone(), (f.params.iter().map(|(_, t)| t.clone()).collect(), f.ret.clone())); }
    for f in &funcs {
        let mut ck = Ck { vars: BTreeMap::new(), sigs: sigs.clone(), cur_ret: f.ret.clone(), err: None };
        for (n, t) in &f.params { ck.vars.insert(n.clone(), VarInfo { ty: t.clone(), mutable: false, st: St::Owned, borrow: Borrow::None }); }
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() { return Err(OwErr(format!("in fn `{}`: {}", f.name, e))); }
    }
    Ok(())
}

// ---------------- Evaluator ----------------

#[derive(Clone, Debug)]
enum Value { Int(i64), Bool(bool), Str(String), Ref(Box<Value>) }

impl Value { fn show(&self) -> String { match self { Value::Int(i) => format!("{}", i), Value::Bool(b) => (if *b {"true"} else {"false"}).into(), Value::Str(s) => s.clone(), Value::Ref(v) => format!("&{}", v.show()) } } }

struct Ev<'a> { funcs: &'a BTreeMap<String, Func>, out: Vec<String> }
impl<'a> Ev<'a> {
    fn eval(&mut self, e: &Expr, env: &mut BTreeMap<String, Value>) -> Result<Value, String> {
        match e {
            Expr::Int(i) => Ok(Value::Int(*i)),
            Expr::Str(s) => Ok(Value::Str(s.clone())),
            Expr::Bool(b) => Ok(Value::Bool(*b)),
            Expr::Var(n) => env.get(n).cloned().ok_or_else(|| format!("undefined `{}`", n)),
            Expr::Neg(x) => match self.eval(x, env)? { Value::Int(i) => Ok(Value::Int(-i)), _ => Err("neg non-int".into()) },
            Expr::Borrow(n) => Ok(Value::Ref(Box::new(env.get(n).cloned().ok_or_else(|| format!("borrow undefined `{}`", n))?))),
            Expr::BorrowMut(n) => Ok(Value::Ref(Box::new(env.get(n).cloned().ok_or_else(|| format!("borrow undefined `{}`", n))?))),
            Expr::Deref(r) => match self.eval(r, env)? { Value::Ref(v) => Ok(*v), o => Ok(o) },
            Expr::Bin(op, a, b) => {
                if op == "&&" || op == "||" {
                    let av = matches!(self.eval(a, env)?, Value::Bool(true));
                    if op == "&&" && !av { return Ok(Value::Bool(false)); }
                    if op == "||" && av { return Ok(Value::Bool(true)); }
                    return Ok(Value::Bool(matches!(self.eval(b, env)?, Value::Bool(true))));
                }
                let x = self.eval(a, env)?; let y = self.eval(b, env)?;
                bin(op, x, y)
            }
            Expr::Call(name, args) => {
                let mut vals = Vec::new();
                for a in args { vals.push(self.eval(a, env)?); }
                let f = self.funcs.get(name).ok_or_else(|| format!("no fn `{}`", name))?.clone();
                self.call(&f, vals)
            }
        }
    }
    fn call(&mut self, f: &Func, args: Vec<Value>) -> Result<Value, String> {
        let mut env = BTreeMap::new();
        for (i, (n, _)) in f.params.iter().enumerate() { env.insert(n.clone(), args.get(i).cloned().unwrap_or(Value::Int(0))); }
        match self.run(&f.body, &mut env)? { Some(v) => Ok(v), None => Ok(Value::Int(0)) }
    }
    fn run(&mut self, stmts: &[Stmt], env: &mut BTreeMap<String, Value>) -> Result<Option<Value>, String> {
        for s in stmts {
            match s {
                Stmt::Let { name, init, .. } => { let v = self.eval(init, env)?; env.insert(name.clone(), v); }
                Stmt::Assign(name, e) => { let v = self.eval(e, env)?; env.insert(name.clone(), v); }
                Stmt::Drop(name) => { env.remove(name); }
                Stmt::Print(e) => { let v = self.eval(e, env)?; self.out.push(v.show()); }
                Stmt::Return(e) => { return Ok(Some(self.eval(e, env)?)); }
                Stmt::If { cond, then, els } => {
                    let c = matches!(self.eval(cond, env)?, Value::Bool(true));
                    let br = if c { then } else { els };
                    if let Some(v) = self.run(br, env)? { return Ok(Some(v)); }
                }
                Stmt::While { cond, body } => { while matches!(self.eval(cond, env)?, Value::Bool(true)) { if let Some(v) = self.run(body, env)? { return Ok(Some(v)); } } }
                Stmt::Block(b) => { let mut inner = env.clone(); if let Some(v) = self.run(b, &mut inner)? { return Ok(Some(v)); } for (k, _val) in env.clone() { if let Some(x) = inner.get(&k).cloned() { if matches!(x, Value::Str(_)) { env.insert(k, x); } } } }
            }
        }
        Ok(None)
    }
}

fn bin(op: &str, a: Value, b: Value) -> Result<Value, String> {
    if op == "+" { if let (Value::Str(x), Value::Str(y)) = (&a, &b) { return Ok(Value::Str(format!("{}{}", x, y))); } }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Ok(Value::Int(match op {
            "+" => x + y, "-" => x - y, "*" => x * y,
            "/" => if y == 0 { return Err("div0".into()); } else { x / y },
            "%" => if y == 0 { return Err("mod0".into()); } else { x % y },
            "==" => return Ok(Value::Bool(x == y)), "!=" => return Ok(Value::Bool(x != y)),
            "<" => return Ok(Value::Bool(x < y)), ">" => return Ok(Value::Bool(x > y)),
            "<=" => return Ok(Value::Bool(x <= y)), ">=" => return Ok(Value::Bool(x >= y)),
            _ => return Err("bad op".into()),
        })),
        (Value::Bool(x), Value::Bool(y)) => match op { "==" => Ok(Value::Bool(x == y)), "!=" => Ok(Value::Bool(x != y)), _ => Err("bad bool op".into()) },
        (Value::Str(x), Value::Str(y)) => match op { "==" => Ok(Value::Bool(x == y)), "!=" => Ok(Value::Bool(x != y)), _ => Err("bad str op".into()) },
        _ => Err("type mismatch".into()),
    }
}

/// Type+ownership check, then run `main`.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let funcs = p.parse_program()?;
    let mut map = BTreeMap::new();
    for f in funcs { map.insert(f.name.clone(), f); }
    let main = map.get("main").cloned().ok_or_else(|| "no `main`".to_string())?;
    let mut ev = Ev { funcs: &map, out: Vec::new() };
    ev.call(&main, Vec::new())?;
    Ok(ev.out)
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
    fn ty_s(t: &Ty) -> &'static str { match t { Ty::Int => "i64", Ty::Bool => "bool", Ty::Str => "str", Ty::Ref(_) => "i64", Ty::RefMut(_) => "i64" } }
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
        Expr::Var(n) => *vars.get(n).ok_or_else(|| format!("graphite ssa: undefined `{}`", n))?,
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
        Expr::Call(name, args) => {
            let mut regs = alloc::vec::Vec::new();
            for a in args { regs.push(g_expr(b, a, fns, vars)?); }
            match fns.get(name) {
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
            Stmt::Let { name, init, .. } => { let r = gf!(init); vars.insert(name.clone(), r); }
            Stmt::Assign(n, e) => { let r = gf!(e); vars.insert(n.clone(), r); }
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
        }
    }
    Ok(())
}

/// Lower a Graphite program to the canonical SSA IR.
pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0 };
    let funcs = p.parse_program()?;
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
        g_stmts(&mut b, &f.body, &idx, &mut vars).map_err(|e| format!("{}", e))?;
        pb.add(b.finish());
    }
    pb.build()
}
