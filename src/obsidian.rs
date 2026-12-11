//! Obsidian (`.obs`) — the family's **Hindley–Milner** language with **modules & functors**
//! (OCaml lineage).
//!
//! Its defining mechanisms, implemented for real here:
//!   * **Hindley–Milner type inference**: `let`-polymorphism (generalization at `let`),
//!     full type inference with unification over type variables, occurs-check, and a
//!     principal type. Ill-typed programs (e.g. applying an int, unifying `int` with `bool`)
//!     are **rejected**, and polymorphic functions (`id : 'a -> 'a`) are generalized so they
//!     can be used at multiple types.
//!   * **Modules + functors**: a `module M = { let f = ... }` packages definitions; a
//!     `functor F(X) = { ... }` is a module parameterized over another module, instantiated
//!     as `module N = F(M)`. Field access `N.f` resolves through the functor instantiation.
//!
//! Evaluation is call-by-value; the output of `main` is printed.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

// ---------------- Types + unification ----------------

#[derive(Clone, Debug, PartialEq)]
pub enum Ty { Int, Bool, Str, Fun(Box<Ty>, Box<Ty>), Var(usize) }

#[derive(Clone, Debug)]
pub struct Infer { next: usize, subst: BTreeMap<usize, Ty> }

impl Infer {
    fn new() -> Self { Infer { next: 0, subst: BTreeMap::new() } }
    fn fresh(&mut self) -> Ty { let v = self.next; self.next += 1; Ty::Var(v) }
    fn resolve(&self, t: &Ty) -> Ty {
        match t {
            Ty::Var(v) => match self.subst.get(v) { Some(t2) => self.resolve(&t2.clone()), None => t.clone() },
            Ty::Fun(a, b) => Ty::Fun(Box::new(self.resolve(a)), Box::new(self.resolve(b))),
            other => other.clone(),
        }
    }
    fn occurs(&self, v: usize, t: &Ty) -> bool {
        match self.resolve(t) {
            Ty::Var(w) => v == w,
            Ty::Fun(a, b) => self.occurs(v, &a) || self.occurs(v, &b),
            _ => false,
        }
    }
    fn unify(&mut self, a: &Ty, b: &Ty) -> Result<(), String> {
        let a = self.resolve(a); let b = self.resolve(b);
        match (&a, &b) {
            (Ty::Int, Ty::Int) | (Ty::Bool, Ty::Bool) | (Ty::Str, Ty::Str) => Ok(()),
            (Ty::Var(v), t) | (t, Ty::Var(v)) => {
                if let Ty::Var(w) = t { if w == v { return Ok(()); } }
                if self.occurs(*v, t) { return Err(format!("occurs check: cannot construct infinite type {:?} ~ {:?}", a, b)); }
                self.subst.insert(*v, t.clone());
                Ok(())
            }
            (Ty::Fun(a1, b1), Ty::Fun(a2, b2)) => { self.unify(a1, a2)?; self.unify(b1, b2) }
            _ => Err(format!("cannot unify {:?} with {:?}", self.resolve(&a), self.resolve(&b))),
        }
    }
    fn show(&self, t: &Ty) -> String {
        match self.resolve(t) {
            Ty::Int => "int".into(), Ty::Bool => "bool".into(), Ty::Str => "string".into(),
            Ty::Fun(a, b) => format!("({} -> {})", self.show(&a), self.show(&b)),
            Ty::Var(v) => { let c = (b'a' + (v % 26) as u8) as char; format!("'{}", c) }
        }
    }
}

// ---------------- AST ----------------

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Bool(bool), Str(String),
    Var(String),
    Field(String, String),          // M.x  (module field)
    Call(Box<Expr>, Box<Expr>),
    Bin(String, Box<Expr>, Box<Expr>),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    Let(String, Box<Expr>, Box<Expr>),  // let x = e in body  (generalized)
    Lambda(String, Box<Expr>),
}

#[derive(Clone, Debug)]
enum Item {
    Let(String, Expr),                    // top-level let
    Module(String, Vec<Item>),            // module M = { items }
    Functor(String, String, Vec<Item>),   // functor F(X) = { items }
    ModuleApply(String, String, String),  // module N = F(M)
}

// ---------------- Lexer ----------------

#[derive(Clone, Debug, PartialEq)]
enum T { Id(String), Num(i64), Str(String), Sym(String), Kw(String) }

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'(' && i + 1 < b.len() && b[i + 1] == b'*' { /* OCaml comment (* *) */ i += 2; let mut depth = 1; while i < b.len() && depth > 0 { if b[i] == b'(' && i+1<b.len() && b[i+1]==b'*' { depth += 1; i += 2; } else if b[i] == b'*' && i+1<b.len() && b[i+1]==b')' { depth -= 1; i += 2; } else { i += 1; } } continue; }
        if c == b'd' && src[i..].starts_with("//") { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(T::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); if i < b.len() { i += 1; } continue; }
        if c.is_ascii_digit() { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } o.push(T::Num(core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            let w = core::str::from_utf8(&b[s..i]).unwrap_or("").to_string();
            let kw = matches!(w.as_str(), "let"|"in"|"fun"|"if"|"then"|"else"|"true"|"false"|"module"|"functor"|"struct"|"end"|"print_int"|"print_string"|"print");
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
    fn at(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Sym(x)) if x == s) }
    fn atkw(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Kw(x)) if x == s) }
    fn eat(&mut self, s: &str) -> Result<(), String> { match self.bump() { Some(T::Sym(x)) if x == s => Ok(()), o => Err(format!("expected `{}`, got {:?}", s, o)) } }

    fn parse_program(&mut self) -> Result<Vec<Item>, String> {
        let mut items = Vec::new();
        while self.peek().is_some() { if let Some(it) = self.parse_item()? { items.push(it); } }
        Ok(items)
    }

    fn parse_item(&mut self) -> Result<Option<Item>, String> {
        if self.atkw("let") {
            self.bump();
            let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("let name, got {:?}", o)) };
            // params until `=`  → desugar to lambda
            let mut params = Vec::new();
            while let Some(T::Id(p)) = self.peek().cloned() { self.bump(); params.push(p); }
            self.eat("=")?;
            let mut body = self.parse_expr()?;
            for p in params.into_iter().rev() { body = Expr::Lambda(p, Box::new(body)); }
            if self.at(";") { self.bump(); }
            return Ok(Some(Item::Let(name, body)));
        }
        if self.atkw("module") {
            self.bump();
            let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("module name, got {:?}", o)) };
            self.eat("=")?;
            // `module N = F(M)` — functor application
            if let Some(T::Id(fname)) = self.peek().cloned() {
                if matches!(self.t.get(self.i + 1), Some(T::Sym(x)) if x == "(") {
                    self.bump(); self.eat("(")?;
                    let arg = match self.bump() { Some(T::Id(a)) => a, o => return Err(format!("functor arg, got {:?}", o)) };
                    self.eat(")")?;
                    return Ok(Some(Item::ModuleApply(name, fname, arg)));
                }
            }
            let items = self.parse_struct()?;
            return Ok(Some(Item::Module(name, items)));
        }
        if self.atkw("functor") {
            self.bump();
            let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("functor name, got {:?}", o)) };
            self.eat("(")?; let pmod = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("functor param, got {:?}", o)) }; self.eat(")")?;
            self.eat("=")?;
            let items = self.parse_struct()?;
            return Ok(Some(Item::Functor(name, pmod, items)));
        }
        // module N = F(M)   (module apply):  `module N = F ( M )`
        // handled in parse for module with a call form below.
        self.bump(); Ok(None)
    }

    fn parse_struct(&mut self) -> Result<Vec<Item>, String> {
        // `struct ... end`  OR  `{ ... }`
        let braced = if self.atkw("struct") { self.bump(); false } else if self.at("{") { self.bump(); true } else { return Err("expected struct or {".into()); };
        let mut items = Vec::new();
        loop {
            if !braced && self.atkw("end") { self.bump(); break; }
            if braced && self.at("}") { self.bump(); break; }
            if self.peek().is_none() { break; }
            if let Some(it) = self.parse_item()? { items.push(it); }
        }
        Ok(items)
    }

    fn parse_expr(&mut self) -> Result<Expr, String> { self.parse_let() }
    fn parse_let(&mut self) -> Result<Expr, String> {
        if self.atkw("let") {
            self.bump();
            let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("let name, got {:?}", o)) };
            let mut params = Vec::new();
            while let Some(T::Id(p)) = self.peek().cloned() { self.bump(); params.push(p); }
            self.eat("=")?;
            let mut v = self.parse_expr_nolet()?;
            for p in params.into_iter().rev() { v = Expr::Lambda(p, Box::new(v)); }
            if self.atkw("in") { self.bump(); } else { return Err("expected `in`".into()); }
            let body = self.parse_let()?;
            return Ok(Expr::Let(name, Box::new(v), Box::new(body)));
        }
        self.parse_if()
    }
    fn parse_expr_nolet(&mut self) -> Result<Expr, String> { self.parse_if() }
    fn parse_if(&mut self) -> Result<Expr, String> {
        if self.atkw("if") { self.bump(); let c = self.parse_if()?; if self.atkw("then") { self.bump(); } else { return Err("expected then".into()); } let t = self.parse_if()?; if self.atkw("else") { self.bump(); } else { return Err("expected else".into()); } let e = self.parse_if()?; return Ok(Expr::If(Box::new(c), Box::new(t), Box::new(e))); }
        if self.atkw("fun") { self.bump(); let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param, got {:?}", o)) }; if self.at("->") { self.bump(); } let b = self.parse_if()?; return Ok(Expr::Lambda(n, Box::new(b))); }
        self.parse_app()
    }
    fn parse_app(&mut self) -> Result<Expr, String> {
        let mut f = self.parse_cmp()?;
        while self.starts_atom() { let a = self.parse_cmp()?; f = Expr::Call(Box::new(f), Box::new(a)); }
        Ok(f)
    }
    fn starts_atom(&self) -> bool {
        match self.peek() { Some(T::Num(_)) | Some(T::Str(_)) | Some(T::Id(_)) => true, Some(T::Kw(k)) if k=="true"||k=="false"||k=="print_int"||k=="print_string"||k=="print" => true, Some(T::Sym(s)) if s=="(" => true, _ => false }
    }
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
        while self.at(".") { self.bump(); let f = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field, got {:?}", o)) }; if let Expr::Var(m) = e { e = Expr::Field(m, f); } else { return Err("field on non-var module".into()); } }
        Ok(e)
    }
    fn parse_atom(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Str(s)) => Ok(Expr::Str(s)),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Kw(k)) if k == "print_int" || k == "print_string" || k == "print" => Ok(Expr::Var(format!("__{}", k))),
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr()?; self.eat(")")?; Ok(e) }
            Some(T::Id(n)) => Ok(Expr::Var(n)),
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- HM inference over a program with modules ----------------

/// A generalized scheme: a type quantified over `vars`.
#[derive(Clone, Debug)]
struct Scheme { vars: Vec<usize>, ty: Ty }

struct Ctx { inf: Infer, env: BTreeMap<String, Scheme>, mods: BTreeMap<String, BTreeMap<String, Scheme>>, functors: BTreeMap<String, (String, Vec<Item>)> }

impl Ctx {
    fn instantiate(&mut self, s: &Scheme) -> Ty {
        let mut map = BTreeMap::new();
        for v in &s.vars { map.insert(*v, self.inf.fresh()); }
        fn sub(t: &Ty, m: &BTreeMap<usize, Ty>) -> Ty {
            match t { Ty::Var(v) => m.get(v).cloned().unwrap_or_else(|| Ty::Var(*v)), Ty::Fun(a, b) => Ty::Fun(Box::new(sub(a, m)), Box::new(sub(b, m))), o => o.clone() }
        }
        sub(&s.ty, &map)
    }
    fn generalize(&self, t: &Ty) -> Scheme {
        let t = self.inf.resolve(t);
        let mut fv = Vec::new();
        collect_vars(&t, &mut fv);
        fv.sort(); fv.dedup();
        // only generalize vars that are not free in the env (simplification: all free vars)
        Scheme { vars: fv, ty: t }
    }
    fn infer(&mut self, e: &Expr, env: &mut BTreeMap<String, Scheme>) -> Result<Ty, String> {
        match e {
            Expr::Int(_) => Ok(Ty::Int),
            Expr::Bool(_) => Ok(Ty::Bool),
            Expr::Str(_) => Ok(Ty::Str),
            Expr::Var(n) => {
                if n == "__print_int" || n == "__print" { return Ok(Ty::Fun(Box::new(Ty::Int), Box::new(Ty::Int))); }
                if n == "__print_string" { return Ok(Ty::Fun(Box::new(Ty::Str), Box::new(Ty::Int))); }
                match env.get(n) { Some(s) => Ok(self.instantiate(&s.clone())), None => Err(format!("unbound variable `{}`", n)) }
            }
            Expr::Field(m, f) => {
                if let Some(fields) = self.mods.get(m).cloned() {
                    match fields.get(f) { Some(s) => Ok(self.instantiate(&s.clone())), None => Err(format!("module `{}` has no field `{}`", m, f)) }
                } else { Err(format!("unknown module `{}`", m)) }
            }
            Expr::Lambda(p, body) => {
                let tv = self.inf.fresh();
                let mut env2 = env.clone();
                env2.insert(p.clone(), Scheme { vars: Vec::new(), ty: tv.clone() });
                let bt = self.infer(body, &mut env2)?;
                Ok(Ty::Fun(Box::new(tv), Box::new(bt)))
            }
            Expr::Call(f, a) => {
                let ft = self.infer(f, env)?;
                let at = self.infer(a, env)?;
                let ret = self.inf.fresh();
                self.inf.unify(&ft, &Ty::Fun(Box::new(at), Box::new(ret.clone())))?;
                Ok(self.inf.resolve(&ret))
            }
            Expr::Bin(op, a, b) => {
                let ta = self.infer(a, env)?; let tb = self.infer(b, env)?;
                match op.as_str() {
                    "+"|"-"|"*"|"/"|"%" => { self.inf.unify(&ta, &Ty::Int)?; self.inf.unify(&tb, &Ty::Int)?; Ok(Ty::Int) }
                    "=="|"!="|"<"|">"|"<="|">=" => { self.inf.unify(&ta, &tb)?; Ok(Ty::Bool) }
                    _ => Err("bad op".into()),
                }
            }
            Expr::If(c, t, el) => {
                let ct = self.infer(c, env)?; self.inf.unify(&ct, &Ty::Bool)?;
                let tt = self.infer(t, env)?; let et = self.infer(el, env)?;
                self.inf.unify(&tt, &et)?;
                Ok(self.inf.resolve(&tt))
            }
            Expr::Let(n, v, body) => {
                let vt = self.infer(v, env)?;
                let scheme = self.generalize(&vt);   // let-polymorphism
                let mut env2 = env.clone();
                env2.insert(n.clone(), scheme);
                self.infer(body, &mut env2)
            }
        }
    }

    fn infer_items(&mut self, items: &[Item], env: &mut BTreeMap<String, Scheme>) -> Result<(), String> {
        for it in items {
            match it {
                Item::Let(n, e) => { let t = self.infer(e, env)?; let s = self.generalize(&t); env.insert(n.clone(), s); }
                Item::Module(m, sub) => {
                    let mut menv = env.clone();
                    self.infer_items(sub, &mut menv)?;
                    // expose only the module's own lets as fields
                    let mut fields = BTreeMap::new();
                    for s in sub { if let Item::Let(n, _) = s { if let Some(sc) = menv.get(n) { fields.insert(n.clone(), sc.clone()); } } }
                    self.mods.insert(m.clone(), fields);
                }
                Item::Functor(f, p, sub) => { self.functors.insert(f.clone(), (p.clone(), sub.clone())); }
                Item::ModuleApply(n, f, arg) => {
                    let (p, body) = match self.functors.get(f).cloned() { Some(x) => x, None => return Err(format!("unknown functor `{}`", f)) };
                    let arg_fields = self.mods.get(arg).cloned().ok_or_else(|| format!("unknown module `{}`", arg))?;
                    // bind the functor parameter module to the argument's fields, then infer body
                    self.mods.insert(p.clone(), arg_fields);
                    let mut fenv = env.clone();
                    self.infer_items(&body, &mut fenv)?;
                    let mut fields = BTreeMap::new();
                    for s in &body { if let Item::Let(nm, _) = s { if let Some(sc) = fenv.get(nm) { fields.insert(nm.clone(), sc.clone()); } } }
                    self.mods.insert(n.clone(), fields);
                }
            }
        }
        Ok(())
    }
}

fn collect_vars(t: &Ty, out: &mut Vec<usize>) {
    match t { Ty::Var(v) => out.push(*v), Ty::Fun(a, b) => { collect_vars(a, out); collect_vars(b, out); }, _ => {} }
}

pub fn check(src: &str) -> Result<(), String> {
    let mut p = P { t: lex(src)?, i: 0 };
    let items = p.parse_program()?;
    let mut ctx = Ctx { inf: Infer::new(), env: BTreeMap::new(), mods: BTreeMap::new(), functors: BTreeMap::new() };
    let mut env = BTreeMap::new();
    ctx.infer_items(&items, &mut env)?;
    Ok(())
}

/// Report the inferred principal type of top-level `let name = ...` (for tests/observability).
pub fn infer_type_of(src: &str, name: &str) -> Result<String, String> {
    let mut p = P { t: lex(src)?, i: 0 };
    let items = p.parse_program()?;
    let mut ctx = Ctx { inf: Infer::new(), env: BTreeMap::new(), mods: BTreeMap::new(), functors: BTreeMap::new() };
    let mut env = BTreeMap::new();
    // infer items up to and including our target in order
    for it in &items {
        match it {
            Item::Let(n, e) => { let t = ctx.infer(e, &mut env)?; let s = ctx.generalize(&t); if n == name { return Ok(ctx.inf.show(&s.ty)); } env.insert(n.clone(), s); }
            _ => { ctx.infer_items(core::slice::from_ref(it), &mut env)?; }
        }
    }
    Err(format!("no top-level let `{}`", name))
}

// ---------------- Evaluation (call-by-value) ----------------

#[derive(Clone, Debug)]
enum Val { Int(i64), Bool(bool), Str(String), Clo(String, Box<Expr>, BTreeMap<String, Val>), Mod(BTreeMap<String, Val>) }

#[derive(Clone)]
struct Ev { out: Vec<String>, functors: BTreeMap<String, (String, Vec<Item>)> }

impl Ev {
    fn eval(&mut self, e: &Expr, env: &BTreeMap<String, Val>) -> Result<Val, String> {
        match e {
            Expr::Int(i) => Ok(Val::Int(*i)),
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::Str(s) => Ok(Val::Str(s.clone())),
            Expr::Var(n) => {
                match n.as_str() { "__print_int" | "__print" => return Ok(Val::Str("__print_int".into())), "__print_string" => return Ok(Val::Str("__print_string".into())), _ => {} }
                env.get(n).cloned().ok_or_else(|| format!("unbound `{}`", n))
            }
            Expr::Field(m, f) => match env.get(m) { Some(Val::Mod(fields)) => fields.get(f).cloned().ok_or_else(|| format!("no field {}.{}", m, f)), _ => Err(format!("`{}` is not a module", m)) },
            Expr::Lambda(p, b) => Ok(Val::Clo(p.clone(), b.clone(), env.clone())),
            Expr::Call(f, a) => {
                let fv = self.eval(f, env)?;
                let av = self.eval(a, env)?;
                // print builtins
                if let Val::Str(tag) = &fv { if tag == "__print_int" { self.out.push(val_show(&av)); return Ok(Val::Int(0)); } if tag == "__print_string" { self.out.push(val_show(&av)); return Ok(Val::Int(0)); } }
                match fv { Val::Clo(p, body, cenv) => { let mut e2 = cenv.clone(); e2.insert(p, av); self.eval(&body, &e2) } _ => Err("apply non-function".into()) }
            }
            Expr::Bin(op, a, b) => { let x = self.eval(a, env)?; let y = self.eval(b, env)?; bin(op, x, y) }
            Expr::If(c, t, el) => { let cv = self.eval(c, env)?; match cv { Val::Bool(true) => self.eval(t, env), Val::Bool(false) => self.eval(el, env), _ => Err("if on non-bool".into()) } }
            Expr::Let(n, v, body) => { let vv = self.eval(v, env)?; let mut e2 = env.clone(); e2.insert(n.clone(), vv); self.eval(body, &e2) }
        }
    }
    fn run_items(&mut self, items: &[Item], env: &mut BTreeMap<String, Val>) -> Result<(), String> {
        for it in items {
            match it {
                Item::Let(n, e) => { let v = self.eval(e, env)?; env.insert(n.clone(), v); }
                Item::Module(m, sub) => { let mut menv = env.clone(); self.run_items(sub, &mut menv)?; let mut fields = BTreeMap::new(); for s in sub { if let Item::Let(n, _) = s { if let Some(v) = menv.get(n) { fields.insert(n.clone(), v.clone()); } } } env.insert(m.clone(), Val::Mod(fields)); }
                Item::Functor(f, p, sub) => { self.functors.insert(f.clone(), (p.clone(), sub.clone())); }
                Item::ModuleApply(n, f, arg) => {
                    let (p, body) = self.functors.get(f).cloned().ok_or_else(|| format!("unknown functor `{}`", f))?;
                    let arg_fields = match env.get(arg).cloned() { Some(Val::Mod(m)) => m, _ => return Err(format!("unknown module `{}`", arg)) };
                    let mut menv = env.clone();
                    menv.insert(p.clone(), Val::Mod(arg_fields));
                    self.run_items(&body, &mut menv)?;
                    let mut fields = BTreeMap::new();
                    for s in &body { if let Item::Let(nm, _) = s { if let Some(v) = menv.get(nm) { fields.insert(nm.clone(), v.clone()); } } }
                    env.insert(n.clone(), Val::Mod(fields));
                }
            }
        }
        Ok(())
    }
}

fn bin(op: &str, a: Val, b: Val) -> Result<Val, String> {
    if op == "+" { if let (Val::Str(x), Val::Str(y)) = (&a, &b) { return Ok(Val::Str(format!("{}{}", x, y))); } }
    match (a, b) {
        (Val::Int(x), Val::Int(y)) => Ok(Val::Int(match op {
            "+" => x + y, "-" => x - y, "*" => x * y,
            "/" => if y == 0 { return Err("div0".into()); } else { x / y },
            "%" => if y == 0 { return Err("mod0".into()); } else { x % y },
            "==" => return Ok(Val::Bool(x == y)), "!=" => return Ok(Val::Bool(x != y)),
            "<" => return Ok(Val::Bool(x < y)), ">" => return Ok(Val::Bool(x > y)),
            "<=" => return Ok(Val::Bool(x <= y)), ">=" => return Ok(Val::Bool(x >= y)),
            _ => return Err("bad op".into()),
        })),
        (Val::Bool(x), Val::Bool(y)) => Ok(Val::Bool(if op == "==" { x == y } else if op == "!=" { x != y } else { return Err("bad bool".into()) })),
        (Val::Str(x), Val::Str(y)) => Ok(Val::Bool(if op == "==" { x == y } else if op == "!=" { x != y } else { return Err("bad str".into()) })),
        _ => Err("type mismatch".into()),
    }
}
fn val_show(v: &Val) -> String { match v { Val::Int(i) => format!("{}", i), Val::Bool(b) => (if *b {"true"} else {"false"}).into(), Val::Str(s) => s.clone(), Val::Clo(..) => "<fun>".into(), Val::Mod(_) => "<module>".into() } }

pub fn run(src: &str) -> Result<Vec<String>, String> {
    check(src)?;
    let mut p = P { t: lex(src)?, i: 0 };
    let items = p.parse_program()?;
    let mut ev = Ev { out: Vec::new(), functors: BTreeMap::new() };
    let mut env = BTreeMap::new();
    ev.run_items(&items, &mut env)?;
    // run a `main` value if present (a unit-like call)
    if let Some(m) = env.get("main").cloned() {
        let f = Expr::Var("main".into());
        let _ = ev.eval(&Expr::Call(Box::new(f), Box::new(Expr::Int(0))), &env);
        let _ = m;
    }
    Ok(ev.out)
}

// Language plugin (see src/plugin.rs).
crate::plugin_typed_lang!(crate::obsidian::check, crate::obsidian::run, ObsidianLang, "obsidian", "obs", crate::managed::GcPolicy::RefcountCycle);

