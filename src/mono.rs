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
pub fn monomorphize(program: &mut Program) -> Result<(), String> {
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
    let _: &Func = &Func { name: String::new(), params: Vec::new(), ret_ty: String::new(), body: crate::frontend::Block { stmts: Vec::new() }, is_export: false };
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
