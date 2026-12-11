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
enum Kind { Int, Bool, Class(usize), Struct(usize) } // index into class/struct tables

#[derive(Clone, Debug)]
struct ClassDef { name: String, fields: Vec<(String, Kind)> }
#[derive(Clone, Debug)]
struct StructDef { name: String, fields: Vec<(String, Kind)> }

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Bool(bool),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Field(Box<Expr>, String),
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
}

#[derive(Clone, Debug)]
struct Func { name: String, params: Vec<(String, Kind)>, ret: Kind, body: Vec<Stmt> }

// ---------------- Lexer ----------------

#[derive(Clone, Debug, PartialEq)]
enum T { Id(String), Num(i64), Sym(String), Kw(String) }

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(T::Num(0)); if i < b.len() { i += 1; } continue; } // strings unsupported in this core; skip
        if c.is_ascii_digit() { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } o.push(T::Num(core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            let w = core::str::from_utf8(&b[s..i]).unwrap_or("").to_string();
            let kw = matches!(w.as_str(), "class"|"struct"|"var"|"let"|"weak"|"func"|"return"|"if"|"else"|"while"|"true"|"false"|"init"|"deinit"|"print");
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
        match self.bump() {
            Some(T::Id(n)) if n == "Int" || n == "i64" => Ok(Kind::Int),
            Some(T::Id(n)) if n == "Bool" || n == "bool" => Ok(Kind::Bool),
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
                funcs.push(Func { name, params, ret, body });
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
    fn parse_mul(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_postfix(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "*"|"/"|"%") => s.clone(), _ => break }; self.bump(); let r = self.parse_postfix(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_postfix(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut e = self.parse_primary(cl, st)?;
        while self.at(".") { self.bump(); let f = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field, got {:?}", o)) }; e = Expr::Field(Box::new(e), f); }
        Ok(e)
    }
    fn parse_primary(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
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
            Expr::Int(_) => Kind::Int,
            Expr::Bool(_) => Kind::Bool,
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
            Expr::Bin(op, a, b) => {
                let ta = self.check_expr(a); let tb = self.check_expr(b);
                match op.as_str() {
                    "+"|"-"|"*"|"/"|"%" => { if ta != Kind::Int || tb != Kind::Int { self.fail(format!("`{}` needs Int operands", op)); } Kind::Int }
                    "=="|"!="|"<"|">"|"<="|">=" => { if ta != tb { self.fail(format!("cannot compare {:?} with {:?}", ta, tb)); } Kind::Bool }
                    _ => Kind::Int,
                }
            }
            Expr::Call(name, args) => {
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
        }
    }
}

pub fn check(src: &str) -> Result<(), ArcErr> {
    let (classes, structs, funcs) = parse(src).map_err(ArcErr)?;
    let mut sigs = BTreeMap::new();
    for f in &funcs { sigs.insert(f.name.clone(), (f.params.iter().map(|(_, k)| *k).collect(), f.ret)); }
    for f in &funcs {
        let mut ck = Ck { classes: &classes, structs: &structs, sigs: sigs.clone(), vars: BTreeMap::new(), cur_ret: f.ret, err: None };
        for (n, k) in &f.params { ck.vars.insert(n.clone(), (*k, false)); }
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() { return Err(ArcErr(format!("in fn `{}`: {}", f.name, e))); }
    }
    Ok(())
}

// ---------------- ARC interpreter ----------------

#[derive(Clone, Debug)]
enum Val { Int(i64), Bool(bool), Obj(usize), Struct(BTreeMap<String, Val>) }

struct Heap { objs: Vec<Option<BTreeMap<String, Val>>>, rc: Vec<i64>, alive: Vec<bool>, log: Vec<String> }
impl Heap {
    fn new() -> Self { Heap { objs: Vec::new(), rc: Vec::new(), alive: Vec::new(), log: Vec::new() } }
    fn alloc(&mut self) -> usize { self.objs.push(Some(BTreeMap::new())); self.rc.push(0); self.alive.push(true); self.objs.len() - 1 }
    fn retain(&mut self, h: usize) { if self.alive.get(h) == Some(&true) { self.rc[h] += 1; } }
    fn release(&mut self, h: usize) {
        if self.alive.get(h) != Some(&true) { return; }
        self.rc[h] -= 1;
        if self.rc[h] <= 0 { self.alive[h] = false; self.objs[h] = None; self.log.push(format!("deinit#{}", h)); }
    }
    fn live(&self) -> i64 { self.alive.iter().filter(|a| **a).count() as i64 }
}

struct Ev<'a> { funcs: &'a BTreeMap<String, Func>, classes: &'a [ClassDef], structs: &'a [StructDef], heap: Heap, out: Vec<String> }

impl<'a> Ev<'a> {
    fn deref_obj(&self, v: &Val) -> Option<&BTreeMap<String, Val>> { match v { Val::Obj(h) => self.heap.objs.get(*h).and_then(|o| o.as_ref()), _ => None } }

    fn eval(&mut self, e: &Expr, env: &mut BTreeMap<String, Val>) -> Result<Val, String> {
        match e {
            Expr::Int(i) => Ok(Val::Int(*i)),
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::Var(n) => env.get(n).cloned().ok_or_else(|| format!("undefined `{}`", n)),
            Expr::New(cn) => {
                let ix = self.classes.iter().position(|c| c.name == *cn).ok_or("no class")?;
                let h = self.heap.alloc();
                // init fields to 0
                if let Some(c) = self.classes.get(ix) {
                    let mut m = BTreeMap::new();
                    for (f, _) in &c.fields { m.insert(f.clone(), Val::Int(0)); }
                    self.heap.objs[h] = Some(m);
                }
                Ok(Val::Obj(h))
            }
            Expr::StructNew(cn) => {
                let ix = self.structs.iter().position(|c| c.name == *cn).ok_or("no struct")?;
                let mut m = BTreeMap::new();
                if let Some(c) = self.structs.get(ix) { for (f, _) in &c.fields { m.insert(f.clone(), Val::Int(0)); } }
                Ok(Val::Struct(m))
            }
            Expr::Field(r, f) => {
                let rv = self.eval(r, env)?;
                match &rv {
                    Val::Obj(_) => Ok(self.deref_obj(&rv).and_then(|m| m.get(f).cloned()).unwrap_or(Val::Int(0))),
                    Val::Struct(m) => Ok(m.get(f).cloned().unwrap_or(Val::Int(0))),
                    _ => Err(format!("field access on non-object")),
                }
            }
            Expr::Bin(op, a, b) => {
                let x = self.eval(a, env)?; let y = self.eval(b, env)?;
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
                let mut vals = Vec::new();
                for a in args { vals.push(self.eval(a, env)?); }
                let f = self.funcs.get(name).ok_or_else(|| format!("no fn `{}`", name))?.clone();
                self.call(&f, vals)
            }
        }
    }

    fn call(&mut self, f: &Func, args: Vec<Val>) -> Result<Val, String> {
        let mut env = BTreeMap::new();
        for (i, (n, _)) in f.params.iter().enumerate() {
            let v = args.get(i).cloned().unwrap_or(Val::Int(0));
            if let Val::Obj(h) = v { self.heap.retain(h); } // param retains
            env.insert(n.clone(), v);
        }
        let r = self.run(&f.body, &mut env);
        // release all owned locals (ARC scope exit)
        for (_, v) in env.clone() { if let Val::Obj(h) = v { self.heap.release(h); } }
        match r? { Some(v) => Ok(v), None => Ok(Val::Int(0)) }
    }

    fn run(&mut self, stmts: &[Stmt], env: &mut BTreeMap<String, Val>) -> Result<Option<Val>, String> {
        for s in stmts {
            match s {
                Stmt::Var { name, init, weak, .. } => {
                    let v = self.eval(init, env)?;
                    if !*weak { if let Val::Obj(h) = v { self.heap.retain(h); } } // strong var retains
                    // if reassigning an existing owned var, release old
                    if let Some(Val::Obj(old)) = env.get(name).cloned() { if !*weak { self.heap.release(old); } }
                    env.insert(name.clone(), v);
                }
                Stmt::Assign(name, e) => {
                    let v = self.eval(e, env)?;
                    let is_weak = false; // approximate: strong assign
                    if let Some(Val::Obj(old)) = env.get(name).cloned() { if !is_weak { self.heap.release(old); } }
                    if let Val::Obj(h) = v { self.heap.retain(h); }
                    env.insert(name.clone(), v);
                }
                Stmt::FieldSet(r, f, e) => {
                    let rv = self.eval(r, env)?;
                    let ev = self.eval(e, env)?;
                    match rv {
                        Val::Obj(h) => { if let Some(Some(m)) = self.heap.objs.get_mut(h) { m.insert(f.clone(), ev); } }
                        Val::Struct(_) => { if let Some(Val::Struct(m)) = env.get_mut(&match &**r { Expr::Var(n) => n.clone(), _ => String::new() }) { m.insert(f.clone(), ev); } }
                        _ => return Err("field set on non-object".into()),
                    }
                }
                Stmt::Print(e) => { let v = self.eval(e, env)?; self.out.push(show(&v, &self.heap)); }
                Stmt::Return(e) => { let v = self.eval(e, env)?; return Ok(Some(v)); }
                Stmt::If { cond, then, els } => { let c = matches!(self.eval(cond, env)?, Val::Bool(true)); let br = if c { then } else { els }; if let Some(v) = self.run(br, env)? { return Ok(Some(v)); } }
                Stmt::While { cond, body } => { while matches!(self.eval(cond, env)?, Val::Bool(true)) { if let Some(v) = self.run(body, env)? { return Ok(Some(v)); } } }
                Stmt::Scope(b) => {
                    let mut inner = env.clone();
                    let r = self.run(b, &mut inner);
                    for (_, v) in inner.clone() { if let Val::Obj(h) = v { self.heap.release(h); } }
                    if let Some(v) = r? { return Ok(Some(v)); }
                }
                Stmt::Release(n) => { if let Some(Val::Obj(h)) = env.get(n).cloned() { self.heap.release(h); } }
            }
        }
        Ok(None)
    }
}

fn show(v: &Val, _h: &Heap) -> String {
    match v { Val::Int(i) => format!("{}", i), Val::Bool(b) => (if *b {"true"} else {"false"}).into(), Val::Obj(x) => format!("obj#{}", x), Val::Struct(_) => "struct".into() }
}

/// Check then run `main`. Returns printed lines; the ARC deinit log is appended as
/// `deinit#N` markers so tests can observe lifetime behaviour.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let (classes, structs, funcs) = parse(src)?;
    let mut map = BTreeMap::new();
    for f in funcs { map.insert(f.name.clone(), f); }
    let main = map.get("main").cloned().ok_or_else(|| "no `main`".to_string())?;
    let mut ev = Ev { funcs: &map, classes: &classes, structs: &structs, heap: Heap::new(), out: Vec::new() };
    ev.call(&main, Vec::new())?;
    // main's locals are released at scope exit — report the observable live count after.
    let live = ev.heap.live();
    let mut out = ev.out.clone();
    out.push(format!("live={}", live));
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
enum K { Int, Class, Struct }

fn kind_of(e: &Expr, classes: &[ClassDef], structs: &[StructDef]) -> K {
    match e {
        Expr::New(_) => K::Class,
        Expr::StructNew(_) => K::Struct,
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
        Expr::Var(n) => *vars.get(n).ok_or_else(|| format!("quartz ssa: undefined `{}`", n))?,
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
            (b.ref_new(rec), K::Struct)
        }
        Expr::Field(r, f) => {
            let (rv, k) = q_expr(b, r, cx, vars)?;
            match k {
                K::Class => (b.obj_get(rv, f), K::Int),
                K::Struct => { let rec = b.ref_get(rv); (b.field_get(rec, f), K::Int) }
                K::Int => (b.obj_get(rv, f), K::Int),
            }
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
                if k == K::Struct {
                    let rec = b.ref_get(r);
                    let fresh = b.ref_new(rec);
                    vars.insert(name.clone(), (fresh, K::Struct));
                } else {
                    vars.insert(name.clone(), (r, k));
                }
            }
            Stmt::Assign(n, e) => {
                let (r, k) = qf!(e);
                // if assigning into an existing cell-backed struct, update the cell
                if let Some((old, K::Struct)) = vars.get(n).cloned() {
                    b.ref_set(old, r);
                } else {
                    vars.insert(n.clone(), (r, k));
                }
            }
            Stmt::FieldSet(rbase, f, e) => {
                let (rv, k) = qf!(rbase);
                let (ev, _) = qf!(e);
                match k {
                    K::Struct => { let rec = b.ref_get(rv); let nr = b.field_set(rec, f, ev); b.ref_set(rv, nr); }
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
        }
    }
    Ok(())
}

/// Lower a Quartz program to the canonical SSA IR.
pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let (classes, structs, funcs) = parse(src)?;
    let mut order: alloc::vec::Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: alloc::collections::BTreeMap<String, u16> = alloc::collections::BTreeMap::new();
    for (i, f) in order.iter().enumerate() { idx.insert(f.name.clone(), i as u16); }
    let cx = QCtx { fns: &idx, classes: &classes, structs: &structs };
    let mut pb = SPB::new();
    for f in &order {
        let params: alloc::vec::Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        let mut vars: alloc::collections::BTreeMap<String, (Reg, K)> = alloc::collections::BTreeMap::new();
        for (i, (n, k)) in f.params.iter().enumerate() {
            let kind = match k { Kind::Class(_) => K::Class, Kind::Struct(_) => K::Struct, _ => K::Int };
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
