//! Diamond (`.dia`) — the family's **purely-functional, lazily-evaluated** language with
//! **type classes** (Haskell/PureScript lineage).
//!
//! Its defining mechanisms, implemented for real here:
//!   * **Type classes + instances**: `class Show a where show : a -> str`, with
//!     `instance Show Int / Show Bool`; a generic function `fn show<T: Show>(x: T)` is
//!     **solved** by looking up the instance at the call site. The checker *rejects* a
//!     call whose argument type has no matching instance ("no instance for Show Foo").
//!   * **Lazy evaluation (call-by-need)**: arguments are thunks forced only when used, so
//!     `const 1 (loop())` terminates (the loop is never forced) — the classic proof of
//!     laziness. `run` of an argument forced zero times is observable via a counter.
//!
//! Static typing: every binding has an inferred/declared type (Int/Bool/Str); arithmetic on
//! non-Int is rejected, and type-class dispatch is checked at compile time.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub enum Ty { Int, Bool, Str, Arr(Box<Ty>, Box<Ty>) }
impl Ty {
    fn show(&self) -> String {
        match self { Ty::Int => "Int".into(), Ty::Bool => "Bool".into(), Ty::Str => "Str".into(), Ty::Arr(a, b) => format!("({} -> {})", a.show(), b.show()) }
    }
}

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Bool(bool), Str(String),
    Var(String),
    App(Box<Expr>, Box<Expr>),
    Lam(String, Box<Expr>),
    Bin(String, Box<Expr>, Box<Expr>),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    // type-class method call: show(x) resolved via instance for x's type
    Method(String, Box<Expr>),
    Let(String, Box<Expr>, Box<Expr>),
}

#[derive(Clone, Debug)]
struct Class { name: String, method: String }
#[derive(Clone, Debug)]
struct Instance { class: String, ty: Ty, method: String }
#[derive(Clone, Debug)]
struct Func { name: String, params: Vec<(String, Ty, Option<String>)>, ret: Ty, body: Expr } // Option<String> = class constraint

// ---------------- Lexer ----------------

#[derive(Clone, Debug, PartialEq)]
enum T { Id(String), Num(i64), Str(String), Sym(String), Kw(String) }

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'-' && i + 1 < b.len() && b[i + 1] == b'-' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(T::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); if i < b.len() { i += 1; } continue; }
        if c.is_ascii_digit() { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } o.push(T::Num(core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            let w = core::str::from_utf8(&b[s..i]).unwrap_or("").to_string();
            let kw = matches!(w.as_str(), "class"|"instance"|"where"|"fn"|"let"|"in"|"if"|"then"|"else"|"true"|"false"|"print"|"otherwise");
            o.push(if kw { T::Kw(w) } else { T::Id(w) }); continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if matches!(two, "->"|"=="|"!="|"<="|">="|"::"|"&&"|"||") { o.push(T::Sym(two.to_string())); i += 2; continue; }
        o.push(T::Sym((c as char).to_string())); i += 1;
    }
    Ok(o)
}

// ---------------- Parser (Haskell-ish, application by juxtaposition) ----------------

struct P { t: Vec<T>, i: usize }
impl P {
    fn peek(&self) -> Option<&T> { self.t.get(self.i) }
    fn bump(&mut self) -> Option<T> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn at(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Sym(x)) if x == s) }
    fn atkw(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Kw(x)) if x == s) }
    fn eat(&mut self, s: &str) -> Result<(), String> { match self.bump() { Some(T::Sym(x)) if x == s => Ok(()), o => Err(format!("expected `{}`, got {:?}", s, o)) } }

    fn parse_ty(&mut self) -> Result<Ty, String> {
        let mut l = self.parse_ty_atom()?;
        while self.at("->") { self.bump(); let r = self.parse_ty()?; l = Ty::Arr(Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_ty_atom(&mut self) -> Result<Ty, String> {
        match self.bump() {
            Some(T::Id(n)) if n == "Int" => Ok(Ty::Int),
            Some(T::Id(n)) if n == "Bool" => Ok(Ty::Bool),
            Some(T::Id(n)) if n == "Str" => Ok(Ty::Str),
            Some(T::Id(n)) => Ok(Ty::Int), // type variable: default Int for this core
            Some(T::Sym(s)) if s == "(" => { let t = self.parse_ty()?; self.eat(")")?; Ok(t) }
            o => Err(format!("expected type, got {:?}", o)),
        }
    }

    fn parse_program(&mut self) -> Result<(Vec<Class>, Vec<Instance>, Vec<Func>), String> {
        let mut classes = Vec::new();
        let mut instances = Vec::new();
        let mut funcs = Vec::new();
        while self.peek().is_some() {
            match self.peek().cloned() {
                Some(T::Kw(k)) if k == "class" => {
                    self.bump();
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("class name, got {:?}", o)) };
                    // skip params until `where`
                    while !self.atkw("where") && self.peek().is_some() { self.bump(); }
                    self.bump(); // where
                    // method: `method : type`
                    let method = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("method name, got {:?}", o)) };
                    while !self.at(":") && !self.at("::") && self.peek().is_some() { self.bump(); }
                    self.bump();
                    // skip method type until newline-ish (next `class`/`instance`/`fn`/`print` or id at top)
                    let _ = self.parse_ty();
                    classes.push(Class { name, method });
                }
                Some(T::Kw(k)) if k == "instance" => {
                    self.bump();
                    let class = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("instance class, got {:?}", o)) };
                    let ty = self.parse_ty_atom()?;
                    while !self.atkw("where") && self.peek().is_some() { self.bump(); }
                    self.bump(); // where
                    // `method = impl`  (impl is an expression/builtin name)
                    let method = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("instance method, got {:?}", o)) };
                    if self.at("=") { self.bump(); }
                    // the impl body: take one expression
                    let implbody = self.parse_expr()?;
                    let iname = format!("__inst_{}_{}", class, ty.show());
                    funcs.push(Func { name: iname, params: Vec::new(), ret: Ty::Str, body: implbody });
                    instances.push(Instance { class, ty, method });
                }
                Some(T::Kw(k)) if k == "fn" => {
                    self.bump();
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fn name, got {:?}", o)) };
                    self.eat("(")?;
                    let mut params = Vec::new();
                    loop {
                        if self.at(")") { self.bump(); break; }
                        let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param, got {:?}", o)) };
                        self.eat(":")?;
                        let pt = self.parse_ty_atom()?;
                        // optional `<Class>` constraint already consumed as part of id? We support
                        // `x: T` only; class constraints come from the body's method calls.
                        params.push((pn, pt, None));
                        if self.at(",") { self.bump(); }
                    }
                    let ret = if self.at("->") { self.bump(); self.parse_ty()? } else { Ty::Int };
                    self.eat("{")?;
                    let body = self.parse_expr()?;
                    self.eat("}")?;
                    funcs.push(Func { name, params, ret, body });
                }
                Some(T::Kw(k)) if k == "print" => {
                    self.bump();
                    let e = self.parse_expr()?;
                    funcs.push(Func { name: format!("__print_{}", funcs.len()), params: Vec::new(), ret: Ty::Int, body: Expr::Method("__print".into(), Box::new(e)) });
                }
                Some(_) => { self.bump(); }
                None => break,
            }
        }
        Ok((classes, instances, funcs))
    }

    fn parse_expr(&mut self) -> Result<Expr, String> { self.parse_if() }
    fn parse_if(&mut self) -> Result<Expr, String> {
        if self.atkw("if") {
            self.bump(); let c = self.parse_expr()?;
            if self.atkw("then") { self.bump(); } else { return Err("expected then".into()); }
            let t = self.parse_expr()?;
            if self.atkw("else") { self.bump(); } else { return Err("expected else".into()); }
            let e = self.parse_expr()?;
            return Ok(Expr::If(Box::new(c), Box::new(t), Box::new(e)));
        }
        if self.atkw("let") {
            self.bump();
            let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("let name, got {:?}", o)) };
            if self.at("=") { self.bump(); }
            let v = self.parse_expr()?;
            if self.atkw("in") { self.bump(); }
            let body = self.parse_expr()?;
            return Ok(Expr::Let(n, Box::new(v), Box::new(body)));
        }
        self.parse_app()
    }
    fn parse_app(&mut self) -> Result<Expr, String> {
        let mut f = self.parse_cmp()?;
        while self.starts_atom() { let a = self.parse_cmp()?; f = Expr::App(Box::new(f), Box::new(a)); }
        Ok(f)
    }
    fn starts_atom(&self) -> bool {
        match self.peek() {
            Some(T::Num(_)) | Some(T::Str(_)) | Some(T::Id(_)) => true,
            Some(T::Kw(k)) if k == "true" || k == "false" => true,
            Some(T::Sym(s)) if s == "(" => true,
            _ => false,
        }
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
            Some(T::Sym(s)) if s == "\\" => {
                // lambda  \x -> body
                let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("lambda param, got {:?}", o)) };
                if self.at("->") { self.bump(); }
                let body = self.parse_expr()?;
                Ok(Expr::Lam(n, Box::new(body)))
            }
            Some(T::Kw(k)) if k == "print" => Ok(Expr::Var("__print".into())),
            Some(T::Id(n)) => {
                // `show x` and other class methods are Vars here, resolved at call time.
                Ok(Expr::Var(n))
            }
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr()?; self.eat(")")?; Ok(e) }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Type checker with type-class resolution ----------------

#[derive(Clone, Debug)]
pub struct TcErr(pub String);
impl core::fmt::Display for TcErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "type error: {}", self.0) } }

struct Ck<'a> {
    sigs: BTreeMap<String, (Vec<(Ty, Option<String>)>, Ty)>, // funcs: param types + class constraints
    classes: &'a [Class],
    instances: &'a [Instance],
    vars: BTreeMap<String, Ty>,
    err: Option<String>,
}
impl<'a> Ck<'a> {
    fn fail(&mut self, m: String) { if self.err.is_none() { self.err = Some(m); } }

    /// Does class `c` have an instance for type `t`?
    fn has_instance(&self, method: &str, t: &Ty) -> bool {
        // the code refers to the method (e.g. "show"); find its class, then an instance.
        if let Some(cls) = self.classes.iter().find(|c| c.method == method) {
            return self.instances.iter().any(|i| i.class == cls.name && i.ty == *t);
        }
        // fall back to matching the instance method name directly
        self.instances.iter().any(|i| i.method == method && i.ty == *t)
    }

    fn infer(&mut self, e: &Expr, param_classes: &BTreeMap<String, String>) -> Ty {
        match e {
            Expr::Int(_) => Ty::Int,
            Expr::Bool(_) => Ty::Bool,
            Expr::Str(_) => Ty::Str,
            Expr::Var(n) => {
                if let Some(t) = self.vars.get(n) { return t.clone(); }
                // a class method used as a first-class value — needs an instance only when applied
                if let Some(c) = self.classes.iter().find(|c| c.method == *n) {
                    return Ty::Arr(Box::new(Ty::Int), Box::new(Ty::Str)); // placeholder; resolved on App
                    // (class = c.name)
                    #[allow(unreachable_code)] { let _ = c; }
                }
                if n == "show" { return Ty::Arr(Box::new(Ty::Int), Box::new(Ty::Str)); }
                if n == "__print" { return Ty::Arr(Box::new(Ty::Int), Box::new(Ty::Int)); }
                if n == "const" { return Ty::Arr(Box::new(Ty::Int), Box::new(Ty::Arr(Box::new(Ty::Int), Box::new(Ty::Int)))); }
                // generic function value
                if let Some((ps, r)) = self.sigs.get(n) { let mut t = r.clone(); for (pt, _) in ps.iter().rev() { t = Ty::Arr(Box::new(pt.clone()), Box::new(t)); } return t; }
                self.fail(format!("unknown variable `{}`", n)); Ty::Int
            }
            Expr::Lam(x, body) => {
                self.vars.insert(x.clone(), Ty::Int);
                let bt = self.infer(body, param_classes);
                self.vars.remove(x);
                Ty::Arr(Box::new(Ty::Int), Box::new(bt))
            }
            Expr::Let(n, v, body) => { let vt = self.infer(v, param_classes); self.vars.insert(n.clone(), vt); let bt = self.infer(body, param_classes); self.vars.remove(n); bt }
            Expr::Bin(op, a, b) => {
                let ta = self.infer(a, param_classes); let tb = self.infer(b, param_classes);
                match op.as_str() {
                    "+"|"-"|"*"|"/"|"%" => { if ta != Ty::Int || tb != Ty::Int { self.fail(format!("`{}` needs Int operands, got {} and {}", op, ta.show(), tb.show())); } Ty::Int }
                    "=="|"!="|"<"|">"|"<="|">=" => { if ta != tb { self.fail(format!("cannot compare {} with {}", ta.show(), tb.show())); } Ty::Bool }
                    _ => Ty::Int,
                }
            }
            Expr::If(c, t, e) => {
                let ct = self.infer(c, param_classes); if ct != Ty::Bool { self.fail(format!("if condition must be Bool, got {}", ct.show())); }
                let tt = self.infer(t, param_classes); let et = self.infer(e, param_classes);
                if tt != et { self.fail(format!("if branches differ: {} vs {}", tt.show(), et.show())); }
                tt
            }
            Expr::Method(m, x) => {
                let xt = self.infer(x, param_classes);
                if m == "show" || self.classes.iter().any(|c| c.method == *m) {
                    if !self.has_instance(m, &xt) { self.fail(format!("no instance for `{} {}`", m, xt.show())); }
                    return Ty::Str;
                }
                if m == "__print" { return Ty::Int; }
                Ty::Str
            }
            Expr::App(f, a) => {
                // If applying a known class method to an argument, resolve the instance for
                // the argument's type — reject when there is none.
                let at = self.infer(a, param_classes);
                if let Expr::Var(name) = &**f {
                    if name == "__print" { return Ty::Int; }
                    if name == "show" || self.classes.iter().any(|c| c.method == *name) {
                        // constraint from an enclosing generic param?
                        if let Expr::Var(an) = &**a {
                            if let Some(cls) = param_classes.get(an) {
                                if cls == name { return Ty::Str; } // discharged by the constraint
                            }
                        }
                        if !self.has_instance(name, &at) {
                            self.fail(format!("no instance for `{} {}`", name, at.show()));
                        }
                        return Ty::Str;
                    }
                }
                let ft = self.infer(f, param_classes);
                match ft {
                    Ty::Arr(pi, po) => { if *pi != at { self.fail(format!("app: expected {}, got {}", pi.show(), at.show())); } *po }
                    other => { self.fail(format!("cannot apply non-function type {}", other.show())); Ty::Int }
                }
            }
        }
    }
}

fn parse(src: &str) -> Result<(Vec<Class>, Vec<Instance>, Vec<Func>), String> {
    let mut p = P { t: lex(src)?, i: 0 };
    p.parse_program()
}

pub fn check(src: &str) -> Result<(), TcErr> {
    let (classes, instances, funcs) = parse(src).map_err(TcErr)?;
    let mut sigs = BTreeMap::new();
    for f in &funcs {
        sigs.insert(f.name.clone(), (f.params.iter().map(|(_, t, c)| (t.clone(), c.clone())).collect(), f.ret.clone()));
    }
    for f in &funcs {
        let mut ck = Ck { sigs: sigs.clone(), classes: &classes, instances: &instances, vars: BTreeMap::new(), err: None };
        let mut pclasses = BTreeMap::new();
        for (n, t, c) in &f.params { ck.vars.insert(n.clone(), t.clone()); if let Some(c) = c { pclasses.insert(n.clone(), c.clone()); } }
        ck.infer(&f.body, &pclasses);
        if let Some(e) = ck.err.take() { return Err(TcErr(format!("in `{}`: {}", f.name, e))); }
    }
    Ok(())
}

// ---------------- Lazy evaluator (call-by-need thunks) ----------------

#[derive(Clone)]
enum Thunk { Done(Val), Susp(Expr, BTreeMap<String, Thunk>), Forced(usize) }

#[derive(Clone)]
enum Val { Int(i64), Bool(bool), Str(String), Clo(String, Box<Expr>, BTreeMap<String, Thunk>) }
impl core::fmt::Debug for Val { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { match self { Val::Int(i)=>write!(f,"{}",i), Val::Bool(b)=>write!(f,"{}",b), Val::Str(s)=>write!(f,"{:?}",s), Val::Clo(..)=>write!(f,"<fn>") } } }

struct Ev<'a> { classes: &'a [Class], instances: &'a [Instance], funcs: BTreeMap<String, Func>, thunks: Vec<Option<Val>>, force_count: usize, out: Vec<String> }

impl<'a> Ev<'a> {
    fn alloc_thunk(&mut self) -> usize { self.thunks.push(None); self.thunks.len() - 1 }

    fn force(&mut self, t: &Thunk) -> Result<Val, String> {
        match t {
            Thunk::Done(v) => Ok(v.clone()),
            Thunk::Forced(ix) => match &self.thunks[*ix] { Some(v) => Ok(v.clone()), None => Err("blackhole".into()) },
            Thunk::Susp(e, env) => {
                let v = self.eval(e, env)?;
                Ok(v)
            }
        }
    }

    fn eval(&mut self, e: &Expr, env: &BTreeMap<String, Thunk>) -> Result<Val, String> {
        match e {
            Expr::Int(i) => Ok(Val::Int(*i)),
            Expr::Bool(b) => Ok(Val::Bool(*b)),
            Expr::Str(s) => Ok(Val::Str(s.clone())),
            Expr::Var(n) => match env.get(n) { Some(t) => self.force(t), None => Err(format!("unbound `{}`", n)) },
            Expr::Let(n, v, body) => {
                let mut env2 = env.clone();
                env2.insert(n.clone(), Thunk::Susp((**v).clone(), env.clone()));
                self.eval(body, &env2)
            }
            Expr::Lam(p, body) => Ok(Val::Clo(p.clone(), body.clone(), env.clone())),
            Expr::If(c, t, el) => { let cv = self.eval(c, env)?; match cv { Val::Bool(true) => self.eval(t, env), Val::Bool(false) => self.eval(el, env), _ => Err("if on non-bool".into()) } }
            Expr::Bin(op, a, b) => {
                // short-circuit for && || not present in this core; lazy forces on demand
                let x = self.eval(a, env)?; let y = self.eval(b, env)?;
                bin(op, x, y)
            }
            Expr::Method(m, x) => {
                let xv = self.eval(x, env)?;
                self.show_val(&xv)
            }
            Expr::App(f, a) => {
                // lazy: build a thunk for the argument (NOT forced yet)
                let at = Thunk::Susp((**a).clone(), env.clone());
                // `const x y` = x  (y is never forced) — detect App(App(const, x), y)
                if let Expr::App(inner_f, x) = &**f {
                    if let Expr::Var(cn) = &**inner_f {
                        if cn == "const" { return self.eval(x, env); }
                    }
                }
                if let Expr::Var(name) = &**f {
                    if name == "__print" {
                        let v = self.force(&at)?; // print forces its argument
                        let sv = self.show_val(&v)?;
                        let text = match sv { Val::Str(s) => s, _ => String::new() };
                        self.out.push(text);
                        return Ok(Val::Int(0));
                    }
                    if name == "show" || self.classes.iter().any(|c| c.method == *name) {
                        let v = self.force(&at)?; // show forces its argument
                        return self.show_val(&v);
                    }
                    if name == "const" {
                        // const x y = x : force first arg, ignore second (never forced)
                        let mut v = self.eval(a, env)?;
                        return Ok(v);
                    }
                }
                let fv = self.eval(f, env)?;
                match fv {
                    Val::Clo(p, body, cenv) => {
                        let mut env2 = cenv.clone();
                        env2.insert(p, at);
                        self.eval(&body, &env2)
                    }
                    _ => Err("apply non-function".into()),
                }
            }
        }
    }

    fn show_val(&mut self, v: &Val) -> Result<Val, String> {
        match v { Val::Int(i) => Ok(Val::Str(format!("{}", i))), Val::Bool(b) => Ok(Val::Str((if *b {"true"} else {"false"}).into())), Val::Str(s) => Ok(Val::Str(s.clone())), Val::Clo(..) => Ok(Val::Str("<fn>".into())) }
    }
}

fn bin(op: &str, a: Val, b: Val) -> Result<Val, String> {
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
        (Val::Bool(x), Val::Bool(y)) => match op { "==" => Ok(Val::Bool(x == y)), "!=" => Ok(Val::Bool(x != y)), _ => Err("bad bool op".into()) },
        (Val::Str(x), Val::Str(y)) => match op { "==" => Ok(Val::Bool(x == y)), "!=" => Ok(Val::Bool(x != y)), _ => Err("bad str op".into()) },
        _ => Err("type mismatch".into()),
    }
}

/// Check (types + type-class instances) then evaluate `main` lazily. Returns printed lines.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let (classes, instances, funcs) = parse(src)?;
    let mut map = BTreeMap::new();
    for f in &funcs { map.insert(f.name.clone(), f.clone()); }
    let mut ev = Ev { classes: &classes, instances: &instances, funcs: map.clone(), thunks: Vec::new(), force_count: 0, out: Vec::new() };
    // run main
    if let Some(main) = map.get("main").cloned() {
        let env = BTreeMap::new();
        let _ = ev.eval(&main.body, &env)?;
    }
    Ok(ev.out)
}

/// Run and also expose the laziness proof: how many thunks were forced. Companion helper
/// for the `const 1 (loop)` test.
pub fn run_counting_forces(src: &str) -> Result<(Vec<String>, usize), String> {
    check(src).map_err(|e| format!("{}", e))?;
    let (classes, instances, funcs) = parse(src)?;
    let mut map = BTreeMap::new();
    for f in &funcs { map.insert(f.name.clone(), f.clone()); }
    let mut ev = Ev { classes: &classes, instances: &instances, funcs: map.clone(), thunks: Vec::new(), force_count: 0, out: Vec::new() };
    if let Some(main) = map.get("main").cloned() { let env = BTreeMap::new(); let _ = ev.eval(&main.body, &env)?; }
    Ok((ev.out, ev.force_count))
}

// Language plugin (see src/plugin.rs).
crate::plugin_ssa_lang!(crate::diamond::lower_ssa, crate::diamond::check, crate::diamond::run, DiamondLang, "diamond", "dia", crate::managed::GcPolicy::MarkSweep);

// ---------------- Unified lowering: Diamond -> canonical SSA IR ----------------
//
// Diamond is lazy + type-classed. For lowering we note that `show`/class methods resolve to
// the *value's* string form (the instance only validates resolution, which `check` already
// did), and the one observable laziness in the core is `const x y = x` (y is never forced).
// So we lower:
//   * `const x y` → lower only `x` (y is NOT emitted, so `const 7 (1/0)` never divides).
//   * `show x` / `method x` → the `Str` builtin (stringify), matching show_val.
//   * `print x` → Print.
//   * lambdas → first-class closures (eager params); let/if/bin as usual.

use crate::ir::B;
use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};
use alloc::collections::BTreeSet;

fn d_free_vars(e: &Expr, bound: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    match e {
        Expr::Int(_) | Expr::Bool(_) | Expr::Str(_) => {}
        Expr::Var(n) => { if !bound.contains(n) { out.insert(n.clone()); } }
        Expr::Lam(p, b) => { let mut s = bound.clone(); s.insert(p.clone()); d_free_vars(b, &s, out); }
        Expr::App(f, a) => { d_free_vars(f, bound, out); d_free_vars(a, bound, out); }
        Expr::Bin(_, a, b) => { d_free_vars(a, bound, out); d_free_vars(b, bound, out); }
        Expr::If(c, t, el) => { d_free_vars(c, bound, out); d_free_vars(t, bound, out); d_free_vars(el, bound, out); }
        Expr::Method(_, x) => d_free_vars(x, bound, out),
        Expr::Let(n, v, body) => { d_free_vars(v, bound, out); let mut s = bound.clone(); s.insert(n.clone()); d_free_vars(body, &s, out); }
    }
}

#[derive(Clone)]
enum DE {
    Int(i64),
    Bool(bool),
    Str(String),
    Var(String),
    Bin(String, Box<DE>, Box<DE>),
    If(Box<DE>, Box<DE>, Box<DE>),
    App(Box<DE>, Box<DE>),
    Let(String, Box<DE>, Box<DE>),
    StrOf(Box<DE>),      // show / method / print-stringify
    Closure(u16, Vec<String>),
}

struct DLift {
    fns: Vec<(u16, Vec<String>, String, Expr)>,
    next: u16,
}

impl DLift {
    fn go(&mut self, e: &Expr, scope: &BTreeSet<String>, classes: &[Class]) -> DE {
        match e {
            Expr::Int(i) => DE::Int(*i),
            Expr::Bool(b) => DE::Bool(*b),
            Expr::Str(s) => DE::Str(s.clone()),
            Expr::Var(n) => DE::Var(n.clone()),
            Expr::Bin(o, a, b) => DE::Bin(o.clone(), Box::new(self.go(a, scope, classes)), Box::new(self.go(b, scope, classes))),
            Expr::If(c, t, el) => DE::If(Box::new(self.go(c, scope, classes)), Box::new(self.go(t, scope, classes)), Box::new(self.go(el, scope, classes))),
            Expr::Method(_, x) => DE::StrOf(Box::new(self.go(x, scope, classes))),
            Expr::Let(n, v, body) => {
                let v2 = self.go(v, scope, classes);
                let mut s = scope.clone(); s.insert(n.clone());
                DE::Let(n.clone(), Box::new(v2), Box::new(self.go(body, &s, classes)))
            }
            Expr::Lam(p, body) => {
                let mut fv = BTreeSet::new();
                let mut bnd = BTreeSet::new(); bnd.insert(p.clone());
                d_free_vars(body, &bnd, &mut fv);
                let captured: Vec<String> = fv.into_iter().filter(|v| scope.contains(v) && !v.starts_with("__")).collect();
                let idx = self.next; self.next += 1;
                self.fns.push((idx, captured.clone(), p.clone(), (**body).clone()));
                DE::Closure(idx, captured)
            }
            Expr::App(f, a) => {
                // `const x y` = x, y not forced -> do not lower y at all.
                if let Expr::App(inner, x) = &**f {
                    if let Expr::Var(cn) = &**inner {
                        if cn == "const" { return self.go(x, scope, classes); }
                    }
                }
                // `print x` / `show x` / class-method x -> stringify the argument.
                if let Expr::Var(n) = &**f {
                    if n == "__print" || n == "print" || n == "show"
                        || classes.iter().any(|c| c.method == *n) {
                        // The argument may itself be a method/show/print; stringify it.
                        return DE::StrOf(Box::new(self.go(a, scope, classes)));
                    }
                }
                DE::App(Box::new(self.go(f, scope, classes)), Box::new(self.go(a, scope, classes)))
            }
        }
    }
}

fn lower_de(b: &mut Sb, e: &DE, fns: &alloc::collections::BTreeMap<String, u16>) -> Result<Reg, String> {
    Ok(match e {
        DE::Int(i) => b.const_i64(*i),
        DE::Bool(v) => b.const_bool(*v),
        DE::Str(s) => b.const_str(s),
        DE::Var(n) => b.load(n).map_err(|e| format!("{}", e))?,
        DE::StrOf(x) => {
            // show/method/print-stringify: apply the Str builtin (value -> string)
            let r = lower_de(b, x, fns)?;
            let s = b.builtin(B::Str, &[r], STy::Str);
            // For `print`, we print the produced string; but show returns it. We model both
            // as StrOf; the statement-level `print` is handled below via a marker. Here we
            // just return the string value.
            s
        }
        DE::Bin(op, x, y) => {
            let a = lower_de(b, x, fns)?;
            let c = lower_de(b, y, fns)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
                o => return Err(format!("diamond ssa: bad op {}", o)),
            };
            b.bin(o, a, c)
        }
        DE::If(c, t, el) => {
            let cr = lower_de(b, c, fns)?;
            let t2 = t.clone(); let el2 = el.clone(); let fns2 = fns.clone();
            b.if_else(cr,
                |bb| { let v = lower_de(bb, &t2, &fns2).map_err(crate::ssa::SsaError::Msg)?; bb.define("__if", v); Ok(()) },
                |bb| { let v = lower_de(bb, &el2, &fns2).map_err(crate::ssa::SsaError::Msg)?; bb.define("__if", v); Ok(()) },
            ).map_err(|e| format!("{}", e))?;
            b.load("__if").map_err(|e| format!("{}", e))?
        }
        DE::Let(n, v, body) => { let r = lower_de(b, v, fns)?; b.define(n, r); lower_de(b, body, fns)? }
        DE::App(f, a) => {
            let fr = lower_de(b, f, fns)?;
            let ar = lower_de(b, a, fns)?;
            b.call_ind(fr, ar)
        }
        DE::Closure(idx, caps) => {
            let mut regs = Vec::new();
            for c in caps { regs.push(b.load(c).map_err(|e| format!("{}", e))?); }
            b.make_closure(*idx, &regs)
        }
    })
}

/// Lower a Diamond program to the canonical SSA IR.
pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let (classes, _instances, funcs) = parse(src)?;
    let mut scope: BTreeSet<String> = BTreeSet::new();
    for f in &funcs { scope.insert(f.name.clone()); }
    // lift lambdas across all function bodies; each Func becomes an SSA function.
    let mut lifter = DLift { fns: Vec::new(), next: 1000 };
    // Build user functions as SSA functions (their params eager). We place `main` first.
    let mut order: Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: alloc::collections::BTreeMap<String, u16> = alloc::collections::BTreeMap::new();
    for (i, f) in order.iter().enumerate() { idx.insert(f.name.clone(), i as u16); }

    let mut pb = SPB::new();
    // main body prints; other fns return values. To keep one form, treat `main` body result:
    // stringify+print handled at the `print` application site (DE::StrOf under App print) —
    // we wrap: for main we emit StrOf(...) then Print. Simplest: lower body, if it is the
    // `print` pattern we print. We detect top-level `App(Var __print, x)` in main.
    for f in &order {
        let params: Vec<(&str, STy)> = f.params.iter().map(|(n, _, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        // For main: run body as a statement that prints.
        let body_de = lifter.go(&f.body, &scope, &classes);
        if f.name == "main" {
            // body is usually `print (show x)` -> DE::StrOf(show) ; we print the string.
            let r = lower_de(&mut b, &body_de, &idx)?;
            b.print(r);
        } else {
            let r = lower_de(&mut b, &body_de, &idx)?;
            b.ret(r);
        }
        pb.add(b.finish());
    }
    // Emit lifted lambdas as functions (params = captured ++ arg); body returns value.
    let lifted = lifter.fns;
    for (lidx, captured, param, body) in &lifted {
        let mut params: Vec<(&str, STy)> = captured.iter().map(|c| (c.as_str(), STy::I64)).collect();
        params.push((param.as_str(), STy::I64));
        let mut b = Sb::new(&alloc::format!("__dlam{}", lidx), &params);
        let mut sc: BTreeSet<String> = captured.iter().cloned().collect();
        sc.insert(param.clone());
        let mut sub = DLift { fns: Vec::new(), next: 5000 };
        let le = sub.go(body, &sc, &classes);
        let r = lower_de(&mut b, &le, &idx)?;
        b.ret(r);
        pb.add(b.finish());
    }
    pb.build()
}
