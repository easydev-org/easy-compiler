//! Lower the Flint AST ([`crate::frontend`]) to the canonical SSA IR.
//!
//! On-ramp for retiring Flint's dedicated `backend.rs` (AST→cranelift). This module covers
//! the **scalar subset** — ints/bools, arithmetic/compare, locals, `if`/`while`, function
//! calls, `return`, and `print` — and returns `Err` for the rich features (structs, refs,
//! arrays, switch, defer, imports, fibers, atomics) so callers keep using `backend.rs` for
//! those. It proves Flint's front-end can produce SSA and wires the scalar path into the one
//! pipeline. Variables use the `FnBuilder`'s own environment so `if`/`while` thread live
//! values through block parameters automatically.

use crate::frontend::{BinOp, Block, Expr, Func, Program, Stmt};
use crate::ssa::{BinOp as SBin, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

fn sbin(op: &BinOp) -> SBin {
    match op {
        BinOp::Add => SBin::Add,
        BinOp::Sub => SBin::Sub,
        BinOp::Mul => SBin::Mul,
        BinOp::Div => SBin::Div,
        BinOp::Rem => SBin::Mod,
        BinOp::Eq => SBin::Eq,
        BinOp::Ne => SBin::Ne,
        BinOp::Lt => SBin::Lt,
        BinOp::Gt => SBin::Gt,
        BinOp::Le => SBin::Le,
        BinOp::Ge => SBin::Ge,
    }
}

fn lower_expr(b: &mut Sb, e: &Expr, fns: &BTreeMap<String, u16>) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Var(n) => b.load(n).map_err(|x| format!("flint ssa: {}", x))?,
        Expr::Unary { neg, e } => {
            let a = lower_expr(b, e, fns)?;
            if *neg { b.neg(a) } else { a }
        }
        Expr::Binary { op, lhs, rhs } => {
            let a = lower_expr(b, lhs, fns)?;
            let c = lower_expr(b, rhs, fns)?;
            b.bin(sbin(op), a, c)
        }
        Expr::Call { name, args } => {
            if name == "print" {
                let a = lower_expr(b, args.get(0).ok_or("print needs an arg")?, fns)?;
                b.print(a);
                b.const_i64(0)
            } else if let Some(fi) = fns.get(name) {
                let mut regs = Vec::new();
                for a in args { regs.push(lower_expr(b, a, fns)?); }
                b.call(*fi, &regs, STy::I64)
            } else {
                return Err(format!("flint ssa: unknown function `{}`", name));
            }
        }
        Expr::Field { .. } | Expr::AddrOf(_) | Expr::Index { .. } | Expr::PathCall { .. } =>
            return Err("flint ssa: non-scalar expr (struct/ref/array/module) not in subset".into()),
    })
}

fn lower_block(b: &mut Sb, blk: &Block, fns: &BTreeMap<String, u16>) -> Result<(), String> {
    for s in &blk.stmts { lower_stmt(b, s, fns)?; }
    Ok(())
}

fn lower_stmt(b: &mut Sb, s: &Stmt, fns: &BTreeMap<String, u16>) -> Result<(), String> {
    match s {
        Stmt::Let { name, init, .. } => {
            let r = lower_expr(b, init, fns)?;
            b.define(name, r);
        }
        Stmt::LetDecl { name, ty } => {
            if ty.contains("ref") || ty.contains('[') || ty.chars().next().map(|c| c.is_uppercase()).unwrap_or(false) {
                return Err("flint ssa: declared non-scalar local not in subset".into());
            }
            let r = b.const_i64(0);
            b.define(name, r);
        }
        Stmt::Assign { name, value } => {
            let r = lower_expr(b, value, fns)?;
            b.define(name, r);
        }
        Stmt::If { cond, then, els } => {
            let c = lower_expr(b, cond, fns)?;
            let then_b = then.clone();
            let els_b = els.clone();
            b.if_else(c,
                |bb| lower_block(bb, &then_b, fns).map_err(crate::ssa::SsaError::Msg),
                |bb| match &els_b { Some(e) => lower_block(bb, e, fns).map_err(crate::ssa::SsaError::Msg), None => Ok(()) },
            ).map_err(|e| format!("{}", e))?;
        }
        Stmt::While { cond, body } => {
            let cond2 = cond.clone();
            let body2 = body.clone();
            b.while_loop(
                |bb| lower_expr(bb, &cond2, fns).map_err(crate::ssa::SsaError::Msg),
                |bb| lower_block(bb, &body2, fns).map_err(crate::ssa::SsaError::Msg),
            ).map_err(|e| format!("{}", e))?;
        }
        Stmt::Return(e) => {
            let r = match e { Some(x) => lower_expr(b, x, fns)?, None => b.const_i64(0) };
            b.ret(r);
        }
        Stmt::Expr(e) => { let _ = lower_expr(b, e, fns)?; }
        Stmt::Break | Stmt::Continue => return Err("flint ssa: break/continue not in subset".into()),
        Stmt::Defer(_) | Stmt::Switch { .. } | Stmt::For { .. } | Stmt::Import { .. }
        | Stmt::FieldAssign { .. } | Stmt::IndexAssign { .. } =>
            return Err("flint ssa: statement not in scalar subset".into()),
    }
    Ok(())
}

/// Lower a Flint program to the canonical SSA IR (scalar subset).
pub fn lower_ssa(src: &str) -> Result<SP, String> {
    let prog: Program = crate::frontend::parse(src)?;
    let mut order: Vec<&Func> = prog.funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: BTreeMap<String, u16> = BTreeMap::new();
    for (i, f) in order.iter().enumerate() {
        if !f.type_params.is_empty() { return Err("flint ssa: generics not in subset".into()); }
        idx.insert(f.name.clone(), i as u16);
    }
    let mut pb = SPB::new();
    for f in &order {
        let params: Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        lower_block(&mut b, &f.body, &idx)?;
        pb.add(b.finish());
    }
    pb.build()
}
