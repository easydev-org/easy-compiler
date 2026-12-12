//! Generics — monomorphization (Flint's approach: like Zig/Rust, no erasure).
//!
//! A generic struct `struct Page<T> { items: [T; 4], next: i64 }` is a *template*.
//! Each use with concrete type arguments (`Page< i64 >`, `Page<User>`, or nested
//! `Page< Box<i64> >`) produces a fresh **monomorphic** struct (`Page__i64`, ...)
//! with the parameter substituted. Generic templates are never emitted; only their
//! concrete instances are, each with its own exact layout — the same philosophy as
//! Rust monomorphization, and the reason a family language can offer fast generics
//! with no boxing/type-erasure cost.
//!
//! This pass rewrites the program's *type texts* to the mangled concrete names and
//! appends the concrete `StructDecl`s, so the existing typechecker/backend (which
//! work on plain named structs) need no generics awareness.
//!
//! Scope: **generic structs** with explicit type arguments at use sites. Generic
//! *functions* (instantiated from call sites, needing type inference) are a later
//! increment — see docs/generics.md.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::frontend::{Expr, Func, Program, Stmt, StructDecl};

/// A parsed generic-aware type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GTy {
    /// A bare name: a primitive (`i64`), a concrete struct, or a type parameter.
    Prim(String),
    /// `Head<A, B, ...>`
    App(String, Vec<GTy>),
    /// `ref T`
    Ref(alloc::boxed::Box<GTy>),
    /// `[T; N]`
    Arr(alloc::boxed::Box<GTy>, usize),
}

impl GTy {
    pub fn parse(s: &str) -> Result<GTy, String> {
        let mut p = GP { b: s.as_bytes(), i: 0 };
        let t = p.ty()?;
        p.ws();
        Ok(t)
    }

    pub fn print(&self) -> String {
        match self {
            GTy::Prim(n) => n.clone(),
            GTy::App(h, args) => {
                let a: Vec<String> = args.iter().map(|x| x.print()).collect();
                format!("{}<{}>", h, a.join(","))
            }
            GTy::Ref(i) => format!("ref {}", i.print()),
            GTy::Arr(e, n) => format!("[{}; {}]", e.print(), n),
        }
    }

    /// Substitute type parameters (by name) with concrete types, and recursively
    /// instantiate any `Head<...>` whose head is a generic struct.
    fn subst(&self, map: &BTreeMap<String, GTy>, gen: &BTreeMap<String, StructDecl>) -> GTy {
        match self {
            GTy::Prim(n) => match map.get(n) {
                // substitute AND recurse: the replacement may itself be generic.
                Some(t) => t.subst(map, gen),
                None => GTy::Prim(n.clone()),
            },
            GTy::Ref(i) => GTy::Ref(alloc::boxed::Box::new(i.subst(map, gen))),
            GTy::Arr(e, n) => GTy::Arr(alloc::boxed::Box::new(e.subst(map, gen)), *n),
            GTy::App(h, args) => {
                let sargs: Vec<GTy> = args.iter().map(|a| a.subst(map, gen)).collect();
                if gen.contains_key(h) {
                    // head is a generic struct -> mangle to its concrete name
                    GTy::Prim(mangle(h, &sargs))
                } else {
                    GTy::App(h.clone(), sargs)
                }
            }
        }
    }

    /// Substitute type parameters only, WITHOUT collapsing generic heads, so the
    /// result still exposes `Head<concrete args>` for `collect_apps`.
    fn subst_keep_heads(&self, map: &BTreeMap<String, GTy>, gen: &BTreeMap<String, StructDecl>) -> GTy {
        match self {
            GTy::Prim(n) => match map.get(n) {
                Some(t) => t.subst_keep_heads(map, gen),
                None => GTy::Prim(n.clone()),
            },
            GTy::Ref(i) => GTy::Ref(alloc::boxed::Box::new(i.subst_keep_heads(map, gen))),
            GTy::Arr(e, n) => GTy::Arr(alloc::boxed::Box::new(e.subst_keep_heads(map, gen)), *n),
            GTy::App(h, args) => GTy::App(h.clone(), args.iter().map(|a| a.subst_keep_heads(map, gen)).collect()),
        }
    }

    /// Collect every generic-struct application `Head<...>` (with args already
    /// concrete after substitution) so we can enqueue instantiations.
    fn collect_apps(&self, gen: &BTreeMap<String, StructDecl>, out: &mut Vec<(String, Vec<GTy>)>) {
        match self {
            GTy::App(h, args) => {
                if gen.contains_key(h) {
                    out.push((h.clone(), args.clone()));
                }
                for a in args { a.collect_apps(gen, out); }
            }
            GTy::Ref(i) => i.collect_apps(gen, out),
            GTy::Arr(e, _) => e.collect_apps(gen, out),
            GTy::Prim(_) => {}
        }
    }
}

struct GP<'a> { b: &'a [u8], i: usize }
impl<'a> GP<'a> {
    fn ws(&mut self) { while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() { self.i += 1; } }
    fn peek(&self) -> Option<u8> { self.b.get(self.i).copied() }
    fn ty(&mut self) -> Result<GTy, String> {
        self.ws();
        if self.b[self.i..].starts_with(b"ref ") {
            self.i += 4;
            return Ok(GTy::Ref(alloc::boxed::Box::new(self.ty()?)));
        }
        if self.peek() == Some(b'[') {
            self.i += 1;
            let elem = self.ty()?;
            self.ws();
            if self.peek() != Some(b';') { return Err("generics: expected ';' in array".into()); }
            self.i += 1;
            self.ws();
            let ns = self.i;
            while self.peek().map(|c| c.is_ascii_digit()).unwrap_or(false) { self.i += 1; }
            let n: usize = core::str::from_utf8(&self.b[ns..self.i]).unwrap_or("0").parse().unwrap_or(0);
            self.ws();
            if self.peek() != Some(b']') { return Err("generics: expected ']'".into()); }
            self.i += 1;
            return Ok(GTy::Arr(alloc::boxed::Box::new(elem), n));
        }
        // identifier
        let ns = self.i;
        while self.peek().map(|c| c.is_ascii_alphanumeric() || c == b'_').unwrap_or(false) { self.i += 1; }
        if self.i == ns { return Err("generics: expected type name".into()); }
        let name = core::str::from_utf8(&self.b[ns..self.i]).unwrap().to_string();
        self.ws();
        if self.peek() == Some(b'<') {
            self.i += 1;
            let mut args = Vec::new();
            loop {
                args.push(self.ty()?);
                self.ws();
                match self.peek() {
                    Some(b',') => { self.i += 1; }
                    Some(b'>') => { self.i += 1; break; }
                    _ => return Err("generics: expected ',' or '>'".into()),
                }
            }
            return Ok(GTy::App(name, args));
        }
        Ok(GTy::Prim(name))
    }
}

/// Collapse a type fully under `gen` (generic heads -> concrete mangled names).
fn collapse(t: &GTy, gen: &BTreeMap<String, StructDecl>) -> GTy {
    t.subst(&BTreeMap::new(), gen)
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
}

/// Mangled concrete name for `Head<Args>`; deterministic and collision-resistant
/// enough for the family's needs (`Page<i64>` -> `Page__i64`).
pub fn mangle(head: &str, args: &[GTy]) -> String {
    let mut s = format!("{}__", head);
    for (i, a) in args.iter().enumerate() {
        if i > 0 { s.push_str("__"); }
        s.push_str(&sanitize(&a.print()));
    }
    s
}

/// Rewrite one type-text occurrence: parse, substitute, print. Returns the new
/// text plus any generic instantiations discovered (to enqueue).
fn rewrite_text(text: &str, gen: &BTreeMap<String, StructDecl>) -> (String, Vec<(String, Vec<GTy>)>) {
    match GTy::parse(text) {
        Ok(t) => {
            // collect concrete (already-concrete at use sites) generic applications
            // from the ORIGINAL tree, then collapse for printing.
            let mut apps = Vec::new();
            t.collect_apps(gen, &mut apps);
            let sub = t.subst(&BTreeMap::new(), gen);
            (sub.print(), apps)
        }
        // If the type text isn't generic-parseable (shouldn't happen), leave it.
        Err(_) => (text.to_string(), Vec::new()),
    }
}

/// Run monomorphization over the program in place. Generic struct templates are
/// removed from the emitted set; concrete instances are appended.
fn monomorphize_structs(program: &mut Program) -> Result<(), String> {
    // Generic templates only (those with type params). Non-generic structs pass through.
    let mut gen: BTreeMap<String, StructDecl> = BTreeMap::new();
    let mut plain: Vec<StructDecl> = Vec::new();
    for sd in &program.structs {
        if sd.params.is_empty() { plain.push((*sd).clone()); } else { gen.insert(sd.name.clone(), (*sd).clone()); }
    }

    let mut work: Vec<(String, Vec<GTy>)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out_structs: Vec<StructDecl> = Vec::new();

    let gen_for_mangle = gen.clone();
    let mut enqueue = |apps: Vec<(String, Vec<GTy>)>, work: &mut Vec<(String, Vec<GTy>)>, seen: &mut BTreeSet<String>| {
        for (h, args) in apps {
            // collapse args to their concrete (mangled) names so this matches the
            // printed type text exactly.
            let cargs: Vec<GTy> = args.iter().map(|a| collapse(a, &gen_for_mangle)).collect();
            let name = mangle(&h, &cargs);
            if seen.insert(name) { work.push((h, cargs)); }
        }
    };

    // 1) Scan existing type texts to seed instantiations + rewrite them.
    for sd in &mut plain {
        let mut newfields = Vec::with_capacity(sd.fields.len());
        for (f, t) in &sd.fields {
            let (nt, apps) = rewrite_text(t, &gen);
            enqueue(apps, &mut work, &mut seen);
            newfields.push((f.clone(), nt));
        }
        sd.fields = newfields;
    }
    for f in &mut program.funcs {
        let mut np = Vec::with_capacity(f.params.len());
        for (pn, pt) in &f.params {
            let (nt, apps) = rewrite_text(pt, &gen);
            enqueue(apps, &mut work, &mut seen);
            np.push((pn.clone(), nt));
        }
        f.params = np;
        let (rt, apps) = rewrite_text(&f.ret_ty, &gen);
        enqueue(apps, &mut work, &mut seen);
        f.ret_ty = rt;
        rewrite_block(&mut f.body, &gen, &mut enqueue, &mut work, &mut seen);
    }

    // 2) Instantiate the worklist to a fixed point.
    while let Some((head, args)) = work.pop() {
        let tmpl = gen.get(&head).ok_or_else(|| format!("generics: unknown generic struct {}", head))?;
        if tmpl.params.len() != args.len() {
            return Err(format!("generics: {} expects {} type args, got {}", head, tmpl.params.len(), args.len()));
        }
        let map: BTreeMap<String, GTy> = tmpl.params.iter().cloned().zip(args.iter().cloned()).collect();
        let mut fields = Vec::with_capacity(tmpl.fields.len());
        for (fname, fty) in &tmpl.fields {
            let pt = GTy::parse(fty)?;
            // Collect concrete generic applications (params substituted but heads
            // kept), so transitive `Box<T>` -> `Box<i64>` is enqueued; then collapse
            // for the emitted field text.
            let kept = pt.subst_keep_heads(&map, &gen);
            let mut apps = Vec::new();
            kept.collect_apps(&gen, &mut apps);
            enqueue(apps, &mut work, &mut seen);
            let inst = pt.subst(&map, &gen);
            fields.push((fname.clone(), inst.print()));
        }
        out_structs.push(StructDecl { name: mangle(&head, &args), params: Vec::new(), fields });
    }

    plain.extend(out_structs);
    program.structs = plain;
    Ok(())
}

fn rewrite_block(
    b: &mut crate::frontend::Block,
    gen: &BTreeMap<String, StructDecl>,
    enqueue: &mut impl FnMut(Vec<(String, Vec<GTy>)>, &mut Vec<(String, Vec<GTy>)>, &mut BTreeSet<String>),
    work: &mut Vec<(String, Vec<GTy>)>,
    seen: &mut BTreeSet<String>,
) {
    for s in &mut b.stmts {
        match s {
            Stmt::Let { ty: Some(t), .. } | Stmt::LetDecl { ty: t, .. } => {
                let (nt, apps) = rewrite_text(t, gen);
                enqueue(apps, work, seen);
                *t = nt;
            }
            Stmt::If { then, els, .. } => {
                rewrite_block(then, gen, enqueue, work, seen);
                if let Some(e) = els { rewrite_block(e, gen, enqueue, work, seen); }
            }
            Stmt::While { body, .. } | Stmt::For { body, .. } => rewrite_block(body, gen, enqueue, work, seen),
            Stmt::Switch { arms, .. } => { for a in arms { rewrite_block(&mut a.body, gen, enqueue, work, seen); } }
            Stmt::Defer(inner) => { let mut one = crate::frontend::Block { stmts: alloc::vec![(**inner).clone()] }; rewrite_block(&mut one, gen, enqueue, work, seen); if let Some(s0) = one.stmts.pop() { **inner = s0; } }
            _ => {}
        }
    }
    // also rewrite let-with-annotation inside nested exprs? annotations only on stmts; done.
    let _ = Expr::Int(0);
    let _: &Func = &Func { name: String::new(), params: Vec::new(), ret_ty: String::new(), type_params: Vec::new(), body: crate::frontend::Block { stmts: Vec::new() }, is_export: false, is_gen: false };
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn parses_and_prints_generic_types() {
        let t = GTy::parse("Page<User>").unwrap();
        assert_eq!(t, GTy::App("Page".into(), vec![GTy::Prim("User".into())]));
        assert_eq!(t.print(), "Page<User>");
        let nested = GTy::parse("Box<Box<i64>>").unwrap();
        assert_eq!(nested.print(), "Box<Box<i64>>");
        let arr = GTy::parse("[Page<i64>; 4]").unwrap();
        assert_eq!(arr.print(), "[Page<i64>; 4]");
    }

    #[test]
    fn mangles_and_substitutes() {
        let args = vec![GTy::Prim("i64".into())];
        assert_eq!(mangle("Page", &args), "Page__i64");
    }

    #[test]
    fn monomorphizes_transitively() {
        let mut prog = crate::frontend::parse(
            "struct Box<T> { v: T } struct Page<T> { items: [T; 4], next: Box<T> } \
             fn main() -> i64 { let p: Page<i64>; return 0; }",
        ).unwrap();
        monomorphize(&mut prog).unwrap();
        let names: Vec<String> = prog.structs.iter().map(|s| s.name.clone()).collect();
        assert!(names.contains(&"Page__i64".to_string()), "names: {:?}", names);
        assert!(names.contains(&"Box__i64".to_string()), "names: {:?}", names);
        // concrete Page__i64 fields substituted
        let page = prog.structs.iter().find(|s| s.name == "Page__i64").unwrap();
        assert_eq!(page.fields[0].1, "[i64; 4]");
        assert_eq!(page.fields[1].1, "Box__i64");
        // the let annotation was rewritten
        match &prog.funcs[0].body.stmts[0] {
            crate::frontend::Stmt::LetDecl { ty: t, .. } => assert_eq!(t, "Page__i64"),
            s => panic!("unexpected {:?}", s),
        }
    }
}

/// Infer a generic function's type arguments from concrete call argument types.
/// Matches declared parameter type texts (which may reference the fn's type params)
/// against the argument's GTy; unifies `T` with the concrete type.
fn infer_type_args(
    fn_params: &[(String, String)],
    call_arg_tys: &[GTy],
    type_params: &[String],
) -> Result<BTreeMap<String, GTy>, String> {
    let mut map: BTreeMap<String, GTy> = BTreeMap::new();
    for ((_, ptext), aty) in fn_params.iter().zip(call_arg_tys.iter()) {
        let pty = GTy::parse(ptext)?;
        unify(&pty, aty, type_params, &mut map)?;
    }
    Ok(map)
}

fn unify(pat: &GTy, got: &GTy, tps: &[String], map: &mut BTreeMap<String, GTy>) -> Result<(), String> {
    match pat {
        GTy::Prim(n) if tps.iter().any(|t| t == n) => {
            match map.get(n) {
                Some(prev) if prev != got => Err(format!("generic `{}` bound to both {} and {}", n, prev.print(), got.print())),
                _ => { map.insert(n.clone(), got.clone()); Ok(()) }
            }
        }
        GTy::Prim(_) => Ok(()), // concrete expected; assume caller type-checks it
        GTy::Ref(a) => match got {
            GTy::Ref(b) => unify(a, b, tps, map),
            _ => Ok(()), // tolerate auto-ref at call sites; best effort
        },
        GTy::Arr(a, _) => match got {
            GTy::Arr(b, _) => unify(a, b, tps, map),
            _ => Ok(()),
        },
        GTy::App(h, args) => match got {
            GTy::App(gh, gargs) if gh == h && gargs.len() == args.len() => {
                for (a, b) in args.iter().zip(gargs.iter()) { unify(a, b, tps, map)?; }
                Ok(())
            }
            _ => Ok(()),
        },
    }
}

/// Collect, in one expression, the (concrete) type of any call argument we need for
/// inference. We approximate argument types from: integer/bool literals, variable
/// annotations (recorded in `env`), and field/index results (best-effort).
fn infer_arg_ty(e: &Expr, env: &BTreeMap<String, String>) -> Option<GTy> {
    match e {
        Expr::Int(_) => Some(GTy::Prim("i64".into())),
        Expr::Bool(_) => Some(GTy::Prim("bool".into())),
        Expr::Var(n) => env.get(n).and_then(|t| GTy::parse(t).ok()),
        Expr::AddrOf(inner) => infer_arg_ty(inner, env).map(|t| GTy::Ref(alloc::boxed::Box::new(t))),
        Expr::Unary { e, .. } => infer_arg_ty(e, env),
        Expr::Binary { lhs, .. } => infer_arg_ty(lhs, env),
        _ => None,
    }
}

/// Monomorphize generic FUNCTIONS: for each `fn f<T>(...)` template, scan all call
/// sites, infer type args, emit a concrete `<f>__<T>` function, and rewrite the
/// call to the mangled name. Runs to a fixed point (instances may call templates).
fn monomorphize_functions(program: &mut Program) -> Result<(), String> {
    // Templates: name -> index; strip them from the emitted set.
    let mut templates: BTreeMap<String, Func> = BTreeMap::new();
    let mut funcs: Vec<Func> = Vec::new();
    for f in program.funcs.drain(..) {
        if f.type_params.is_empty() { funcs.push(f); } else { templates.insert(f.name.clone(), f); }
    }
    if templates.is_empty() { program.funcs = funcs; return Ok(()); }

    // Worklist of concrete instances to emit; dedup by mangled name.
    struct Inst { name: String, work: Func, map: BTreeMap<String, GTy> }
    let mut queue: Vec<Inst> = Vec::new();
    let mut emitted: BTreeSet<String> = BTreeSet::new();

    // Rewrite one block: infer + rewrite generic-fn calls against `local_annot`.
    fn scan_block(
        b: &mut crate::frontend::Block,
        local_annot: &mut BTreeMap<String, String>,
        templates: &BTreeMap<String, Func>,
        queue: &mut Vec<Inst>,
        emitted: &mut BTreeSet<String>,
    ) -> Result<(), String> {
        for s in &mut b.stmts {
            match s {
                Stmt::Let { name, ty, init } => {
                    if let Some(t) = ty { local_annot.insert(name.clone(), t.clone()); }
                    scan_expr(init, local_annot, templates, queue, emitted)?;
                }
                Stmt::LetDecl { name, ty, .. } => {
                    local_annot.insert(name.clone(), ty.clone());
                }
                Stmt::Assign { value, .. } => scan_expr(value, local_annot, templates, queue, emitted)?,
                Stmt::Return(Some(e)) | Stmt::Expr(e) => scan_expr(e, local_annot, templates, queue, emitted)?,
                Stmt::FieldAssign { base, value, .. } => { scan_expr(base, local_annot, templates, queue, emitted)?; scan_expr(value, local_annot, templates, queue, emitted)?; }
                Stmt::IndexAssign { base, idx, value } => { scan_expr(base, local_annot, templates, queue, emitted)?; scan_expr(idx, local_annot, templates, queue, emitted)?; scan_expr(value, local_annot, templates, queue, emitted)?; }
                Stmt::If { cond, then, els } => {
                    scan_expr(cond, local_annot, templates, queue, emitted)?;
                    scan_block(then, local_annot, templates, queue, emitted)?;
                    if let Some(e) = els { scan_block(e, local_annot, templates, queue, emitted)?; }
                }
                Stmt::While { cond, body } => { scan_expr(cond, local_annot, templates, queue, emitted)?; scan_block(body, local_annot, templates, queue, emitted)?; }
                Stmt::For { body, .. } => scan_block(body, local_annot, templates, queue, emitted)?,
                Stmt::Switch { subject, arms } => {
                    scan_expr(subject, local_annot, templates, queue, emitted)?;
                    for a in arms { scan_block(&mut a.body, local_annot, templates, queue, emitted)?; }
                }
                Stmt::Defer(inner) => {
                    let mut one = crate::frontend::Block { stmts: alloc::vec![(**inner).clone()] };
                    scan_block(&mut one, local_annot, templates, queue, emitted)?;
                    if let Some(s0) = one.stmts.pop() { **inner = s0; }
                }
                _ => {}
            }
        }
        Ok(())
    }
    fn scan_expr(
        e: &mut Expr,
        local_annot: &BTreeMap<String, String>,
        templates: &BTreeMap<String, Func>,
        queue: &mut Vec<Inst>,
        emitted: &mut BTreeSet<String>,
    ) -> Result<(), String> {
        match e {
            Expr::Call { name, args } => {
                for a in args.iter_mut() { scan_expr(a, local_annot, templates, queue, emitted)?; }
                if let Some(tmpl) = templates.get(name) {
                    let arg_tys: Vec<GTy> = args.iter().filter_map(|a| infer_arg_ty(a, local_annot)).collect();
                    // require an inference for every type param
                    let map = infer_type_args(&tmpl.params, &arg_tys, &tmpl.type_params)?;
                    let ordered: Vec<GTy> = tmpl.type_params.iter()
                        .map(|p| map.get(p).cloned().ok_or_else(|| format!("generics: cannot infer type arg `{}` for call to `{}`", p, name)))
                        .collect::<Result<_, _>>()?;
                    let mangled = format!("{}__{}", name, ordered.iter().map(|t| sanitize(&t.print())).collect::<Vec<_>>().join("__"));
                    if emitted.insert(mangled.clone()) {
                        let inst = instantiate_fn(tmpl, &mangled, &map)?;
                        queue.push(Inst { name: mangled.clone(), work: inst, map });
                    }
                    *name = mangled;
                }
                Ok(())
            }
            Expr::PathCall { args, .. } => { for a in args.iter_mut() { scan_expr(a, local_annot, templates, queue, emitted)?; } Ok(()) }
            Expr::Binary { lhs, rhs, .. } => { scan_expr(lhs, local_annot, templates, queue, emitted)?; scan_expr(rhs, local_annot, templates, queue, emitted) }
            Expr::Unary { e, .. } | Expr::AddrOf(e) => scan_expr(e, local_annot, templates, queue, emitted),
            Expr::Field { base, .. } => scan_expr(base, local_annot, templates, queue, emitted),
            Expr::Index { base, idx } => { scan_expr(base, local_annot, templates, queue, emitted)?; scan_expr(idx, local_annot, templates, queue, emitted) }
            _ => Ok(()),
        }
    }

    // Seed: scan existing non-generic functions (and later, emitted instances).
    for f in &mut funcs {
        let mut annot: BTreeMap<String, String> = f.params.iter().cloned().collect();
        scan_block(&mut f.body, &mut annot, &templates, &mut queue, &mut emitted)?;
    }
    while let Some(inst) = queue.pop() {
        let mut instance = inst.work;
        let mut annot: BTreeMap<String, String> = instance.params.iter().cloned().collect();
        scan_block(&mut instance.body, &mut annot, &templates, &mut queue, &mut emitted)?;
        funcs.push(instance);
        let _ = inst.map;
    }
    program.funcs = funcs;
    Ok(())
}

/// Substitute type params in a function template to produce a concrete instance.
fn instantiate_fn(tmpl: &Func, name: &str, map: &BTreeMap<String, GTy>) -> Result<Func, String> {
    let empty_gen = BTreeMap::new();
    let subst_text = |t: &str| -> String {
        match GTy::parse(t) {
            Ok(g) => g.subst(map, &empty_gen).print(),
            Err(_) => t.to_string(),
        }
    };
    let params = tmpl.params.iter().map(|(n, t)| (n.clone(), subst_text(t))).collect();
    let ret_ty = subst_text(&tmpl.ret_ty);
    let mut body = tmpl.body.clone();
    subst_block_types(&mut body, &subst_text);
    Ok(Func { name: name.to_string(), params, ret_ty, type_params: Vec::new(), body, is_export: false, is_gen: false })
}

fn subst_block_types(b: &mut crate::frontend::Block, f: &impl Fn(&str) -> String) {
    for s in &mut b.stmts {
        match s {
            Stmt::Let { ty: Some(t), .. } | Stmt::LetDecl { ty: t, .. } => { *t = f(t); }
            Stmt::If { then, els, .. } => { subst_block_types(then, f); if let Some(e) = els { subst_block_types(e, f); } }
            Stmt::While { body, .. } | Stmt::For { body, .. } => subst_block_types(body, f),
            Stmt::Switch { arms, .. } => { for a in arms { subst_block_types(&mut a.body, f); } }
            Stmt::Defer(inner) => { let mut one = crate::frontend::Block { stmts: alloc::vec![(**inner).clone()] }; subst_block_types(&mut one, f); if let Some(s0) = one.stmts.pop() { **inner = s0; } }
            _ => {}
        }
    }
}

/// Full generics pass: structs first (so fn param types can name concrete structs),
/// then functions.
pub fn monomorphize(program: &mut Program) -> Result<(), String> {
    monomorphize_structs(program)?;
    monomorphize_functions(program)?;
    // second struct pass: fn instantiation may have introduced new struct types.
    monomorphize_structs(program)?;
    Ok(())
}
