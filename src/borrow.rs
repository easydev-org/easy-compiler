//! Lightweight static escape ("borrow") checks.
//!
//! Flint is Zig-like: it has `ref T`, value semantics and `defer`, but **no full
//! borrow checker**. What it *can* check cheaply and soundly is the documented
//! hazard behind `ref`: **a reference to a function-local must not outlive that
//! function's frame.** This pass rejects the two ways to cause a dangling
//! reference:
//!
//!   1. `return <ref-to-local>` — returning an address of (or a ref variable
//!      holding an address of) a local of the current function.
//!   2. storing a ref-to-local *into caller-owned memory* (through a `ref`
//!      parameter) — the caller would keep a pointer into a dead frame.
//!
//! This is intentionally a *may* analysis restricted to definite-locals, so it
//! never rejects legitimate code (e.g. returning a caller-owned `ref` param, or
//! a local struct that keeps a ref to another local — both die together).
//!
//! Deliberately out of scope (documented limitations): references obtained from
//! struct fields or call results are treated as "unknown" origin and not
//! flagged; full use-after-free typing is what Rust's borrow checker does.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::frontend::{Block, Expr, Func, Program, Stmt};

/// Where a `ref` value points, relative to the function whose body we check.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Origin {
    /// Address of a stack local of *this* function — must not escape.
    Local,
    /// Caller-owned memory (a `ref` / by-value struct parameter).
    Caller,
    /// Unknown provenance (field load, call result, ...). Never flagged.
    Unknown,
}

#[derive(Default)]
struct Env {
    /// name -> origin for ref-typed local variables.
    refs: BTreeMap<String, Origin>,
    /// every declared local name (addressable → `&name` is a Local address).
    locals: BTreeSet<String>,
}

struct Checker<'a> {
    /// parameters of the function being checked: name -> is_ref.
    params: &'a BTreeMap<String, bool>,
    func: &'a str,
}

fn join(a: Origin, b: Origin) -> Origin {
    // "may be Local" dominates: if a variable can ever hold a local address, we
    // keep Local so a later return/store is flagged.
    if a == Origin::Local || b == Origin::Local {
        Origin::Local
    } else if a == Origin::Unknown || b == Origin::Unknown {
        Origin::Unknown
    } else {
        Origin::Caller
    }
}

impl<'a> Checker<'a> {
    /// Origin of a *ref-typed* expression, or None if the expression is not
    /// statically known to be a reference.
    fn origin_of(&self, e: &Expr, env: &Env) -> Option<Origin> {
        match e {
            Expr::AddrOf(inner) => Some(self.addr_origin(inner, env)),
            Expr::Var(n) => {
                if let Some(o) = env.refs.get(n) {
                    Some(*o)
                } else if self.params.get(n).copied() == Some(true) {
                    Some(Origin::Caller)
                } else {
                    None
                }
            }
            // field/element loads, call results (incl. cross-module) and other
            // expressions: provenance unknown → not a definite local, never flagged.
            _ => None,
        }
    }

    /// Origin of the *storage* whose address `&e` / a write would designate.
    fn addr_origin(&self, e: &Expr, env: &Env) -> Origin {
        match e {
            Expr::Var(n) => {
                if self.params.contains_key(n) {
                    // a parameter's storage is caller memory (ref pointer, or a
                    // by-value struct that arrives as a pointer into the caller).
                    Origin::Caller
                } else if env.locals.contains(n) {
                    Origin::Local
                } else {
                    Origin::Unknown
                }
            }
            // address of `base.field` / `base[i]` is rooted at `base`.
            Expr::Field { base, .. } => self.addr_origin(base, env),
            Expr::Index { base, .. } => self.addr_origin(base, env),
            Expr::AddrOf(inner) => self.addr_origin(inner, env),
            _ => Origin::Unknown,
        }
    }

    fn check_store(&self, base: &Expr, value: &Expr, env: &Env) -> Result<(), String> {
        let dest = self.addr_origin(base, env);
        if dest == Origin::Caller {
            if self.origin_of(value, env) == Some(Origin::Local) {
                return Err(format!(
                    "flint: in `{}`: storing a reference to a local into caller-owned memory \
                     (`{}`) would outlive the frame and dangle",
                    self.func, describe(base)
                ));
            }
        }
        Ok(())
    }

    fn check_stmt(&self, s: &Stmt, env: &mut Env) -> Result<(), String> {
        match s {
            Stmt::Let { name, ty, init } => {
                let o = self.origin_of(init, env);
                env.locals.insert(name.clone());
                if let Some(o) = o {
                    env.refs.insert(name.clone(), o);
                } else if let Some(t) = ty {
                    // explicitly typed ref binding, e.g. `let p: ref [i64; N] = addr;`
                    if t.trim_start().starts_with("ref ") {
                        env.refs.insert(name.clone(), Origin::Unknown);
                    }
                }
            }
            Stmt::LetDecl { name, ty } => {
                env.locals.insert(name.clone());
                if ty.trim_start().starts_with("ref ") {
                    env.refs.insert(name.clone(), Origin::Unknown);
                }
            }
            Stmt::Assign { name, value } => {
                let vo = self.origin_of(value, env);
                if let (Some(old), Some(new)) = (env.refs.get(name).copied(), vo) {
                    env.refs.insert(name.clone(), join(old, new));
                }
            }
            Stmt::FieldAssign { base, value, .. } => self.check_store(base, value, env)?,
            Stmt::IndexAssign { base, value, .. } => self.check_store(base, value, env)?,
            Stmt::If { then, els, .. } => {
                self.check_block(then, env)?;
                if let Some(e) = els {
                    self.check_block(e, env)?;
                }
            }
            Stmt::While { body, .. } => self.check_block(body, env)?,
            Stmt::Return(Some(e)) => {
                if self.origin_of(e, env) == Some(Origin::Local) {
                    return Err(format!(
                        "flint: in `{}`: returning a reference to a local (`{}`) — it is freed \
                         when the function returns and would dangle",
                        self.func, describe(e)
                    ));
                }
            }
            Stmt::Return(None) => {}
            Stmt::Yield(e) => { let _ = e; }
            Stmt::Expr(e) => {
                let _ = self.origin_of(e, env);
            }
            Stmt::Defer(inner) => self.check_stmt(inner, env)?,
            Stmt::Break | Stmt::Continue => {}
            Stmt::Switch { subject, arms } => {
                let _ = self.origin_of(subject, env);
                for arm in arms {
                    self.check_block(&arm.body, env)?;
                }
            }
            Stmt::For { body, .. } => self.check_block(body, env)?,
            Stmt::Import { .. } => {}
        }
        Ok(())
    }

    fn check_block(&self, b: &Block, env: &mut Env) -> Result<(), String> {
        for s in &b.stmts {
            self.check_stmt(s, env)?;
        }
        Ok(())
    }
}

fn describe(e: &Expr) -> String {
    match e {
        Expr::Var(n) => n.clone(),
        Expr::AddrOf(inner) => format!("&{}", describe(inner)),
        Expr::Field { base, field } => format!("{}.{}", describe(base), field),
        Expr::Index { base, .. } => format!("{}[...]", describe(base)),
        _ => "<expr>".to_string(),
    }
}

fn check_func(f: &Func) -> Result<(), String> {
    let mut params: BTreeMap<String, bool> = BTreeMap::new();
    for (name, ty) in &f.params {
        params.insert(name.clone(), ty.trim_start().starts_with("ref "));
    }
    let checker = Checker { params: &params, func: &f.name };
    let mut env = Env::default();
    checker.check_block(&f.body, &mut env)
}

/// Run the escape checks for a whole program; returns the first violation.
pub fn check(program: &Program) -> Result<(), String> {
    let mut errors: Vec<String> = Vec::new();
    for f in &program.funcs {
        if let Err(e) = check_func(f) {
            errors.push(e);
        }
    }
    if let Some(first) = errors.into_iter().next() {
        Err(first)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::parse;

    fn check_src(src: &str) -> Result<(), String> {
        let p = parse(src).unwrap();
        check(&p)
    }

    #[test]
    fn accepts_writes_through_ref_param() {
        // bumping integer fields of a caller struct is fine.
        assert!(check_src(
            "struct S { a: i64 } fn f(p: ref S) { p.a = 1; } fn main() -> i64 { return 0; }"
        )
        .is_ok());
    }

    #[test]
    fn rejects_returning_address_of_local() {
        let e = check_src(
            "struct S { a: i64 } fn f() -> i64 { let s: S; return &s; } fn main() -> i64 { return 0; }",
        );
        assert!(e.is_err(), "expected escape error");
        assert!(e.unwrap_err().contains("returning a reference to a local"));
    }

    #[test]
    fn rejects_returning_ref_local_that_aliases_a_local() {
        // taint through `let r = &s; return r;`
        let e = check_src(
            "struct S { a: i64 } fn f() -> i64 { let s: S; let r = &s; return r; } fn main() -> i64 { return 0; }",
        );
        assert!(e.is_err(), "expected escape error");
    }

    #[test]
    fn rejects_storing_local_ref_into_caller_memory() {
        let e = check_src(
            "struct Node { next: ref Node } \
             fn f(p: ref Node) { let s: Node; p.next = &s; } \
             fn main() -> i64 { return 0; }",
        );
        assert!(e.is_err(), "expected escape error");
        assert!(e.unwrap_err().contains("caller-owned memory"));
    }

    #[test]
    fn accepts_returning_a_ref_param() {
        // returning caller-owned memory is safe.
        assert!(check_src(
            "struct S { a: i64 } fn f(p: ref S) -> i64 { return p.a; } fn main() -> i64 { return 0; }"
        )
        .is_ok());
    }

    #[test]
    fn accepts_local_keeping_ref_to_another_local() {
        // both locals die together — not an escape.
        assert!(check_src(
            "struct Node { next: ref Node, v: i64 } \
             fn f() -> i64 { let a: Node; let b: Node; a.next = &b; return a.v; } \
             fn main() -> i64 { return 0; }"
        )
        .is_ok());
    }
}
