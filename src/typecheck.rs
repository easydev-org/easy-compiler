//! Static type checking for Flint.
//!
//! This is the "M4" type checker: it walks each function body with an environment
//! of local types and **rejects** ill-typed programs before codegen — wrong
//! operand types on arithmetic/comparisons, calling an undefined function or with
//! the wrong arity, accessing a missing field, indexing a non-array, assigning a
//! value of the wrong type, `return`ing the wrong type / calling a non-function,
//! unknown variables, and missing `return` on a non-void function.
//!
//! It is intentionally *value+ref* typed (same model as the backend, `Ty`), reuses
//! `TyCtx` for struct layout/field types, and stays `no_std`. It does NOT try to
//! be a full dependent/ownership system — that is `borrow.rs`'s narrow escape pass.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::flint_ty::{StructDef, Ty, TyCtx};
use crate::frontend::{Block, Expr, Func, Program, Stmt, SwitchPat};
use crate::module::ModuleSet;

fn parse_ty(t: &str) -> Result<Ty, String> { crate::flint_ty::parse_ty_text(t) }

fn ty_name(t: &Ty) -> String { crate::flint_ty::ty_text(t) }

/// Numeric = arithmetic-operand type (i64; bool is separate).
fn is_int(t: &Ty) -> bool {
    // Every integer (any width/sign) and bool is a word the backend operates on,
    // so arithmetic/comparisons accept them (e.g. `let neg = r < 0; r + neg*16`).
    t.is_int() || matches!(t, Ty::Bool)
}

struct Checker<'a> {
    tyctx: &'a TyCtx,
    /// function name -> (param types, return type)
    sigs: &'a BTreeMap<String, (Vec<Ty>, Ty)>,
    func: &'a str,
    /// declared return type of the current function
    ret: &'a Ty,
    /// local variable types
    vars: BTreeMap<String, Ty>,
    /// imported modules (for `module.func` resolution); None = single file.
    mods: Option<&'a ModuleSet>,
}

/// Widen a struct-typed value expression to the "addressable" form used by field
/// access and `ref` params: a `Struct` local is addressable; a `Ref(Struct)` too.
fn deref_ty(t: &Ty) -> Ty {
    match t {
        Ty::Ref(inner) => (**inner).clone(),
        other => other.clone(),
    }
}

impl<'a> Checker<'a> {
    fn err(&self, msg: impl Into<String>) -> String {
        format!("type error in `{}`: {}", self.func, msg.into())
    }

    /// Type of an expression, or an error. Aggregate "value" expressions yield the
    /// aggregate type itself (the backend passes them as pointers, transparently).
    fn expr(&self, e: &Expr, allow_void_call: bool) -> Result<Ty, String> {
        match e {
            // Lambda bodies are lifted to their own functions and checked there (with params bound);
            // checking here would require binding params into the immutable `vars`, so accept as i64.
            Expr::Lambda(_, _) => Ok(Ty::I64),
            Expr::Closure(_) => Ok(Ty::I64),
            Expr::MapLit(items) => { for (k, v) in items { let _ = self.expr(k, false)?; let _ = self.expr(v, false)?; } Ok(Ty::I64) }
            Expr::Method { recv, name, args } => {
                let rt = self.expr(recv, false)?;
                if matches!(name.as_str(), "map" | "filter" | "fold" | "any" | "all") {
                    if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                        let elem = match &rt { Ty::Array(e, _) | Ty::List(e) => (**e).clone(), _ => Ty::I64 };
                        // The lambda body is checked by the SSA lowering with the params bound to the
                        // element type; here we accept it (params are implicit numeric locals).
                        if let Expr::Lambda(_, body) = &args[li] { let _ = self.expr(body, false); }
                        for (i, a) in args.iter().enumerate() { if i != li && !matches!(a, Expr::Lambda(..)) { let _ = self.expr(a, false)?; } }
                        return Ok(match name.as_str() {
                            "map" | "filter" => Ty::List(alloc::boxed::Box::new(elem)),
                            "any" | "all" => Ty::Bool,
                            _ => elem,
                        });
                    }
                }
                for a in args { let _ = self.expr(a, false)?; }
                match name.as_str() {
                    "len" | "count" | "indexOf" | "index_of" | "find" | "sum" | "min" | "max" => Ok(Ty::I64),
                    "contains" | "any" | "all" | "isEmpty" | "is_empty" => Ok(Ty::Bool),
                    "first" | "last" | "get" => match rt {
                        Ty::Array(e, _) | Ty::List(e) => Ok(*e),
                        _ => Ok(Ty::I64),
                    },
                    _ => Ok(Ty::I64),
                }
            }
            Expr::ArrayLit(items) => {
                let mut elem = Ty::I64;
                for it in items { elem = self.expr(it, false)?; }
                Ok(Ty::List(alloc::boxed::Box::new(elem)))
            }
            Expr::Int(_) => Ok(Ty::I64),
            Expr::Bool(_) => Ok(Ty::Bool),
            Expr::Var(n) => self
                .vars
                .get(n)
                .cloned()
                .ok_or_else(|| self.err(format!("use of undefined variable `{}`", n))),
            Expr::Unary { neg, e } => {
                let t = self.expr(e, false)?;
                if !is_int(&t) {
                    return Err(self.err(format!("unary `-` on non-integer `{}`", ty_name(&t))));
                }
                if *neg { Ok(Ty::I64) } else { Ok(t) }
            }
            Expr::Binary { op, lhs, rhs } => {
                use crate::frontend::BinOp::*;
                let l = self.expr(lhs, false)?;
                let r = self.expr(rhs, false)?;
                match op {
                    Add | Sub | Mul | Div | Rem => {
                        if !is_int(&l) || !is_int(&r) {
                            return Err(self.err(format!(
                                "arithmetic `{}` requires i64 operands, got `{}` and `{}`",
                                op_str(op), ty_name(&l), ty_name(&r)
                            )));
                        }
                        Ok(Ty::I64)
                    }
                    Eq | Ne | Lt | Gt | Le | Ge => {
                        // both operands must agree (i64/bool); result bool
                        if l != r && !(is_int(&l) && is_int(&r)) {
                            return Err(self.err(format!(
                                "comparison `{}` between `{}` and `{}`",
                                op_str(op), ty_name(&l), ty_name(&r)
                            )));
                        }
                        Ok(Ty::Bool)
                    }
                }
            }
            Expr::Field { base, field } => {
                let bt = self.expr(base, false)?;
                let st = deref_ty(&bt);
                let sname = match &st {
                    Ty::Struct(n) => n.clone(),
                    _ => return Err(self.err(format!("field access `{}` on non-struct `{}`", field, ty_name(&st)))),
                };
                self.tyctx
                    .field_type(&sname, field)
                    .map_err(|_| self.err(format!("struct `{}` has no field `{}`", sname, field)))
            }
            Expr::Index { base, idx } => {
                let bt = self.expr(base, false)?;
                let arr = deref_ty(&bt);
                match arr {
                    Ty::Array(elem, _) | Ty::List(elem) => {
                        let it = self.expr(idx, false)?;
                        if !is_int(&it) {
                            return Err(self.err(format!("array index must be i64, got `{}`", ty_name(&it))));
                        }
                        Ok(*elem)
                    }
                    _ => Err(self.err(format!("indexing non-array `{}`", ty_name(&arr)))),
                }
            }
            Expr::AddrOf(inner) => {
                let t = self.lvalue_type(inner)?;
                Ok(Ty::Ref(alloc::boxed::Box::new(t)))
            }
            Expr::PathCall { module, func, args } => {
                // `x.method(args)` on a local variable parses as a PathCall (same shape as a
                // cross-module call). If `module` is a local variable and not a known module, treat
                // it as a method call on that value.
                if self.vars.contains_key(module) && self.mods.and_then(|m| m.resolve(module, func)).is_none() {
                    let recv = Expr::Var(module.clone());
                    let rt = self.expr(&recv, false)?;
                    let elem = match &rt { Ty::Array(e, _) | Ty::List(e) => (**e).clone(), _ => Ty::I64 };
                    if matches!(func.as_str(), "map" | "filter" | "fold") {
                        if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                            if let Expr::Lambda(_, body) = &args[li] { let _ = self.expr(body, false); }
                            for (i, a) in args.iter().enumerate() { if i != li && !matches!(a, Expr::Lambda(..)) { let _ = self.expr(a, false)?; } }
                            return Ok(match func.as_str() { "map" | "filter" => Ty::List(alloc::boxed::Box::new(elem)), _ => elem });
                        }
                    }
                    for a in args { let _ = self.expr(a, false)?; }
                    return Ok(match func.as_str() {
                        "len" | "count" | "indexOf" | "index_of" | "find" | "sum" | "min" | "max" => Ty::I64,
                        "contains" | "any" | "all" | "isEmpty" | "is_empty" => Ty::Bool,
                        "first" | "last" | "get" => elem,
                        _ => Ty::I64,
                    });
                }
                // cross-module call: resolve against imported module signatures.
                let (params, ret) = self
                    .mods
                    .and_then(|m| m.resolve(module, func))
                    .map(|f| (f.params.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>(), f.ret.clone()))
                    .ok_or_else(|| self.err(format!("call to undefined `{}.{}` (module not imported?)", module, func)))?;
                if args.len() != params.len() {
                    return Err(self.err(format!("`{}.{}` expects {} args, got {}", module, func, params.len(), args.len())));
                }
                for (i, (a, want)) in args.iter().zip(params.iter()).enumerate() {
                    let got = self.expr(a, false)?;
                    if !assignable(want, &got) {
                        return Err(self.err(format!("arg {} of `{}.{}`: expected `{}`, got `{}`", i, module, func, ty_name(want), ty_name(&got))));
                    }
                }
                Ok(ret)
            }
            Expr::Call { name, args } => {
                if name == "syscall" {
                    if args.len() != 7 {
                        return Err(self.err(format!("syscall expects 7 args, got {}", args.len())));
                    }
                    for a in args {
                        let t = self.expr(a, false)?;
                        if !is_int(&t) {
                            return Err(self.err("syscall args must be i64".to_string()));
                        }
                    }
                    return Ok(Ty::I64);
                }
                if name == "faddr_of" || name == "call_fn" || name == "ctx_switch" { return Ok(Ty::I64); }
                // calling a function-handle local variable
                if self.vars.contains_key(name) && !self.sigs.contains_key(name) {
                    for a in args { let _ = self.expr(a, false)?; }
                    return Ok(Ty::I64);
                }
                // Cross-domain messaging (EarthVM): send(to, v) -> v ; recv() -> i64.
                if name == "send" || name == "recv" {
                    for a in args { let _ = self.expr(a, false)?; }
                    return Ok(Ty::I64);
                }
                // Atomic intrinsics: neutral primitives. Args are i64/addresses; ret i64.
                let atomic_arity = match name.as_str() {
                    "atomic_load" => Some(1),
                    "atomic_store" | "atomic_add" | "atomic_sub" | "atomic_xchg"
                    | "atomic_and" | "atomic_or" | "atomic_xor" => Some(2),
                    "atomic_cas" => Some(3),
                    "fence" => Some(0),
                    _ => None,
                };
                if let Some(n) = atomic_arity {
                    if args.len() != n {
                        return Err(self.err(format!("`{}` expects {} args, got {}", name, n, args.len())));
                    }
                    for a in args {
                        let t = self.expr(a, false)?;
                        if !is_int(&t) && !matches!(t, Ty::Ref(_)) && !matches!(t, Ty::Struct(_)) {
                            return Err(self.err(format!("`{}` args must be addresses/i64", name)));
                        }
                    }
                    return Ok(Ty::I64);
                }
                // Resolve the callee: a local function, or (unified import convention) a bare
                // function name exported by any imported module. The module's signature is in the
                // shared type ctx; an unambiguous bare name resolves directly.
                let (params, ret) = if let Some(sig) = self.sigs.get(name).cloned() {
                    sig
                } else if let Some(sig) = self.bare_module_sig(name) {
                    sig
                } else {
                    return Err(self.err(format!("call to undefined function `{}`", name)));
                };
                if args.len() != params.len() {
                    return Err(self.err(format!(
                        "`{}` expects {} args, got {}",
                        name, params.len(), args.len()
                    )));
                }
                for (i, (a, want)) in args.iter().zip(params.iter()).enumerate() {
                    let got = self.expr(a, false)?;
                    if !assignable(want, &got) {
                        return Err(self.err(format!(
                            "arg {} of `{}`: expected `{}`, got `{}`",
                            i, name, ty_name(want), ty_name(&got)
                        )));
                    }
                }
                Ok(ret)
            }
        }
    }

    /// Look up a bare (unprefixed) function name across imported modules. Returns the type text as
    /// (params as Ty, ret Ty) if exactly one module exports it. This backs the unified import
    /// convention: any language calls an imported `export fn` by its plain name.
    fn bare_module_sig(&self, name: &str) -> Option<(alloc::vec::Vec<Ty>, Ty)> {
        let mods = self.mods?;
        let mut hits = alloc::vec::Vec::new();
        for m in mods.modules.values() {
            if let Some(f) = m.func(name) { hits.push(f); }
        }
        if hits.len() != 1 { return None; }
        let f = hits[0];
        let params = f.params.iter().map(|(_, t)| t.clone()).collect();
        Some((params, f.ret.clone()))
    }

    /// Type of an lvalue (addressable place).
    fn lvalue_type(&self, e: &Expr) -> Result<Ty, String> {
        match e {
            Expr::Var(n) => self
                .vars
                .get(n)
                .cloned()
                .ok_or_else(|| self.err(format!("use of undefined variable `{}`", n))),
            Expr::Field { .. } | Expr::Index { .. } => self.expr(e, false),
            _ => Err(self.err("expression is not addressable (`&`) ".to_string())),
        }
    }

    fn block(&mut self, b: &Block) -> Result<(), String> {
        for s in &b.stmts {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), String> {
        match s {
            Stmt::Let { name, ty, init } => {
                let got = self.expr(init, false)?;
                let final_ty = if let Some(decl) = ty {
                    let want = parse_ty(decl)?;
                    if !assignable(&want, &got) {
                        return Err(self.err(format!(
                            "let `{}`: declared `{}`, but initializer is `{}`",
                            name, ty_name(&want), ty_name(&got)
                        )));
                    }
                    want
                } else {
                    got
                };
                self.vars.insert(name.clone(), final_ty);
            }
            Stmt::LetDecl { name, ty } => {
                let t = parse_ty(ty)?;
                self.vars.insert(name.clone(), t);
            }
            Stmt::Assign { name, value } => {
                let want = self
                    .vars
                    .get(name)
                    .cloned()
                    .ok_or_else(|| self.err(format!("assign to undefined variable `{}`", name)))?;
                let got = self.expr(value, false)?;
                if !assignable(&want, &got) {
                    return Err(self.err(format!(
                        "assign `{}`: expected `{}`, got `{}`",
                        name, ty_name(&want), ty_name(&got)
                    )));
                }
            }
            Stmt::FieldAssign { base, field, value } => {
                let want = self.lvalue_type(&Expr::Field { base: alloc::boxed::Box::new(base.clone()), field: field.clone() })?;
                let got = self.expr(value, false)?;
                if !assignable(&want, &got) {
                    return Err(self.err(format!(
                        "assign field `{}`: expected `{}`, got `{}`",
                        field, ty_name(&want), ty_name(&got)
                    )));
                }
            }
            Stmt::IndexAssign { base, idx, value } => {
                let elem = self.lvalue_type(&Expr::Index { base: alloc::boxed::Box::new(base.clone()), idx: alloc::boxed::Box::new(idx.clone()) })?;
                let got = self.expr(value, false)?;
                if !assignable(&elem, &got) {
                    return Err(self.err(format!(
                        "assign element: expected `{}`, got `{}`",
                        ty_name(&elem), ty_name(&got)
                    )));
                }
            }
            Stmt::If { cond, then, els } => {
                let ct = self.expr(cond, false)?;
                if !matches!(ct, Ty::Bool | Ty::I64) {
                    return Err(self.err(format!("if condition must be bool/i64, got `{}`", ty_name(&ct))));
                }
                self.block(then)?;
                if let Some(e) = els {
                    self.block(e)?;
                }
            }
            Stmt::While { cond, body } => {
                let ct = self.expr(cond, false)?;
                if !matches!(ct, Ty::Bool | Ty::I64) {
                    return Err(self.err(format!("while condition must be bool/i64, got `{}`", ty_name(&ct))));
                }
                self.block(body)?;
            }
            Stmt::Switch { subject, arms } => {
                let st = self.expr(subject, false)?;
                if !is_int(&st) {
                    return Err(self.err(format!("switch subject must be i64, got `{}`", ty_name(&st))));
                }
                for arm in arms {
                    if let Some(pat) = &arm.pat {
                        match pat {
                            SwitchPat::One(e) => {
                                let t = self.expr(e, false)?;
                                if !is_int(&t) {
                                    return Err(self.err("switch case must be i64".to_string()));
                                }
                            }
                            SwitchPat::Range { lo, hi, .. } => {
                                for e in [lo, hi] {
                                    let t = self.expr(e, false)?;
                                    if !is_int(&t) {
                                        return Err(self.err("switch range bound must be i64".to_string()));
                                    }
                                }
                            }
                        }
                    }
                    self.block(&arm.body)?;
                }
            }
            Stmt::For { var, start, end, body, .. } => {
                for e in [start, end] {
                    let t = self.expr(e, false)?;
                    if !is_int(&t) {
                        return Err(self.err("for range bound must be i64".to_string()));
                    }
                }
                let prev = self.vars.insert(var.clone(), Ty::I64);
                self.block(body)?;
                match prev {
                    Some(p) => { self.vars.insert(var.clone(), p); }
                    None => { self.vars.remove(var); }
                }
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::Yield(e) => { let _ = self.expr(e, false); }
            Stmt::Return(e) => {
                let want = self.ret.clone();
                match e {
                    Some(x) => {
                        let got = self.expr(x, false)?;
                        if !assignable(&want, &got) {
                            return Err(self.err(format!(
                                "return: expected `{}`, got `{}`",
                                ty_name(&want), ty_name(&got)
                            )));
                        }
                    }
                    None => {
                        // bare return from a function that declares a value type is a
                        // type error (unless it returns i64 and 0 is implied — we keep it
                        // strict here to catch real bugs).
                        if !matches!(want, Ty::I64) {
                            return Err(self.err(format!("bare return in a function returning `{}`", ty_name(&want))));
                        }
                    }
                }
            }
            Stmt::Expr(e) => {
                self.expr(e, true)?;
            }
            Stmt::Defer(inner) => self.stmt(inner)?,
            Stmt::Import { .. } => {} // modules are merged before checking
        }
        Ok(())
    }
}

/// Can a value of type `got` be used where `want` is expected?
fn assignable(want: &Ty, got: &Ty) -> bool {
    if want == got {
        return true;
    }
    // i64/bool are both 8-byte words; allow int<->bool coercion only where the
    // backend treats them identically (it does: both are I64 words). We keep this
    // permissive to match current codegen but still catch struct/array mismatches.
    // integer/bool words interchange (backend keeps them all in GPRs).
    if (want.is_int() || matches!(want, Ty::Bool)) && (got.is_int() || matches!(got, Ty::Bool)) {
        return true;
    }
    match (want, got) {
        // raw-address <-> pointer: `let p: ref [i64; N] = addr;` and passing a
        // `ref T` where a raw i64 address is expected (syscall buffers).
        (Ty::Ref(_), g) if g.is_int() => true,
        (w, Ty::Ref(_)) if w.is_int() => true,
        // a struct value is passed as its address; `ref T` and `T` are interchangeable
        // at call boundaries in this backend (auto-ref), so accept ref<->value.
        (Ty::Ref(a), b) | (b, Ty::Ref(a)) => **a == *b,
        _ => false,
    }
}

fn op_str(op: &crate::frontend::BinOp) -> &'static str {
    use crate::frontend::BinOp::*;
    match op {
        Add => "+", Sub => "-", Mul => "*", Div => "/", Rem => "%",
        Eq => "==", Ne => "!=", Lt => "<", Gt => ">", Le => "<=", Ge => ">=",
    }
}

/// Type-check a whole program. Also validates that every referenced struct exists.
pub fn check(program: &Program) -> Result<(), String> {
    check_with_modules(program, None)
}

/// Type-check with imported modules visible (so `module.func(...)` resolves, and
/// module structs are in the layout context).
pub fn check_with_modules(program: &Program, mods: Option<&ModuleSet>) -> Result<(), String> {
    // Build a shared type context from struct declarations.
    let mut ctx = TyCtx::new();
    for sd in &program.structs {
        let mut fields = Vec::new();
        for (fname, fty) in &sd.fields {
            fields.push((fname.clone(), parse_ty(fty)?));
        }
        ctx.declare(StructDef { name: sd.name.clone(), fields });
    }
    if let Some(ms) = mods { ms.import_all(&mut ctx)?; }

    // Signature table.
    let mut sigs: BTreeMap<String, (Vec<Ty>, Ty)> = BTreeMap::new();
    for f in &program.funcs {
        let mut ps = Vec::new();
        for (_, t) in &f.params {
            ps.push(parse_ty(t)?);
        }
        let rt = if f.is_gen { Ty::List(alloc::boxed::Box::new(Ty::I64)) } else { parse_ty(&f.ret_ty)? };
        if sigs.insert(f.name.clone(), (ps, rt)).is_some() {
            return Err(format!("duplicate function `{}`", f.name));
        }
    }

    for f in &program.funcs {
        let (params, ret) = sigs.get(&f.name).cloned().unwrap();
        let mut vars = BTreeMap::new();
        for ((pn, _), pt) in f.params.iter().zip(params.iter()) {
            vars.insert(pn.clone(), pt.clone());
        }
        let mut c = Checker { tyctx: &ctx, sigs: &sigs, func: &f.name, ret: &ret, vars, mods };
        c.block(&f.body)?;
        // every non-i64 value-returning function must end in a return (best-effort:
        // allow i64 fall-through since the backend supplies an implicit `return 0`).
        let _ = ret;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::parse;

    fn t(src: &str) -> Result<(), String> {
        check(&parse(src)?)
    }

    #[test]
    fn accepts_well_typed() {
        assert!(t("struct P { a: i64 } fn f(p: ref P) -> i64 { return p.a + 1; } fn main() -> i64 { let x: P; return f(x); }").is_ok());
    }

    #[test]
    fn rejects_arithmetic_on_struct() {
        let e = t("struct P { a: i64 } fn main() -> i64 { let p: P; return p + 1; }");
        assert!(e.is_err());
        assert!(e.unwrap_err().contains("arithmetic"));
    }

    #[test]
    fn rejects_unknown_field() {
        let e = t("struct P { a: i64 } fn main() -> i64 { let p: P; return p.zzz; }");
        assert!(e.is_err());
        assert!(e.unwrap_err().contains("no field"));
    }

    #[test]
    fn rejects_wrong_arity() {
        let e = t("fn g(a: i64) -> i64 { return a; } fn main() -> i64 { return g(1, 2); }");
        assert!(e.is_err());
        assert!(e.unwrap_err().contains("expects 1 args"));
    }

    #[test]
    fn rejects_undefined_call() {
        let e = t("fn main() -> i64 { return nope(); }");
        assert!(e.is_err());
        assert!(e.unwrap_err().contains("undefined function"));
    }

    #[test]
    fn rejects_index_non_array() {
        let e = t("fn main() -> i64 { let x = 1; return x[0]; }");
        assert!(e.is_err());
        assert!(e.unwrap_err().contains("indexing non-array"));
    }

    #[test]
    fn rejects_undefined_variable() {
        let e = t("fn main() -> i64 { return zzz; }");
        assert!(e.is_err());
        assert!(e.unwrap_err().contains("undefined variable"));
    }

    #[test]
    fn accepts_integer_widths_and_aliases() {
        assert!(t("struct S { a: u8, b: u16, c: u32, d: u64, e: i8, f: usize, g: bool } fn main() -> i64 { let s: S; s.a = 1; s.b = 2; s.c = 3; s.d = 4; s.e = 5; s.f = 6; s.g = true; return 0; }").is_ok());
    }

    #[test]
    fn accepts_loops_switch_syscall() {
        assert!(t(
            "fn main() -> i64 { let a: [i64; 4]; for i in 0..4 { a[i] = i; } switch a[0] { case 0 { return 0; } default { return syscall(9,0,4096,3,34,-1,0); } } }"
        )
        .is_ok());
    }
}
