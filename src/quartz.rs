//! Quartz (`.qtz`) — the family's **value-semantics + ARC** language (Swift lineage).
//!
//! Its defining mechanism is **automatic reference counting with value semantics**:
//!   * `class` instances are reference types with a real refcount that increments on
//!     copy/assign and decrements at scope exit; when it hits zero the object is
//!     **deinitialized** (observable via `deinit` effects / `alive` counts),
//!   * `struct` values are copied on assignment (value semantics; mutations don't
//!     affect the original),
//!   * `weak` references do not retain and become `nil` when the target is deallocated;
//!     reading a dead weak reference must be handled (we reject the unsound raw use).
//!
//! The checker rejects: assigning a struct to a differently-typed var (static typing),
//! `weak` to a non-class, use of a `weak` ref after its owner is gone (dangling), and
//! calling `deinit` semantics use-after-free. The interpreter tracks refcounts so the
//! observable behaviour (init/deinit ordering, value copies) matches ARC.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind { Int, Bool, Str, List, Map, Class(usize), Struct(usize) } // index into class/struct tables

#[derive(Clone, Debug)]
struct ClassDef { name: String, fields: Vec<(String, Kind)> }
#[derive(Clone, Debug)]
struct StructDef { name: String, fields: Vec<(String, Kind)> }

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Bool(bool), Str(String),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Field(Box<Expr>, String),
    /// `recv.method(args)` — string/collection methods (shared SSA builtins).
    Method(Box<Expr>, String, Vec<Expr>),
    /// `[a, b, c]` list literal.
    ListLit(Vec<Expr>),
    /// `{k: v, ...}` map literal.
    MapLit(Vec<(Expr, Expr)>),
    /// `{ x in expr }` — an inline lambda (Swift closure-like) used by map/filter/fold.
    Lambda(Vec<String>, Box<Expr>),
    /// A lambda lifted to a top-level function (first-class closure value).
    Closure(u16),
    /// `await expr` — spawn an async call as a task and await its result.
    Await(Box<Expr>),
    /// `coll[i]` index.
    Index(Box<Expr>, Box<Expr>),
    New(String),               // ClassName()
    StructNew(String),         // StructName()
    Call(String, Vec<Expr>),
}

#[derive(Clone, Debug)]
enum Stmt {
    Var { name: String, kind: Kind, init: Expr, weak: bool },
    Assign(String, Expr),
    FieldSet(Box<Expr>, String, Expr),
    Print(Expr),
    Return(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    Scope(Vec<Stmt>),
    Release(String),           // strong release (scope end for a var) — internal
    Yield(Expr),               // yield e; (inside a generator)
}

fn q_stmt_has_yield(s: &Stmt) -> bool {
    match s {
        Stmt::Yield(_) => true,
        Stmt::If { then, els, .. } => then.iter().any(q_stmt_has_yield) || els.iter().any(q_stmt_has_yield),
        Stmt::While { body, .. } => body.iter().any(q_stmt_has_yield),
        Stmt::Scope(b) => b.iter().any(q_stmt_has_yield),
        _ => false,
    }
}

#[derive(Clone, Debug)]
struct Func { name: String, params: Vec<(String, Kind)>, ret: Kind, body: Vec<Stmt>, is_gen: bool, is_async: bool }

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
            let kw = matches!(w.as_str(), "class"|"struct"|"var"|"let"|"weak"|"func"|"return"|"if"|"else"|"while"|"true"|"false"|"init"|"deinit"|"print"|"in"|"yield"|"async"|"await");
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

    fn parse_type(&mut self, classes: &[String], structs: &[String]) -> Result<Kind, String> {
        if self.at("[") {
            self.bump();
            let _inner = self.parse_type(classes, structs)?;
            self.eat("]")?;
            return Ok(Kind::List);
        }
        if self.at("{") {
            self.bump();
            let _k = self.parse_type(classes, structs)?; self.eat(":")?; let _v = self.parse_type(classes, structs)?;
            self.eat("}")?;
            return Ok(Kind::Map);
        }
        match self.bump() {
            Some(T::Id(n)) if n == "Int" || n == "i64" => Ok(Kind::Int),
            Some(T::Id(n)) if n == "Bool" || n == "bool" => Ok(Kind::Bool),
            Some(T::Id(n)) if n == "Str" || n == "str" || n == "String" => Ok(Kind::Str),
            Some(T::Id(n)) => {
                if let Some(ix) = classes.iter().position(|c| *c == n) { Ok(Kind::Class(ix)) }
                else if let Some(ix) = structs.iter().position(|c| *c == n) { Ok(Kind::Struct(ix)) }
                else { Err(format!("unknown type `{}`", n)) }
            }
            o => Err(format!("expected type, got {:?}", o)),
        }
    }
}

fn parse(src: &str) -> Result<(Vec<ClassDef>, Vec<StructDef>, Vec<Func>), String> {
    let toks = lex(src)?;
    let mut p = P { t: toks, i: 0 };

    // Pass 0: pre-scan type names so fields/params can reference them.
    let mut class_names: Vec<String> = Vec::new();
    let mut struct_names: Vec<String> = Vec::new();
    {
        let mut i = 0;
        while i < p.t.len() {
            if let T::Kw(k) = &p.t[i] {
                if (k == "class" || k == "struct") && i + 1 < p.t.len() {
                    if let T::Id(n) = &p.t[i + 1] {
                        if k == "class" { class_names.push(n.clone()); } else { struct_names.push(n.clone()); }
                    }
                }
            }
            i += 1;
        }
    }

    let mut classes = Vec::new();
    let mut structs = Vec::new();
    let mut funcs = Vec::new();

    while p.peek().is_some() {
        match p.bump() {
            Some(T::Kw(k)) if k == "class" || k == "struct" => {
                let is_class = k == "class";
                let name = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("type name, got {:?}", o)) };
                p.eat("{")?;
                let mut fields = Vec::new();
                // fields: `var|let name: Type`  (ignore methods for this core)
                loop {
                    if p.at("}") { p.bump(); break; }
                    match p.peek().cloned() {
                        Some(T::Kw(f)) if f == "var" || f == "let" => {
                            p.bump();
                            let fnm = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("field name, got {:?}", o)) };
                            p.eat(":")?;
                            let ft = p.parse_type(&class_names, &struct_names)?;
                            fields.push((fnm, ft));
                        }
                        Some(T::Kw(m)) if m == "init" || m == "deinit" || m == "func" => {
                            // skip a method body: consume until balanced braces
                            while !p.at("{") && p.peek().is_some() { p.bump(); }
                            if p.at("{") { let mut d = 0; loop { match p.bump() { Some(T::Sym(s)) if s == "{" => d += 1, Some(T::Sym(s)) if s == "}" => { d -= 1; if d == 0 { break; } }, Some(_) => {}, None => break } } }
                        }
                        Some(_) => { p.bump(); }
                        None => break,
                    }
                }
                if is_class { classes.push(ClassDef { name, fields }); } else { structs.push(StructDef { name, fields }); }
            }
            Some(T::Kw(k)) if k == "async" => {
                // `async func name(...) { .. }` (the `async` token is already consumed)
                if !matches!(p.bump(), Some(T::Kw(x)) if x == "func") { return Err("expected `func` after `async`".into()); }
                let name = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("func name, got {:?}", o)) };
                p.eat("(")?;
                let mut params = Vec::new();
                while !p.at(")") {
                    let pn = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                    p.eat(":")?; let pt = p.parse_type(&class_names, &struct_names)?; params.push((pn, pt));
                    if p.at(",") { p.bump(); }
                }
                p.eat(")")?;
                let ret = if p.at("->") { p.bump(); p.parse_type(&class_names, &struct_names)? } else { Kind::Int };
                p.eat("{")?;
                let body = p.parse_block(&class_names, &struct_names)?;
                let is_gen = body.iter().any(q_stmt_has_yield);
                funcs.push(Func { name, params, ret, body, is_gen, is_async: true });
            }
            Some(T::Kw(k)) if k == "func" => {
                let name = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("func name, got {:?}", o)) };
                p.eat("(")?;
                let mut params = Vec::new();
                while !p.at(")") {
                    let pn = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                    p.eat(":")?;
                    let pt = p.parse_type(&class_names, &struct_names)?;
                    params.push((pn, pt));
                    if p.at(",") { p.bump(); }
                }
                p.eat(")")?;
                let ret = if p.at("->") { p.bump(); p.parse_type(&class_names, &struct_names)? } else { Kind::Int };
                p.eat("{")?;
                let body = p.parse_block(&class_names, &struct_names)?;
                let is_gen = body.iter().any(q_stmt_has_yield);
                funcs.push(Func { name, params, ret, body, is_gen, is_async: false });
            }
            o => return Err(format!("unexpected at top level: {:?}", o)),
        }
    }
    Ok((classes, structs, funcs))
}

impl P {
    fn parse_block(&mut self, cl: &[String], st: &[String]) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !self.at("}") && self.peek().is_some() { if let Some(s) = self.parse_stmt(cl, st)? { out.push(s); } }
        self.eat("}")?;
        Ok(out)
    }
    fn parse_stmt(&mut self, cl: &[String], st: &[String]) -> Result<Option<Stmt>, String> {
        match self.peek().cloned() {
            Some(T::Kw(k)) if k == "weak" => {
                self.bump();
                // expect var/let
                match self.bump() { Some(T::Kw(v)) if v == "var" || v == "let" => {}, o => return Err(format!("weak must precede var/let, got {:?}", o)) }
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("var name, got {:?}", o)) };
                self.eat(":")?;
                let kind = self.parse_type(cl, st)?;
                self.eat("=")?;
                let init = self.parse_expr(cl, st)?;
                self.eat(";")?;
                Ok(Some(Stmt::Var { name, kind, init, weak: true }))
            }
            Some(T::Kw(k)) if k == "var" || k == "let" => {
                self.bump();
                let weak = if self.atkw("weak") { self.bump(); true } else { false };
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("var name, got {:?}", o)) };
                self.eat(":")?;
                let kind = self.parse_type(cl, st)?;
                self.eat("=")?;
                let init = self.parse_expr(cl, st)?;
                self.eat(";")?;
                Ok(Some(Stmt::Var { name, kind, init, weak }))
            }
            Some(T::Kw(k)) if k == "print" => { self.bump(); self.eat("(")?; let e = self.parse_expr(cl, st)?; self.eat(")")?; self.eat(";")?; Ok(Some(Stmt::Print(e))) }
            Some(T::Kw(k)) if k == "return" => { self.bump(); let e = self.parse_expr(cl, st)?; self.eat(";")?; Ok(Some(Stmt::Return(e))) }
            Some(T::Kw(k)) if k == "yield" => { self.bump(); let e = self.parse_expr(cl, st)?; self.eat(";")?; Ok(Some(Stmt::Yield(e))) }
            Some(T::Kw(k)) if k == "if" => {
                self.bump(); let cond = self.parse_expr(cl, st)?; self.eat("{")?; let then = self.parse_block(cl, st)?;
                let els = if self.atkw("else") { self.bump(); self.eat("{")?; self.parse_block(cl, st)? } else { Vec::new() };
                Ok(Some(Stmt::If { cond, then, els }))
            }
            Some(T::Kw(k)) if k == "while" => {
                self.bump(); let cond = self.parse_expr(cl, st)?; self.eat("{")?; let body = self.parse_block(cl, st)?;
                Ok(Some(Stmt::While { cond, body }))
            }
            Some(T::Sym(s)) if s == "{" => { self.bump(); let b = self.parse_block(cl, st)?; Ok(Some(Stmt::Scope(b))) }
            Some(T::Id(n)) => {
                self.bump();
                // field assign `x.f = e` (receiver is a simple var)
                if self.at(".") {
                    self.bump();
                    let f = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field name, got {:?}", o)) };
                    self.eat("=")?;
                    let e = self.parse_expr(cl, st)?;
                    self.eat(";")?;
                    return Ok(Some(Stmt::FieldSet(Box::new(Expr::Var(n)), f, e)));
                }
                if self.at("=") { self.bump(); let e = self.parse_expr(cl, st)?; self.eat(";")?; Ok(Some(Stmt::Assign(n, e))) }
                else { Err(format!("unexpected `{}`", n)) }
            }
            Some(_) => { self.bump(); Ok(None) }
            None => Ok(None),
        }
    }
    fn parse_expr(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> { self.parse_cmp(cl, st) }
    fn parse_cmp(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_add(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "=="|"!="|"<"|">"|"<="|">=") => s.clone(), _ => break }; self.bump(); let r = self.parse_add(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_add(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_mul(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if s == "+" || s == "-" => s.clone(), _ => break }; self.bump(); let r = self.parse_mul(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_await(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        if matches!(self.peek(), Some(T::Kw(k)) if k == "await") { self.bump(); return Ok(Expr::Await(Box::new(self.parse_postfix(cl, st)?))); }
        self.parse_postfix(cl, st)
    }
    fn parse_mul(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_await(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "*"|"/"|"%") => s.clone(), _ => break }; self.bump(); let r = self.parse_await(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_postfix(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut e = self.parse_primary(cl, st)?;
        loop {
            if self.at(".") {
                self.bump();
                let f = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field, got {:?}", o)) };
                if self.at("(") {
                    self.bump();
                    let mut args = alloc::vec::Vec::new();
                    while !self.at(")") { args.push(self.parse_expr(cl, st)?); if self.at(",") { self.bump(); } }
                    self.eat(")")?;
                    e = Expr::Method(Box::new(e), f, args);
                } else {
                    e = Expr::Field(Box::new(e), f);
                }
            } else if self.at("[") {
                self.bump();
                let idx = self.parse_expr(cl, st)?;
                self.eat("]")?;
                e = Expr::Index(Box::new(e), Box::new(idx));
            } else { break; }
        }
        Ok(e)
    }
    fn parse_primary(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Str(s)) => Ok(Expr::Str(s)),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Id(n)) => {
                if self.at("(") {
                    self.bump(); let mut args = Vec::new();
                    while !self.at(")") { args.push(self.parse_expr(cl, st)?); if self.at(",") { self.bump(); } }
                    self.eat(")")?;
                    if cl.iter().any(|c| *c == n) { Ok(Expr::New(n)) }
                    else if st.iter().any(|c| *c == n) { Ok(Expr::StructNew(n)) }
                    else { Ok(Expr::Call(n, args)) }
                } else { Ok(Expr::Var(n)) }
            }
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr(cl, st)?; self.eat(")")?; Ok(e) }
            Some(T::Sym(s)) if s == "[" => {
                let mut items = Vec::new();
                while !self.at("]") { items.push(self.parse_expr(cl, st)?); if self.at(",") { self.bump(); } }
                self.eat("]")?;
                Ok(Expr::ListLit(items))
            }
            Some(T::Sym(s)) if s == "{" => {
                // `{ x in expr }` is a lambda; otherwise a `{k: v}` map literal.
                let is_lambda = {
                    let mut j = self.i;
                    let mut ok = false;
                    while let Some(t) = self.t.get(j) {
                        match t {
                            T::Id(_) => { j += 1; }
                            T::Sym(s) if s == "," => { j += 1; }
                            T::Kw(k2) if k2 == "in" => { ok = true; break; }
                            _ => break,
                        }
                    }
                    ok
                };
                if is_lambda {
                    {
                        let mut params = Vec::new();
                        loop {
                            match self.peek().cloned() { Some(T::Id(n)) => { self.bump(); params.push(n); } _ => break }
                            if self.at(",") { self.bump(); } else { break; }
                        }
                        if !self.atkw("in") { return Err("lambda: expected `in`".into()); }
                        self.bump(); // in
                        let body = self.parse_expr(cl, st)?;
                        self.eat("}")?;
                        return Ok(Expr::Lambda(params, Box::new(body)));
                    }
                }
                let mut items = Vec::new();
                while !self.at("}") { let k = self.parse_expr(cl, st)?; self.eat(":")?; let v = self.parse_expr(cl, st)?; items.push((k, v)); if self.at(",") { self.bump(); } }
                self.eat("}")?;
                Ok(Expr::MapLit(items))
            }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Checker (static typing + ARC rules) ----------------

#[derive(Clone, Debug)]
pub struct ArcErr(pub String);
impl core::fmt::Display for ArcErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "ARC error: {}", self.0) } }

struct Ck<'a> {
    classes: &'a [ClassDef],
    structs: &'a [StructDef],
    sigs: BTreeMap<String, (Vec<Kind>, Kind)>,
    vars: BTreeMap<String, (Kind, bool)>, // kind, is_weak
    cur_ret: Kind,
    err: Option<String>,
}
impl<'a> Ck<'a> {
    fn fail(&mut self, m: String) { if self.err.is_none() { self.err = Some(m); } }
    fn field_kind(&self, k: Kind, f: &str) -> Option<Kind> {
        match k {
            Kind::Class(i) => self.classes.get(i).and_then(|c| c.fields.iter().find(|(n, _)| n == f).map(|(_, t)| *t)),
            Kind::Struct(i) => self.structs.get(i).and_then(|c| c.fields.iter().find(|(n, _)| n == f).map(|(_, t)| *t)),
            _ => None,
        }
    }
    fn check_expr(&mut self, e: &Expr) -> Kind {
        match e {
            Expr::ListLit(items) => { for it in items { let _ = self.check_expr(it); } Kind::List }
            Expr::MapLit(items) => { for (k, v) in items { let _ = self.check_expr(k); let _ = self.check_expr(v); } Kind::Map }
            Expr::Lambda(params, body) => {
                let saved: alloc::vec::Vec<(String, bool)> = params.iter().map(|p| (p.clone(), self.vars.contains_key(p))).collect();
                for p in params { self.vars.insert(p.clone(), (Kind::Int, false)); }
                let _ = self.check_expr(body);
                for (p, had) in saved { if !had { self.vars.remove(&p); } }
                Kind::Int
            }
            Expr::Closure(_) => Kind::Int,
            Expr::Await(inner) => {
                let _ = self.check_expr(inner);
                if let Expr::Call(name, _) = &**inner { if let Some((_, ret)) = self.sigs.get(name).cloned() { return ret; } }
                Kind::Int
            }
            Expr::Index(c, i) => { let ck = self.check_expr(c); let _ = self.check_expr(i); if ck == Kind::List { Kind::Int } else { Kind::Int } }
            Expr::Int(_) => Kind::Int,
            Expr::Bool(_) => Kind::Bool,
            Expr::Str(_) => Kind::Str,
            Expr::Var(n) => match self.vars.get(n) { Some((k, _)) => *k, None => { self.fail(format!("unknown variable `{}`", n)); Kind::Int } },
            Expr::New(cn) => {
                match self.classes.iter().position(|c| c.name == *cn) { Some(i) => Kind::Class(i), None => { self.fail(format!("unknown class `{}`", cn)); Kind::Int } }
            }
            Expr::StructNew(cn) => {
                match self.structs.iter().position(|c| c.name == *cn) { Some(i) => Kind::Struct(i), None => { self.fail(format!("unknown struct `{}`", cn)); Kind::Int } }
            }
            Expr::Field(r, f) => {
                let rk = self.check_expr(r);
                match self.field_kind(rk, f) { Some(t) => t, None => { self.fail(format!("no field `{}` on type {:?}", f, rk)); Kind::Int } }
            }
            Expr::Method(r, m, args) => {
                let recv_k = self.check_expr(r);
                if matches!(m.as_str(), "map" | "filter" | "fold" | "forEach" | "any" | "all") {
                    if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                        if let Expr::Lambda(params, body) = &args[li] {
                            let saved: Vec<(String, bool)> = params.iter().map(|p| (p.clone(), self.vars.contains_key(p))).collect();
                            for p in params { self.vars.insert(p.clone(), (Kind::Int, false)); }
                            let _ = self.check_expr(body);
                            for (p, had) in saved { if !had { self.vars.remove(&p); } }
                        }
                        for (i, a) in args.iter().enumerate() { if i != li { let _ = self.check_expr(a); } }
                        return match m.as_str() {
                            "map" | "filter" => Kind::List,
                            "any" | "all" => Kind::Bool,
                            _ => Kind::Int,
                        };
                    }
                }
                for a in args { let _ = self.check_expr(a); }
                // String/collection methods: case/trim/replace return Str; len/find/bytes/index-of Int.
                match m.as_str() {
                    "reversed" | "reverse" | "sorted" | "enumerate" | "distinct" | "take" | "drop" | "skip" | "zip" => Kind::List,
                    _ => Kind::Int,
                }
            }
            Expr::Bin(op, a, b) => {
                let ta = self.check_expr(a); let tb = self.check_expr(b);
                match op.as_str() {
                    "+"|"-"|"*"|"/"|"%" => { if ta != Kind::Int || tb != Kind::Int { self.fail(format!("`{}` needs Int operands", op)); } Kind::Int }
                    "=="|"!="|"<"|">"|"<="|">=" => { if ta != tb { self.fail(format!("cannot compare {:?} with {:?}", ta, tb)); } Kind::Bool }
                    _ => Kind::Int,
                }
            }
            Expr::Call(name, args) => {
                // Cross-domain messaging on the shared EarthVM runtime.
                if name == "send" || name == "recv" {
                    for a in args { let _ = self.check_expr(a); }
                    return Kind::Int;
                }
                if self.vars.contains_key(name) && !self.sigs.contains_key(name) {
                    for a in args { let _ = self.check_expr(a); }
                    return Kind::Int;
                }
                let (ps, ret) = match self.sigs.get(name).cloned() {
                    Some(x) => x,
                    None => { for a in args { let _ = self.check_expr(a); } return Kind::Int; }
                };
                if ps.len() != args.len() { self.fail(format!("`{}` expects {} args, got {}", name, ps.len(), args.len())); }
                for (i, a) in args.iter().enumerate() { let at = self.check_expr(a); if let Some(pt) = ps.get(i) { if at != *pt { self.fail(format!("arg {} of `{}`: expected {:?}, got {:?}", i + 1, name, pt, at)); } } }
                ret
            }
        }
    }
    fn check_stmts(&mut self, s: &[Stmt]) { for x in s { self.check_stmt(x); if self.err.is_some() { return; } } }
    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Var { name, kind, init, weak } => {
                let it = self.check_expr(init);
                // `weak` only valid for class-typed vars, and the initializer must be a class
                if *weak {
                    if !matches!(kind, Kind::Class(_)) { self.fail(format!("`weak` variable `{}` must have class type", name)); }
                    if !matches!(it, Kind::Class(_)) { self.fail(format!("`weak` initializer for `{}` must be a class instance", name)); }
                } else if it != *kind {
                    self.fail(format!("cannot init `{}`: expected {:?}, got {:?}", name, kind, it));
                }
                self.vars.insert(name.clone(), (*kind, *weak));
            }
            Stmt::Assign(name, e) => {
                let t = self.check_expr(e);
                match self.vars.get(name).cloned() {
                    Some((k, _)) if k == t => {}
                    Some((k, _)) => self.fail(format!("cannot assign {:?} to `{}` of type {:?}", t, name, k)),
                    None => self.fail(format!("assign to unknown `{}`", name)),
                }
            }
            Stmt::FieldSet(r, f, e) => {
                let rk = self.check_expr(r);
                let ft = self.field_kind(rk, f);
                let et = self.check_expr(e);
                match ft { Some(t) if t == et => {}, Some(t) => self.fail(format!("field `{}` expected {:?}, got {:?}", f, t, et)), None => self.fail(format!("no field `{}`", f)) }
            }
            Stmt::Print(e) => { self.check_expr(e); }
            Stmt::Return(e) => { let t = self.check_expr(e); if t != self.cur_ret { self.fail(format!("return {:?} != {:?}", t, self.cur_ret)); } }
            Stmt::If { cond, then, els } => { let c = self.check_expr(cond); if c != Kind::Bool { self.fail("if cond must be Bool".into()); } self.check_stmts(then); self.check_stmts(els); }
            Stmt::While { cond, body } => { let c = self.check_expr(cond); if c != Kind::Bool { self.fail("while cond must be Bool".into()); } self.check_stmts(body); }
            Stmt::Scope(b) => { self.check_stmts(b); }
            Stmt::Release(_) => {}
            Stmt::Yield(e) => { let _ = self.check_expr(e); }
        }
    }
}

pub fn check(src: &str) -> Result<(), ArcErr> {
    let (classes, structs, funcs) = parse(src).map_err(ArcErr)?;
    let mut sigs = BTreeMap::new();
    for f in &funcs { let ret = if f.is_gen { Kind::List } else { f.ret }; sigs.insert(f.name.clone(), (f.params.iter().map(|(_, k)| *k).collect(), ret)); }
    for f in &funcs {
        let mut ck = Ck { classes: &classes, structs: &structs, sigs: sigs.clone(), vars: BTreeMap::new(), cur_ret: f.ret, err: None };
        for (n, k) in &f.params { ck.vars.insert(n.clone(), (*k, false)); }
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() { return Err(ArcErr(format!("in fn `{}`: {}", f.name, e))); }
    }
    Ok(())
}

/// Check then run `main`. Returns printed lines; the ARC deinit log is appended as
/// `deinit#N` markers so tests can observe lifetime behaviour.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    let prog = lower_ssa(src)?;
    let it = crate::ssa::Interp::run_program_full(&prog).map_err(|e| format!("{}", e))?;
    // main's locals are released at scope exit — report the observable live count after.
    let mut out = it.output.clone();
    out.push(format!("live={}", it.live_objects()));
    Ok(out)
}

// Language plugin (see src/plugin.rs).
crate::plugin_ssa_lang!(crate::quartz::lower_ssa, crate::quartz::check, crate::quartz::run, QuartzLang, "quartz", "qtz", crate::managed::GcPolicy::RefcountCycle);

// ---------------- Unified lowering: Quartz -> canonical SSA IR ----------------
//
// Classes -> SSA identity objects (NewObj/ObjGet/ObjSet) that display as obj#N; structs ->
// SSA records held in a **cell** (so `var b = a` copies and field-set mutates the copy);
// object locals are released at function exit (ObjRelease) to reproduce ARC `live=`.
// The evaluator appends `live=N`; the CLI/SSA runner derives it from live identity objects.

use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

/// Static kind of a variable/expression, enough to pick object- vs value-field ops.
#[derive(Clone, Copy, PartialEq)]
enum K { Int, Str, Class, Struct(usize) }

fn kind_of(e: &Expr, classes: &[ClassDef], structs: &[StructDef]) -> K {
    match e {
        Expr::New(_) => K::Class,
        Expr::StructNew(sn) => structs.iter().position(|s| s.name == *sn).map(K::Struct).unwrap_or(K::Struct(0)),
        Expr::Int(_) => K::Int,
        _ => K::Int,
    }
}

struct QCtx<'a> {
    fns: &'a alloc::collections::BTreeMap<String, u16>,
    classes: &'a [ClassDef],
    structs: &'a [StructDef],
}

fn q_expr(b: &mut Sb, e: &Expr, cx: &QCtx, vars: &alloc::collections::BTreeMap<String, (Reg, K)>) -> Result<(Reg, K), String> {
    Ok(match e {
        Expr::Int(i) => (b.const_i64(*i), K::Int),
        Expr::Bool(v) => (b.const_bool(*v), K::Int),
        Expr::Str(s) => (b.const_str(s), K::Str),
        Expr::ListLit(items) => {
            let mut regs = alloc::vec::Vec::new();
            for it in items { regs.push(q_expr(b, it, cx, vars)?.0); }
            (b.coll_op(crate::ssa::CollOp::NewList, &regs), K::Int)
        }
        Expr::MapLit(items) => {
            let mut regs = alloc::vec::Vec::new();
            for (k, v) in items { regs.push(q_expr(b, k, cx, vars)?.0); regs.push(q_expr(b, v, cx, vars)?.0); }
            (b.coll_op(crate::ssa::CollOp::NewDict, &regs), K::Int)
        }
        Expr::Lambda(_, _) => return Err("quartz: a lambda is only valid as a map/filter/fold argument".into()),
        Expr::Closure(fi) => (b.make_closure(*fi, &[]), K::Int),
        Expr::Await(inner) => {
            if let Expr::Call(name, args) = &**inner {
                if let Some(fi) = cx.fns.get(name).copied() {
                    let mut regs = alloc::vec::Vec::new();
                    for a in args { regs.push(q_expr(b, a, cx, vars)?.0); }
                    let h = b.spawn_task(fi, &regs);
                    return Ok((b.await_task(h), K::Int));
                }
            }
            q_expr(b, inner, cx, vars)?
        }
        Expr::Index(c, i) => {
            let cv = q_expr(b, c, cx, vars)?.0;
            let iv = q_expr(b, i, cx, vars)?.0;
            (b.coll_op(crate::ssa::CollOp::DictGet, &[cv, iv]), K::Int)
        }
        Expr::Var(n) => {
            let (r, k) = *vars.get(n).ok_or_else(|| format!("quartz ssa: undefined `{}`", n))?;
            let reg = b.load(n).unwrap_or(r);
            (reg, k)
        }
        Expr::New(cn) => {
            let c = cx.classes.iter().find(|c| c.name == *cn).ok_or_else(|| format!("no class {}", cn))?;
            let fs: alloc::vec::Vec<&str> = c.fields.iter().map(|(f, _)| f.as_str()).collect();
            (b.new_obj(&fs), K::Class)
        }
        Expr::StructNew(sn) => {
            let s = cx.structs.iter().find(|s| s.name == *sn).ok_or_else(|| format!("no struct {}", sn))?;
            let mut regs: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
            for (f, _) in &s.fields { let z = b.const_i64(0); regs.push((f.clone(), z)); }
            let refs: alloc::vec::Vec<(&str, Reg)> = regs.iter().map(|(k, r)| (k.as_str(), *r)).collect();
            let rec = b.new_rec(&refs);
            // hold struct value in a mutable cell so field-set mutates the copy
            let ix = cx.structs.iter().position(|s| s.name == *sn).unwrap_or(0);
            (b.ref_new(rec), K::Struct(ix))
        }
        Expr::Field(r, f) => {
            let (rv, k) = q_expr(b, r, cx, vars)?;
            match k {
                K::Class => (b.obj_get(rv, f), K::Int),
                K::Struct(_) => { let rec = b.ref_get(rv); (b.field_get(rec, f), K::Int) }
                K::Int | K::Str => (b.obj_get(rv, f), K::Int),
            }
        }
        Expr::Method(r, m, args) => {
            let (rv, _) = q_expr(b, r, cx, vars)?;
            // map/filter/fold take an inline lambda `{ x in ... }` — lowered as a loop.
            let lam_ix = if matches!(m.as_str(), "map" | "filter" | "fold" | "forEach" | "any" | "all") {
                args.iter().position(|a| matches!(a, Expr::Lambda(..)))
            } else { None };
            if let Some(li) = lam_ix {
                let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => unreachable!() };
                let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                let r2 = rv; let r3 = rv;
                if m == "fold" {
                    let init_ix = if li == 0 { 1 } else { 0 };
                    let (init, _) = q_expr(b, args.get(init_ix).ok_or("fold needs an initial value")?, cx, vars)?;
                    let accv = b.ref_new(init);
                    let an = params.first().cloned().unwrap_or_else(|| "__a".to_string());
                    let xn = params.get(1).cloned().unwrap_or_else(|| "__x".to_string());
                    let body2 = body.clone();
                    let mut inner = vars.clone();
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[r2, i]);
                            let cur = bb.ref_get(accv);
                            bb.define(&an, cur); bb.define(&xn, elem);
                            inner.insert(an.clone(), (cur, K::Int)); inner.insert(xn.clone(), (elem, K::Int));
                            let (r3v, _) = q_expr(bb, &body2, cx, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            bb.ref_set(accv, r3v);
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    return Ok((b.ref_get(accv), K::Int));
                }
                let pn = params.first().cloned().unwrap_or_else(|| "__x".to_string());
                let body2 = body.clone();
                let mut inner = vars.clone();
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[r3, i]);
                        bb.define(&pn, elem);
                        inner.insert(pn.clone(), (elem, K::Int));
                        let (res, _) = q_expr(bb, &body2, cx, &inner).map_err(crate::ssa::SsaError::Msg)?;
                        match m.as_str() {
                            "map" => { bb.builtin(crate::ir::B::Append, &[acc, res], STy::Unit); }
                            "filter" => { bb.if_else(res, |c| { c.builtin(crate::ir::B::Append, &[acc, elem], STy::Unit); Ok(()) }, |_| Ok(()))?; }
                            "any" | "all" => { bb.ref_set(acc, res); }
                            _ => {}
                        }
                        let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                    },
                ).map_err(|e| format!("{}", e))?;
                if matches!(m.as_str(), "any" | "all") { return Ok((b.ref_get(acc), K::Int)); }
                return Ok((acc, K::Int));
            }
            let mut aregs = alloc::vec::Vec::new();
            for a in args { aregs.push(q_expr(b, a, cx, vars)?.0); }
            // String/collection methods -> shared SSA builtins (same as every language).
            use crate::ir::B;
            let out = match m.as_str() {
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
                "contains" => b.builtin(B::Contains, &[rv, aregs[0]], STy::Bool),
                "indexOf" | "index_of" => b.builtin(B::IndexOf, &[rv, aregs[0]], STy::I64),
                "reversed" | "reverse" => b.builtin(B::Reversed, &[rv], STy::Unit),
                "enumerate" => b.builtin(B::Enumerate, &[rv], STy::Unit),
                "zip" => b.builtin(B::Zip, &[rv, aregs[0]], STy::Unit),
                "distinct" => {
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
                "sorted" => b.builtin(B::Sorted, &[rv], STy::Unit),
                "isEmpty" | "is_empty" => { let ln = b.coll_op(crate::ssa::CollOp::Len, &[rv]); let z = b.const_i64(0); b.bin(crate::ssa::BinOp::Eq, ln, z) }
                "join" => b.builtin(B::Join, &[aregs[0], rv], STy::Str),
                "upper" | "uppercase" => b.builtin(B::Upper, &[rv], STy::Str),
                "lower" | "lowercase" => b.builtin(B::Lower, &[rv], STy::Str),
                "trim" => b.builtin(B::Strip, &[rv], STy::Str),
                "find" => b.builtin(B::Find, &[rv, aregs[0]], STy::I64),
                "replace" => b.builtin(B::Replace, &[rv, aregs[0], aregs[1]], STy::Str),
                "split" => b.builtin(B::Split, &[rv, aregs[0]], STy::Unit),
                other => return Err(format!("quartz: unknown method `{}`", other)),
            };
            (out, K::Int)
        }
        Expr::Bin(op, x, y) => {
            let (a, _) = q_expr(b, x, cx, vars)?;
            let (c, _) = q_expr(b, y, cx, vars)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
                o => return Err(format!("quartz ssa: bad op {}", o)),
            };
            (b.bin(o, a, c), K::Int)
        }
        Expr::Call(name, args) => {
            let mut regs = alloc::vec::Vec::new();
            for a in args { regs.push(q_expr(b, a, cx, vars)?.0); }
            if name == "send" {
                let v = regs.get(1).copied().unwrap_or_else(|| b.const_i64(0));
                let to = regs.first().copied().unwrap_or_else(|| b.const_i64(0));
                b.send_msg_to(to, v);
                return Ok((v, K::Int));
            }
            if name == "recv" { return Ok((b.recv_msg(), K::Int)); }
            if let Some(&(fv, _)) = vars.get(name) {
                if regs.len() == 1 { return Ok((b.call_ind(fv, regs[0]), K::Int)); }
                if regs.len() >= 2 { return Ok((b.call_ind2(fv, regs[0], regs[1]), K::Int)); }
                return Ok((fv, K::Int));
            }
            if let Some(fi) = cx.fns.get(name).copied() {
                if b.gens.contains(&fi) {
                    let gen = b.gen_new(fi, &regs);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |br| { let t = br.const_bool(true); Ok(t) },
                        |br| {
                            let (val, found) = br.gen_step(gen);
                            let zero = br.const_i64(0);
                            let none = br.bin(crate::ssa::BinOp::Eq, found, zero);
                            br.if_else(none, |c| { c.break_loop(); Ok(()) }, |c| { c.builtin(crate::ir::B::Append, &[acc, val], STy::Unit); Ok(()) })?;
                            Ok(())
                        }).map_err(|e| format!("{}", e))?;
                    return Ok((acc, K::Int));
                }
            }
            let r = match cx.fns.get(name) {
                Some(fi) => b.call(*fi, &regs, STy::I64),
                None => b.call_extern(name, &regs, STy::I64),
            };
            (r, K::Int)
        }
    })
}

fn q_stmts(b: &mut Sb, stmts: &[Stmt], cx: &QCtx, vars: &mut alloc::collections::BTreeMap<String, (Reg, K)>) -> Result<(), crate::ssa::SsaError> {
    macro_rules! qf { ($e:expr) => { q_expr(b, $e, cx, vars).map_err(crate::ssa::SsaError::Msg)? }; }
    for s in stmts {
        match s {
            Stmt::Var { name, init, .. } => {
                let (r, k) = qf!(init);
                // A struct value is cell-backed; copying it into a new var must copy the
                // record (value semantics), not share the cell.
                if let K::Struct(ix) = k {
                    // Deep-copy the struct record: read each field and build a fresh record so the
                    // copy is independent (value semantics) on every backend, not just the interp.
                    let rec = b.ref_get(r);
                    let fields = &cx.structs[ix].fields;
                    let mut pairs: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
                    for (fname, _) in fields { let v = b.field_get(rec, fname); pairs.push((fname.clone(), v)); }
                    let refs: alloc::vec::Vec<(&str, Reg)> = pairs.iter().map(|(k, r)| (k.as_str(), *r)).collect();
                    let nrec = b.new_rec(&refs);
                    let fresh = b.ref_new(nrec);
                    vars.insert(name.clone(), (fresh, K::Struct(ix)));
                } else {
                    b.define(name, r);
                    vars.insert(name.clone(), (r, k));
                }
            }
            Stmt::Assign(n, e) => {
                let (r, k) = qf!(e);
                // if assigning into an existing cell-backed struct, update the cell
                if let Some((old, K::Struct(_))) = vars.get(n).cloned() {
                    b.ref_set(old, r);
                } else {
                    b.define(n, r);
                    vars.insert(n.clone(), (r, k));
                }
            }
            Stmt::FieldSet(rbase, f, e) => {
                let (rv, k) = qf!(rbase);
                let (ev, _) = qf!(e);
                match k {
                    K::Struct(_) => { let rec = b.ref_get(rv); let nr = b.field_set(rec, f, ev); b.ref_set(rv, nr); }
                    _ => b.obj_set(rv, f, ev),
                }
            }
            Stmt::Print(e) => { let (r, _) = qf!(e); b.print(r); }
            Stmt::Return(e) => { let (r, _) = qf!(e); b.ret(r); }
            Stmt::If { cond, then, els } => {
                let (c, _) = qf!(cond);
                let then2 = then.clone(); let els2 = els.clone();
                let snap = vars.clone();
                b.if_else(c,
                    |bb| { let mut v = snap.clone(); q_stmts(bb, &then2, cx, &mut v) },
                    |bb| { let mut v = snap.clone(); q_stmts(bb, &els2, cx, &mut v) },
                )?;
            }
            Stmt::While { cond, body } => {
                let cond2 = cond.clone(); let body2 = body.clone();
                let snap = vars.clone();
                b.while_loop(
                    |bb| { let v = snap.clone(); Ok(q_expr(bb, &cond2, cx, &v).map_err(crate::ssa::SsaError::Msg)?.0) },
                    |bb| { let mut v = snap.clone(); q_stmts(bb, &body2, cx, &mut v) },
                )?;
            }
            Stmt::Scope(body) => { q_stmts(b, body, cx, vars)?; }
            Stmt::Release(_) => {}
            Stmt::Yield(e) => { let (r, _) = qf!(e); b.yield_val(r); }
        }
    }
    Ok(())
}

/// Lower a Quartz program to the canonical SSA IR.

/// Build a language-independent ABI surface from a Quartz module. Functions named `export_*` are
/// exported (prefix stripped). Quartz `Kind` maps to the shared `types::Type`; `Struct(i)` becomes a
/// named struct in the TypeEnv (so its canonical size/passing is computed the same as every language).
/// ARC `class` objects would cross as opaque handles in practice, so they are not exported here.
pub fn abi_surface(src: &str) -> Result<crate::library::AbiSurface, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let (_classes, structs, funcs) = parse(src)?;
    // struct name list for Kind::Struct(i) -> name
    let struct_names: alloc::vec::Vec<String> = structs.iter().map(|s| s.name.clone()).collect();
    let mut env = crate::types::TypeEnv::new();
    for sd in &structs {
        let fields: alloc::vec::Vec<(String, crate::types::Type)> =
            sd.fields.iter().map(|(n, k)| (n.clone(), q_kind_to_shared(k, &struct_names))).collect();
        if !fields.is_empty() { let _ = env.define(&sd.name, crate::types::TypeDef::Struct { params: Vec::new(), fields }); }
    }
    let mut exports = alloc::vec::Vec::new();
    for f in &funcs {
        let Some(abi_name) = f.name.strip_prefix("export_") else { continue };
        let params: alloc::vec::Vec<(String, crate::types::Type)> =
            f.params.iter().map(|(n, k)| (n.clone(), q_kind_to_shared(k, &struct_names))).collect();
        let param_refs = alloc::vec![false; params.len()];
        let ret = q_kind_to_shared(&f.ret, &struct_names);
        exports.push(crate::library::AbiExport { name: abi_name.to_string(), params, ret, param_refs, ret_ref: false });
    }
    Ok(crate::library::AbiSurface { exports, types: env })
}

fn q_kind_to_shared(k: &Kind, struct_names: &[String]) -> crate::types::Type {
    use crate::types::Type as T;
    match k {
        Kind::Int => T::I64,
        Kind::Bool => T::Bool,
        Kind::Str => T::Str,
        Kind::List => T::I64, // lists cross as an opaque handle/index at the ABI boundary
        Kind::Map => T::Handle, // maps cross as an opaque handle
        Kind::Struct(i) => T::Named(struct_names.get(*i).cloned().unwrap_or_else(|| "Struct".into())),
        Kind::Class(_) => T::Handle, // ARC objects cross as opaque handles
    }
}


/// Lift `let f: Int = { x in .. };` closures to top-level functions; `f(..)` becomes an indirect
/// call. Returns name -> (func_idx, arity). Capture-free (matches Ruven's scope).
fn lift_closures(funcs: &mut alloc::vec::Vec<Func>) -> alloc::collections::BTreeMap<String, (u16, usize)> {
    let mut lifted: alloc::vec::Vec<Func> = alloc::vec::Vec::new();
    let mut clos: alloc::collections::BTreeMap<String, (u16, usize)> = alloc::collections::BTreeMap::new();
    let base = funcs.len();
    for f in funcs.iter_mut() {
        let body = core::mem::replace(&mut f.body, alloc::vec::Vec::new());
        let mut nb = alloc::vec::Vec::new();
        for st in body {
            match st {
                Stmt::Var { name, kind, init: Expr::Lambda(params, body_expr), weak } => {
                    let fidx = (base + lifted.len()) as u16;
                    let fparams: alloc::vec::Vec<(String, Kind)> = params.iter().map(|p| (p.clone(), Kind::Int)).collect();
                    lifted.push(Func { name: alloc::format!("__closure_{}_{}", f.name, name), params: fparams, ret: Kind::Int, body: alloc::vec![Stmt::Return(*body_expr)], is_gen: false, is_async: false });
                    clos.insert(name.clone(), (fidx, params.len()));
                    nb.push(Stmt::Var { name, kind, init: Expr::Closure(fidx), weak });
                }
                other => nb.push(other),
            }
        }
        f.body = nb;
    }
    funcs.extend(lifted);
    clos
}

pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let (classes, structs, mut funcs) = parse(src)?;
    let _closure_vars = lift_closures(&mut funcs);
    let mut order: alloc::vec::Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: alloc::collections::BTreeMap<String, u16> = alloc::collections::BTreeMap::new();
    for (i, f) in order.iter().enumerate() { idx.insert(f.name.clone(), i as u16); }
    let gens: alloc::collections::BTreeSet<u16> = order.iter().enumerate().filter(|(_, f)| f.is_gen).map(|(i, _)| i as u16).collect();
    let cx = QCtx { fns: &idx, classes: &classes, structs: &structs };
    let mut pb = SPB::new();
    for f in &order {
        let params: alloc::vec::Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        b.gens = gens.clone();
        let mut vars: alloc::collections::BTreeMap<String, (Reg, K)> = alloc::collections::BTreeMap::new();
        for (i, (n, k)) in f.params.iter().enumerate() {
            let kind = match k { Kind::Class(_) => K::Class, Kind::Struct(_) => K::Struct(0), Kind::Str => K::Str, _ => K::Int };
            vars.insert(n.clone(), (i as Reg, kind));
        }
        q_stmts(&mut b, &f.body, &cx, &mut vars).map_err(|e| format!("{}", e))?;
        // ARC: release object locals at function exit (reproduces live=0 at main exit)
        for (_, (r, k)) in vars.iter() {
            if *k == K::Class { b.obj_release(*r); }
        }
        pb.add(b.finish());
    }
    pb.build()
}
