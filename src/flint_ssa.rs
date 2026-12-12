//! Lower the Flint AST ([`crate::frontend`]) to the canonical SSA IR.
//!
//! On-ramp for retiring Flint's dedicated `backend.rs` (AST→cranelift). Coverage:
//!   * scalars: int/bool, arithmetic/compare, locals, `if`/`while`, fn calls, `return`, `print`;
//!   * **structs/refs**: a struct value is an SSA identity object (mutable fields); `let x: S`
//!     allocates, `x.f` / `x.f = v` are ObjGet/ObjSet, `&x` is `x` (objects are references);
//!   * **fixed arrays** `[T; N]`: an SSA numeric array (ArrOp zeros + index get/set).
//!
//! Scalar variables live in the `FnBuilder`'s environment (so `if`/`while` thread them through
//! block parameters); aggregate (struct/array) variables are identity values whose register is
//! stable, tracked in a side map. Unsupported: generics, switch, defer, imports, fibers,
//! atomics, dynamic `Vec`, module path-calls (those keep using `backend.rs`).

use crate::frontend::{BinOp, Block, Expr, Func, Program, Stmt, SwitchArm, SwitchPat};
use crate::ssa::{BinOp as SBin, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

fn sbin(op: &BinOp) -> SBin {
    match op {
        BinOp::Add => SBin::Add, BinOp::Sub => SBin::Sub, BinOp::Mul => SBin::Mul,
        BinOp::Div => SBin::Div, BinOp::Rem => SBin::Mod,
        BinOp::Eq => SBin::Eq, BinOp::Ne => SBin::Ne, BinOp::Lt => SBin::Lt,
        BinOp::Gt => SBin::Gt, BinOp::Le => SBin::Le, BinOp::Ge => SBin::Ge,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind { Struct, Array, RawArr, List }

/// Aggregates (struct/array) are identity values with a stable register; tracked here.
struct Agg { kinds: BTreeMap<String, (Reg, Kind, Vec<(String, i64, String)>)> }

struct Cx<'a> {
    fns: &'a BTreeMap<String, u16>,
    structs: &'a BTreeMap<String, Vec<(String, i64, String)>>,
    aggs: Agg,
    /// Active defers (outermost..innermost, in registration order). A block records its base
    /// length on entry, runs its own tail LIFO on exit; `return` unwinds the whole stack LIFO.
    defer_stack: Vec<Stmt>,
    /// integer kind per scalar local: 0=signed, 1=unsigned, 2=byte(u8-truncate)
    int_kind: BTreeMap<String, u8>,
}

fn expr_unsigned(e: &Expr, cx: &Cx) -> bool {
    match e { Expr::Var(n) => matches!(cx.int_kind.get(n), Some(1) | Some(2)), _ => false }
}

fn lower_expr(b: &mut Sb, e: &Expr, cx: &mut Cx) -> Result<Reg, String> {
    Ok(match e {
        Expr::Int(i) => b.const_i64(*i),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Lambda(_, _) => return Err("flint ssa: a lambda is only valid as a map/filter/fold argument".into()),
        Expr::Closure(fi) => b.make_closure(*fi, &[]),
        Expr::MapLit(items) => {
            let mut regs = Vec::new();
            for (k, v) in items { regs.push(lower_expr(b, k, cx)?); regs.push(lower_expr(b, v, cx)?); }
            b.coll_op(crate::ssa::CollOp::NewDict, &regs)
        }
        Expr::Method { recv, name, args } => {
            let rv = lower_expr(b, recv, cx)?;
            // map/filter/fold take an inline lambda — expand as a loop (no closure runtime).
            let lam_ix = if matches!(name.as_str(), "map" | "filter" | "fold") {
                args.iter().position(|a| matches!(a, Expr::Lambda(..)))
            } else { None };
            if let Some(li) = lam_ix {
                let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => unreachable!() };
                let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                let r2 = rv; let r3 = rv;
                if name == "fold" {
                    let init_ix = if li == 0 { 1 } else { 0 };
                    let init = lower_expr(b, args.get(init_ix).ok_or("fold needs an initial value")?, cx)?;
                    let accv = b.ref_new(init);
                    let an = params.first().cloned().unwrap_or_else(|| String::from("__a"));
                    let xn = params.get(1).cloned().unwrap_or_else(|| String::from("__x"));
                    let cx2 = Cx { fns: cx.fns, structs: cx.structs, aggs: Agg { kinds: cx.aggs.kinds.clone() }, defer_stack: cx.defer_stack.clone(), int_kind: cx.int_kind.clone() };
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(SBin::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::DictGet, &[r2, i]);
                            let cur = bb.ref_get(accv);
                            bb.define(&an, cur); bb.define(&xn, elem);
                            let mut cxi = Cx { fns: cx2.fns, structs: cx2.structs, aggs: Agg { kinds: cx2.aggs.kinds.clone() }, defer_stack: cx2.defer_stack.clone(), int_kind: cx2.int_kind.clone() };
                            let r3v = lower_expr(bb, &body, &mut cxi).map_err(crate::ssa::SsaError::Msg)?;
                            bb.ref_set(accv, r3v);
                            let one = bb.const_i64(1); let ni = bb.bin(SBin::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    return Ok(b.ref_get(accv));
                }
                let pn = params.first().cloned().unwrap_or_else(|| String::from("__x"));
                let cx2 = Cx { fns: cx.fns, structs: cx.structs, aggs: Agg { kinds: cx.aggs.kinds.clone() }, defer_stack: cx.defer_stack.clone(), int_kind: cx.int_kind.clone() };
                let nm = name.clone();
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(SBin::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(crate::ssa::CollOp::DictGet, &[r3, i]);
                        bb.define(&pn, elem);
                        let mut cxi = Cx { fns: cx2.fns, structs: cx2.structs, aggs: Agg { kinds: cx2.aggs.kinds.clone() }, defer_stack: cx2.defer_stack.clone(), int_kind: cx2.int_kind.clone() };
                        let res = lower_expr(bb, &body, &mut cxi).map_err(crate::ssa::SsaError::Msg)?;
                        match nm.as_str() {
                            "map" => { bb.builtin(B::Append, &[acc, res], STy::Unit); }
                            _ => { bb.if_else(res, |c| { c.builtin(B::Append, &[acc, elem], STy::Unit); Ok(()) }, |_| Ok(()))?; }
                        }
                        let one = bb.const_i64(1); let ni = bb.bin(SBin::Add, i, one); bb.ref_set(icell, ni); Ok(())
                    },
                ).map_err(|e| format!("{}", e))?;
                return Ok(acc);
            }
            let mut aregs = Vec::new();
            for a in args { aregs.push(lower_expr(b, a, cx)?); }
            use crate::ir::B;
            match name.as_str() {
                "len" | "size" => b.coll_op(crate::ssa::CollOp::Len, &[rv]),
                "get" => b.coll_op(crate::ssa::CollOp::DictGet, &[rv, aregs[0]]),
                "first" => { let z = b.const_i64(0); b.coll_op(crate::ssa::CollOp::DictGet, &[rv, z]) }
                "last" => { let ln = b.coll_op(crate::ssa::CollOp::Len, &[rv]); let one = b.const_i64(1); let ix = b.bin(SBin::Sub, ln, one); b.coll_op(crate::ssa::CollOp::DictGet, &[rv, ix]) }
                "sum" => b.builtin(B::Sum, &[rv], STy::I64),
                "min" => b.builtin(B::MinList, &[rv], STy::I64),
                "max" => b.builtin(B::MaxList, &[rv], STy::I64),
                "count" => { if aregs.is_empty() { b.coll_op(crate::ssa::CollOp::Len, &[rv]) } else { b.builtin(B::Count, &[rv, aregs[0]], STy::I64) } }
                "contains" => b.builtin(B::Contains, &[rv, aregs[0]], STy::Bool),
                "indexOf" | "index_of" => b.builtin(B::IndexOf, &[rv, aregs[0]], STy::I64),
                "insert" | "put" => { b.coll_op(crate::ssa::CollOp::DictSet, &[rv, aregs[0], aregs[1]]); rv }
                "keys" => b.builtin(B::Keys, &[rv], STy::Unit),
                "values" => b.builtin(B::Values, &[rv], STy::Unit),
                "zip" => b.builtin(B::Zip, &[rv, aregs[0]], STy::Unit),
                "enumerate" => b.builtin(B::Enumerate, &[rv], STy::Unit),
                "distinct" => {
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    let list = rv;
                    b.while_loop(|bb| { let i = bb.ref_get(icell); Ok(bb.bin(SBin::Lt, i, len)) },
                        |bb| { let i = bb.ref_get(icell); let elem = bb.coll_op(crate::ssa::CollOp::DictGet, &[list, i]);
                            let idx = bb.builtin(B::IndexOf, &[acc, elem], STy::I64); let z = bb.const_i64(0); let pres = bb.bin(SBin::Ge, idx, z);
                            bb.if_else(pres, |_| Ok(()), |c| { c.builtin(B::Append, &[acc, elem], STy::Unit); Ok(()) })?;
                            let one = bb.const_i64(1); let ni = bb.bin(SBin::Add, i, one); bb.ref_set(icell, ni); Ok(()) }).map_err(|e| format!("{}", e))?;
                    acc
                }
                "take" | "drop" | "skip" => {
                    let n = aregs[0]; let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let is_take = name == "take"; let zero = b.const_i64(0); let start = if is_take { zero } else { n };
                    let list = rv; let end_cell = b.ref_new(len);
                    if is_take { let lt = b.bin(SBin::Lt, n, len); b.if_else(lt, |c| { c.ref_set(end_cell, n); Ok(()) }, |c| { c.ref_set(end_cell, len); Ok(()) }).map_err(|e| format!("{}", e))?; }
                    let end = b.ref_get(end_cell); let icell = b.ref_new(start); let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(|bb| { let i = bb.ref_get(icell); Ok(bb.bin(SBin::Lt, i, end)) },
                        |bb| { let i = bb.ref_get(icell); let elem = bb.coll_op(crate::ssa::CollOp::DictGet, &[list, i]);
                            bb.builtin(B::Append, &[acc, elem], STy::Unit);
                            let one = bb.const_i64(1); let ni = bb.bin(SBin::Add, i, one); bb.ref_set(icell, ni); Ok(()) }).map_err(|e| format!("{}", e))?;
                    acc
                }
                "reversed" | "reverse" => b.builtin(B::Reversed, &[rv], STy::Unit),
                "isEmpty" | "is_empty" => { let ln = b.coll_op(crate::ssa::CollOp::Len, &[rv]); let z = b.const_i64(0); b.bin(SBin::Eq, ln, z) }
                "upper" | "uppercase" => b.builtin(B::Upper, &[rv], STy::Str),
                "lower" | "lowercase" => b.builtin(B::Lower, &[rv], STy::Str),
                "trim" => b.builtin(B::Strip, &[rv], STy::Str),
                "find" => b.builtin(B::Find, &[rv, aregs[0]], STy::I64),
                other => return Err(format!("flint ssa: unknown method `{}`", other)),
            }
        }
        // `[a, b, c]` -> a heap list (shared CollOp::NewList, like every core language).
        Expr::ArrayLit(items) => {
            let mut regs = Vec::new();
            for it in items { regs.push(lower_expr(b, it, cx)?); }
            b.coll_op(crate::ssa::CollOp::NewList, &regs)
        }
        Expr::Var(n) => {
            if let Some((r, _, _)) = cx.aggs.kinds.get(n) {
                *r
            } else {
                b.load(n).map_err(|x| format!("flint ssa: {}", x))?
            }
        }
        Expr::Unary { neg, e } => { let a = lower_expr(b, e, cx)?; if *neg { b.neg(a) } else { a } }
        Expr::Binary { op, lhs, rhs } => {
            let a = lower_expr(b, lhs, cx)?;
            let c = lower_expr(b, rhs, cx)?;
            let mut o = sbin(op);
            if expr_unsigned(lhs, cx) || expr_unsigned(rhs, cx) {
                use crate::frontend::BinOp::*;
                o = match op {
                    Div => crate::ssa::BinOp::DivU,
                    Rem => crate::ssa::BinOp::ModU,
                    Lt => crate::ssa::BinOp::LtU,
                    Gt => crate::ssa::BinOp::GtU,
                    Le => crate::ssa::BinOp::LeU,
                    Ge => crate::ssa::BinOp::GeU,
                    _ => o,
                };
            }
            b.bin(o, a, c)
        }
        Expr::AddrOf(inner) => match &**inner {
            Expr::Field { base, field } => match &**base {
                Expr::Var(n) => {
                    let (r, k, fl) = cx.aggs.kinds.get(n).cloned().ok_or_else(|| format!("&field on unknown `{}`", n))?;
                    if k != Kind::Struct { return Err("flint ssa: &field on non-struct".into()); }
                    field_addr(b, r, &fl, field).ok_or_else(|| format!("no field `{}`", field))?
                }
                _ => return Err("flint ssa: &nested-field not in subset".into()),
            },
            // `&arr[i]` -> the ELEMENT ADDRESS (base + idx*8), not the loaded value.
            Expr::Index { base, idx } => match &**base {
                Expr::Var(n) => {
                    let (r, k, _fl) = cx.aggs.kinds.get(n).cloned().ok_or_else(|| format!("&index on unknown `{}`", n))?;
                    if k != Kind::RawArr { return Err("flint ssa: &index on non-ref-array".into()); }
                    let ir = lower_expr(b, idx, cx)?;
                    let eight = b.const_i64(8);
                    let off = b.bin(SBin::Mul, ir, eight);
                    b.bin(SBin::Add, r, off)
                }
                _ => return Err("flint ssa: &nested-index not in subset".into()),
            },
            _ => lower_expr(b, inner, cx)?,
        },
        Expr::Field { base, field } => {
            // nested-safe: struct_lvalue_addr walks Var / nested Field chains
            let (r, fl) = struct_lvalue_addr(b, base, cx)?;
            let addr = field_addr(b, r, &fl, field).ok_or_else(|| format!("no field `{}`", field))?;
            b.mem_load(addr)
        }
        Expr::Index { base, idx } => match &**base {
            Expr::Var(n) => {
                let (r, k, _fl) = cx.aggs.kinds.get(n).cloned().ok_or_else(|| format!("index on unknown `{}`", n))?;
                let ir = lower_expr(b, idx, cx)?;
                match k {
                    Kind::RawArr => {
                        // address-backed array: load i64 at addr + idx*8
                        let eight = b.const_i64(8);
                        let off = b.bin(SBin::Mul, ir, eight);
                        let addr = b.bin(SBin::Add, r, off);
                        b.mem_load(addr)
                    }
                    Kind::List => {
                        // dynamic list element (DictGet reads lists/strings faithfully)
                        b.coll_op(crate::ssa::CollOp::DictGet, &[r, ir])
                    }
                    Kind::Array => {
                        let one = b.const_i64(1);
                        let ir1 = b.bin(SBin::Add, ir, one);
                        b.arr_index(&[r, ir1])
                    }
                    _ => return Err("flint ssa: index on non-array".into()),
                }
            }
            // m.field[i] : a fixed-array struct field, indexed (0-based) -> MemLoad
            Expr::Field { base: rbase, field } => {
                let rn = match &**rbase { Expr::Var(n) => n.clone(), _ => return Err("index.mfield base must be var".into()) };
                let (rb, k, fl) = cx.aggs.kinds.get(&rn).cloned().ok_or_else(|| format!("index on unknown `{}`", rn))?;
                if k != Kind::Struct { return Err("index.mfield on non-struct".into()); }
                let faddr = field_addr(b, rb, &fl, field).ok_or_else(|| format!("no field `{}`", field))?;
                let ir = lower_expr(b, idx, cx)?;
                let eight = b.const_i64(8);
                let off = b.bin(SBin::Mul, ir, eight);
                let addr = b.bin(SBin::Add, faddr, off);
                b.mem_load(addr)
            }
            _ => return Err("flint ssa: nested index base not in subset".into()),
        },
        Expr::Call { name, args } => {
            if name == "print" {
                let a = lower_expr(b, args.get(0).ok_or("print needs an arg")?, cx)?;
                b.print(a);
                b.const_i64(0)
            } else if name == "syscall" {
                let mut regs = Vec::new();
                for a in args { regs.push(lower_expr(b, a, cx)?); }
                b.syscall(&regs)
            } else if name == "faddr_of" {
                // faddr_of(func) -> &func (absolute code address)
                let fname = match args.get(0) { Some(Expr::Var(n)) => n.clone(), _ => return Err("faddr_of needs a function name".into()) };
                let fi = *cx.fns.get(&fname).ok_or_else(|| format!("faddr_of unknown fn `{}`", fname))?;
                b.fn_addr(fi)
            } else if name == "ctx_switch" {
                let save = lower_expr(b, args.get(0).ok_or("ctx_switch needs save slot")?, cx)?;
                let sp = lower_expr(b, args.get(1).ok_or("ctx_switch needs sp")?, cx)?;
                b.ctx_switch(save, sp);
                b.const_i64(0)
            } else if name.starts_with("atomic_") {
                use crate::ssa::AtomicOp;
                let mut regs = Vec::new();
                for a in args { regs.push(lower_expr(b, a, cx)?); }
                let op = match name.as_str() {
                    "atomic_load" => AtomicOp::Load,
                    "atomic_store" => AtomicOp::Store,
                    "atomic_add" => AtomicOp::Add,
                    "atomic_sub" => AtomicOp::Sub,
                    "atomic_xchg" => AtomicOp::Xchg,
                    "atomic_cas" => AtomicOp::Cas,
                    other => return Err(format!("flint ssa: unsupported atomic `{}`", other)),
                };
                b.atomic(op, &regs)
            } else if name == "send" {
                // send(to, v): deliver v to domain `to`'s mailbox (EarthVM shared runtime).
                let to = lower_expr(b, args.get(0).ok_or("send needs a target domain")?, cx)?;
                let v = lower_expr(b, args.get(1).ok_or("send needs a value")?, cx)?;
                b.send_msg_to(to, v);
                v
            } else if name == "recv" {
                b.recv_msg()
            } else if b.load(name).is_ok() && !cx.fns.contains_key(name) {
                // A local variable holding a function handle (a lifted closure) -> indirect call.
                let fv = b.load(name).map_err(|e| format!("{}", e))?;
                let mut regs = Vec::new();
                for a in args { regs.push(lower_expr(b, a, cx)?); }
                match regs.len() {
                    1 => b.call_ind(fv, regs[0]),
                    2 => b.call_ind2(fv, regs[0], regs[1]),
                    _ => return Err("flint ssa: closure call supports 1 or 2 args".into()),
                }
            } else if let Some(fi) = cx.fns.get(name) {
                let fi = *fi;
                let mut regs = Vec::new();
                for a in args { regs.push(lower_expr(b, a, cx)?); }
                if b.gens.contains(&fi) {
                    let gen = b.gen_new(fi, &regs);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |br| { let t = br.const_bool(true); Ok(t) },
                        |br| {
                            let (val, found) = br.gen_step(gen);
                            let zero = br.const_i64(0);
                            let none = br.bin(SBin::Eq, found, zero);
                            br.if_else(none, |c| { c.break_loop(); Ok(()) }, |c| { c.builtin(crate::ir::B::Append, &[acc, val], STy::Unit); Ok(()) })?;
                            Ok(())
                        }).map_err(|e| format!("{}", e))?;
                    acc
                } else {
                    b.call(fi, &regs, STy::I64)
                }
            } else {
                return Err(format!("flint ssa: unknown function `{}`", name));
            }
        }
        Expr::PathCall { module, func, args } => {
            let key = format!("{}.{}", module, func);
            if let Some(fi) = cx.fns.get(&key) {
                let mut regs = Vec::new();
                for a in args { regs.push(lower_expr(b, a, cx)?); }
                b.call(*fi, &regs, STy::I64)
            } else if cx.aggs.kinds.contains_key(module) || b.load(module).is_ok() {
                // `x.method(args)` on a local value — lower as a method call.
                let recv = Expr::Method { recv: alloc::boxed::Box::new(Expr::Var(module.clone())), name: func.clone(), args: args.clone() };
                lower_expr(b, &recv, cx)?
            } else {
                return Err(format!("flint ssa: unknown module function `{}`", key));
            }
        }
    })
}

fn lower_block(b: &mut Sb, blk: &Block, cx: &mut Cx) -> Result<(), String> {
    let base = cx.defer_stack.len();
    for s in &blk.stmts {
        match s {
            Stmt::Defer(inner) => cx.defer_stack.push((**inner).clone()),
            _ => lower_stmt(b, s, cx)?,
        }
    }
    // block natural exit: run this block's defers LIFO, then discard them
    if !b.is_terminated() {
        let own: Vec<Stmt> = cx.defer_stack[base..].to_vec();
        cx.defer_stack.truncate(base);
        for d in own.iter().rev() { lower_stmt(b, d, cx)?; }
    } else {
        cx.defer_stack.truncate(base);
    }
    Ok(())
}

fn field_addr(b: &mut Sb, base: Reg, fields: &[(String, i64, String)], name: &str) -> Option<Reg> {
    let off_bytes = fields.iter().find(|(f, _, _)| f == name)?.1;
    if off_bytes == 0 { return Some(base); }
    let off = b.const_i64(off_bytes);
    Some(b.bin(SBin::Add, base, off))
}

fn struct_fields_for_ty(ty: &str, cx: &Cx) -> Option<Vec<(String, i64, String)>> {
    cx.structs.get(ty.trim_start_matches("ref ").trim()).cloned()
}

/// Address of a struct lvalue expression: `Var` (struct base) or `Field { base, field }`
/// (address of a nested struct field). Returns (address reg, that struct's field layout).
fn struct_lvalue_addr(b: &mut Sb, e: &Expr, cx: &mut Cx) -> Result<(Reg, Vec<(String, i64, String)>), String> {
    match e {
        Expr::Var(n) => {
            let (r, k, fl) = cx.aggs.kinds.get(n).cloned().ok_or_else(|| format!("addr of unknown `{}`", n))?;
            if k != Kind::Struct { return Err("addr: not a struct".into()); }
            Ok((r, fl))
        }
        Expr::Field { base, field } => {
            let (base_addr, base_fl) = struct_lvalue_addr(b, base, cx)?;
            let faddr = field_addr(b, base_addr, &base_fl, field).ok_or_else(|| format!("no field `{}`", field))?;
            // nested struct type from the field's declared type
            let fty = base_fl.iter().find(|(f, _, _)| f == field).map(|(_, _, t)| t.clone()).unwrap_or_default();
            let base_ty = alloc::string::String::from(fty.trim_start_matches("ref ").trim());
            let fl = cx.structs.get(&base_ty).cloned().unwrap_or_default();
            Ok((faddr, fl))
        }
        _ => Err("addr: unsupported lvalue".into()),
    }
}

fn lower_stmt(b: &mut Sb, s: &Stmt, cx: &mut Cx) -> Result<(), String> {
    match s {
        Stmt::Yield(e) => { let r = lower_expr(b, e, cx)?; b.yield_val(r); }
        Stmt::Let { name, ty, init } => {
            let r = lower_expr(b, init, cx)?;
            if let Some(t) = ty { let t=t.trim(); let k = if t=="u8"||t=="byte" {2} else if t.starts_with('u') && t!="usize" && t!="uint" || t=="usize"||t=="uint"||t=="size" { if t=="usize"||t=="uint"||t=="size" {1} else {1} } else {0}; if k!=0 { cx.int_kind.insert(name.clone(), k); } }
            let is_ref_arr = ty.as_deref().map(|t| t.trim_start().starts_with("ref [")).unwrap_or(false);
            let is_agg = matches!(init, Expr::AddrOf(_)) || matches!(init, Expr::Var(n) if cx.aggs.kinds.contains_key(n));
            let is_list_ty = ty.as_deref().map(|t| { let t = t.trim(); t.starts_with('[') && !t.contains(';') }).unwrap_or(false);
            if is_ref_arr {
                cx.aggs.kinds.insert(name.clone(), (r, Kind::RawArr, Vec::new()));
            } else if is_list_ty || matches!(init, Expr::ArrayLit(_)) {
                cx.aggs.kinds.insert(name.clone(), (r, Kind::List, Vec::new()));
            } else if is_agg {
                let k = match init { Expr::Var(n) => cx.aggs.kinds.get(n).map(|(_, k, _)| *k).unwrap_or(Kind::Struct), _ => Kind::Struct };
                cx.aggs.kinds.insert(name.clone(), (r, k, Vec::new()));
            } else {
                b.define(name, r);
            }
        }
        Stmt::LetDecl { name, ty } => {
            if let Some(fields) = struct_fields_for_ty(ty, cx) {
                // allocate total bytes (last offset + its size); use sum of slots
                let total_bytes: i64 = { let mut t = 0i64; for (_, o, _) in &fields { t = t.max(*o); } t + 8 };
                // over-allocate by one field-size window: compute proper end
                let mut end = 0i64;
                for (_f, o, _t) in &fields { end = end.max(*o + 8); }
                let _ = total_bytes;
                let cells = ((end.max(8)) / 8) as u32;
                let base = b.mem_alloc(cells);
                cx.aggs.kinds.insert(name.clone(), (base, Kind::Struct, fields.clone()));
            } else if ty.trim().starts_with('[') {
                let inner = ty.trim().trim_start_matches('[').trim_end_matches(']');
                if let Some(n) = inner.split(';').nth(1).and_then(|s| s.trim().parse::<i64>().ok()) {
                    let nr = b.const_i64(n);
                    let arr = b.zeros(&[nr]);
                    cx.aggs.kinds.insert(name.clone(), (arr, Kind::Array, Vec::new()));
                } else {
                    // `[T]` dynamic list — an empty heap list.
                    let lst = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    cx.aggs.kinds.insert(name.clone(), (lst, Kind::List, Vec::new()));
                }
            } else {
                let z = b.const_i64(0);
                b.define(name, z);
                let t = ty.trim();
                if t=="u8"||t=="byte" { cx.int_kind.insert(name.clone(),2); }
                else if t=="u16"||t=="u32"||t=="u64"||t=="usize"||t=="uint"||t=="size" { cx.int_kind.insert(name.clone(),1); }
            }
        }
        Stmt::Assign { name, value } => {
            let mut r = lower_expr(b, value, cx)?;
            // byte (u8) truncation on store
            if matches!(cx.int_kind.get(name), Some(2)) {
                let mask = b.const_i64(0xff);
                r = b.bin(SBin::And, r, mask);
            }
            if cx.aggs.kinds.contains_key(name) { cx.aggs.kinds.insert(name.clone(), (r, Kind::Struct, Vec::new())); }
            else { b.define(name, r); }
        }
        Stmt::FieldAssign { base, field, value } => {
            let (r, fl) = struct_lvalue_addr(b, base, cx)?;
            let v = lower_expr(b, value, cx)?;
            let addr = field_addr(b, r, &fl, field).ok_or_else(|| format!("no field `{}`", field))?;
            b.mem_store(addr, v);
        }
        Stmt::IndexAssign { base, idx, value } => {
            // m.field[i] = v : fixed-array struct field indexed -> MemStore at field+idx*8
            if let Expr::Field { base: rb2, field } = base {
                let rn = match &**rb2 { Expr::Var(n) => n.clone(), _ => return Err("indexset.mfield base must be var".into()) };
                let (rb, k, fl) = cx.aggs.kinds.get(&rn).cloned().ok_or_else(|| format!("indexset on unknown `{}`", rn))?;
                if k != Kind::Struct { return Err("indexset.mfield on non-struct".into()); }
                let faddr = field_addr(b, rb, &fl, field).ok_or_else(|| format!("no field `{}`", field))?;
                let ir = lower_expr(b, idx, cx)?;
                let v = lower_expr(b, value, cx)?;
                let eight = b.const_i64(8);
                let off = b.bin(SBin::Mul, ir, eight);
                let addr = b.bin(SBin::Add, faddr, off);
                b.mem_store(addr, v);
                return Ok(());
            }
            let n = match base { Expr::Var(n) => n.clone(), _ => return Err("flint ssa: indexset base not a var".into()) };
            let (r, k, _fl) = cx.aggs.kinds.get(&n).cloned().ok_or_else(|| format!("indexset on unknown `{}`", n))?;
            let ir = lower_expr(b, idx, cx)?;
            let v = lower_expr(b, value, cx)?;
            match k {
                Kind::RawArr => {
                    let eight = b.const_i64(8);
                    let off = b.bin(SBin::Mul, ir, eight);
                    let addr = b.bin(SBin::Add, r, off);
                    b.mem_store(addr, v);
                }
                Kind::Array => {
                    let one = b.const_i64(1);
                    let ir1 = b.bin(SBin::Add, ir, one);
                    b.arr_set(&[r, ir1, v]);
                }
                _ => {
                    // m.field[i] = v : fixed-array struct field indexed -> MemStore
                    // handled below via a re-check (base must be Field)
                    return Err("flint ssa: indexset on non-array var".into());
                }
            }
        }
        Stmt::If { cond, then, els } => {
            let c = lower_expr(b, cond, cx)?;
            let then_b = then.clone();
            let els_b = els.clone();
            // aggregates are identity (shared), so both branches can use the same agg map.
            let mut then_cx = Cx { fns: cx.fns, structs: cx.structs, aggs: Agg { kinds: cx.aggs.kinds.clone() }, defer_stack: cx.defer_stack.clone(), int_kind: cx.int_kind.clone() };
            let mut els_cx = Cx { fns: cx.fns, structs: cx.structs, aggs: Agg { kinds: cx.aggs.kinds.clone() }, defer_stack: cx.defer_stack.clone(), int_kind: cx.int_kind.clone() };
            b.if_else(c,
                |bb| lower_block(bb, &then_b, &mut then_cx).map_err(crate::ssa::SsaError::Msg),
                |bb| match &els_b { Some(e) => lower_block(bb, e, &mut els_cx).map_err(crate::ssa::SsaError::Msg), None => Ok(()) },
            ).map_err(|e| format!("{}", e))?;
        }
        Stmt::While { cond, body } => {
            let cond2 = cond.clone();
            let body2 = body.clone();
            // scalars thread via the builder env; aggregates are identity regs (stable), so
            // each closure can hold its own copy of the (stable) agg map.
            let kinds = cx.aggs.kinds.clone();
            let mut cond_cx = Cx { fns: cx.fns, structs: cx.structs, aggs: Agg { kinds: kinds.clone() }, defer_stack: cx.defer_stack.clone(), int_kind: cx.int_kind.clone() };
            let mut body_cx = Cx { fns: cx.fns, structs: cx.structs, aggs: Agg { kinds }, defer_stack: cx.defer_stack.clone(), int_kind: cx.int_kind.clone() };
            b.while_loop(
                |bb| lower_expr(bb, &cond2, &mut cond_cx).map_err(crate::ssa::SsaError::Msg),
                |bb| lower_block(bb, &body2, &mut body_cx).map_err(crate::ssa::SsaError::Msg),
            ).map_err(|e| format!("{}", e))?;
            cx.aggs = cond_cx.aggs;
        }
        Stmt::Return(e) => {
            let r = match e { Some(x) => lower_expr(b, x, cx)?, None => b.const_i64(0) };
            let ds = cx.defer_stack.clone();
            for d in ds.iter().rev() { lower_stmt(b, d, cx)?; }
            b.ret(r);
        }
        Stmt::Expr(e) => { let _ = lower_expr(b, e, cx)?; }
        Stmt::For { var, start, end, inclusive, body } => {
            let start_r = lower_expr(b, start, cx)?;
            let end_r = lower_expr(b, end, cx)?;
            b.define("__for_end", end_r);
            let body2 = body.clone();
            let incl = *inclusive;
            let kinds = cx.aggs.kinds.clone();
            let mut body_cx = Cx { fns: cx.fns, structs: cx.structs, aggs: Agg { kinds }, defer_stack: cx.defer_stack.clone(), int_kind: cx.int_kind.clone() };
            b.for_range(var, start_r,
                |bb| {
                    let i = bb.load(var)?;
                    let e = bb.load("__for_end")?;
                    let op = if incl { SBin::Le } else { SBin::Lt };
                    Ok(bb.bin(op, i, e))
                },
                |bb| lower_block(bb, &body2, &mut body_cx).map_err(crate::ssa::SsaError::Msg),
            ).map_err(|e| format!("{}", e))?;
            cx.aggs = body_cx.aggs;
        }
        Stmt::Switch { subject, arms } => {
            // desugar to an if/else-if chain: each arm's condition tests subject against its pat
            let subj = lower_expr(b, subject, cx)?;
            b.define("__sw", subj);
            lower_switch_arms(b, subject, arms, 0, cx)?;
        }
        Stmt::Import { .. } => { /* modules are linked up-front (lower_ssa_with_modules) */ }
        Stmt::Break => { b.break_loop().map_err(|e| format!("{}", e))?; }
        Stmt::Continue => { b.continue_loop().map_err(|e| format!("{}", e))?; }
        Stmt::Defer(_) => { /* collected by lower_block */ }
    }
    Ok(())
}

/// Lower switch arms as an if/else-if chain against `subject` (already stored in `__sw`).
fn lower_switch_arms(b: &mut Sb, subject: &Expr, arms: &[SwitchArm], i: usize, cx: &mut Cx) -> Result<(), String> {
    if i >= arms.len() { return Ok(()); }
    let arm = &arms[i];
    let matches: Option<Reg> = match &arm.pat {
        None => None, // default
        Some(SwitchPat::One(e)) => {
            let v = lower_expr(b, e, cx)?;
            let s = b.load("__sw").map_err(|x| format!("{}", x))?;
            Some(b.bin(SBin::Eq, s, v))
        }
        Some(SwitchPat::Range { lo, hi, inclusive }) => {
            let l = lower_expr(b, lo, cx)?;
            let h = lower_expr(b, hi, cx)?;
            let s = b.load("__sw").map_err(|x| format!("{}", x))?;
            let ge = b.bin(SBin::Ge, s, l);
            let op = if *inclusive { SBin::Le } else { SBin::Lt };
            let le = b.bin(op, s, h);
            Some(b.bin(SBin::And, ge, le))
        }
    };
    match matches {
        None => {
            // default arm: unconditional body then stop
            let body = arm.body.clone();
            lower_block(b, &body, cx)?;
            Ok(())
        }
        Some(cond) => {
            let body = arm.body.clone();
            let subject2 = subject.clone();
            let arms2: Vec<SwitchArm> = arms.to_vec();
            let kinds = cx.aggs.kinds.clone();
            let mut then_cx = Cx { fns: cx.fns, structs: cx.structs, aggs: Agg { kinds: kinds.clone() }, defer_stack: cx.defer_stack.clone(), int_kind: cx.int_kind.clone() };
            let mut els_cx = Cx { fns: cx.fns, structs: cx.structs, aggs: Agg { kinds }, defer_stack: cx.defer_stack.clone(), int_kind: cx.int_kind.clone() };
            b.if_else(cond,
                |bb| lower_block(bb, &body, &mut then_cx).map_err(crate::ssa::SsaError::Msg),
                |bb| lower_switch_arms(bb, &subject2, &arms2, i + 1, &mut els_cx).map_err(crate::ssa::SsaError::Msg),
            ).map_err(|e| format!("{}", e))?;
            Ok(())
        }
    }
}

/// Lower a Flint program to the canonical SSA IR.

/// Lift `let f = |x| expr;` closures to top-level functions and rewrite the initializer to
/// `Expr::Closure(idx)`; `f(args)` on a local function-handle variable becomes an indirect call.
/// Capture-free only (consistent with the other core languages).
fn lift_closures(prog: &mut Program) {
    use crate::frontend::{Expr, Func, Stmt};
    let mut lifted: alloc::vec::Vec<Func> = alloc::vec::Vec::new();
    for f in prog.funcs.iter_mut() {
        let body = core::mem::replace(&mut f.body, crate::frontend::Block { stmts: alloc::vec::Vec::new() });
        let mut nb = alloc::vec::Vec::new();
        for st in body.stmts {
            match st {
                Stmt::Let { name, ty, init: Expr::Lambda(params, bexpr) } => {
                    let fidx = lifted.len() as u16; // fixed up after extend below
                    let fparams: alloc::vec::Vec<(String, String)> = params.iter().map(|p| (p.clone(), String::from("i64"))).collect();
                    lifted.push(Func { name: alloc::format!("__closure_{}_{}", f.name, name), params: fparams, ret_ty: String::from("i64"), body: crate::frontend::Block { stmts: alloc::vec![Stmt::Return(Some(*bexpr))] }, type_params: alloc::vec::Vec::new(), is_export: false, is_gen: false });
                    nb.push(Stmt::Let { name, ty, init: Expr::Closure(fidx) });
                }
                other => nb.push(other),
            }
        }
        f.body.stmts = nb;
    }
    let base = prog.funcs.len() as u16;
    // renumber lifted closure indices to sit after existing funcs
    for (i, f) in prog.funcs.iter_mut().enumerate() {
        let _ = f; let _ = i;
    }
    // Adjust Expr::Closure indices that were assigned 0..lifted.len() -> base+idx
    for f in prog.funcs.iter_mut() {
        for st in f.body.stmts.iter_mut() { fix_closure_idx_stmt(st, base); }
    }
    prog.funcs.extend(lifted);
}
fn fix_closure_idx_stmt(st: &mut crate::frontend::Stmt, base: u16) {
    use crate::frontend::Stmt;
    match st {
        Stmt::Let { init, .. } => fix_closure_idx_expr(init, base),
        Stmt::Assign { value, .. } => fix_closure_idx_expr(value, base),
        _ => {}
    }
}
fn fix_closure_idx_expr(e: &mut crate::frontend::Expr, base: u16) {
    use crate::frontend::Expr;
    match e {
        Expr::Closure(i) => *i = base + *i,
        _ => {}
    }
}

pub fn lower_ssa(src: &str) -> Result<SP, String> {
    // Run the same front-end preprocessing the native path uses: string-literal expansion
    // and generic monomorphisation, so the SSA path accepts the same source.
    let expanded = crate::flint_str::expand(src)?;
    let mut prog: Program = crate::frontend::parse(&expanded)?;
    crate::mono::monomorphize(&mut prog).map_err(|e| format!("flint ssa: mono: {}", e))?;
    lift_closures(&mut prog);
    lower_program(&prog)
}

/// Lower with imported modules linked in: each module's functions are prefixed `module.func`
/// (matching `backend.rs`'s linking), so `module.func(...)` path-calls resolve.
pub fn lower_ssa_with_modules(src: &str, modules: &[(String, String)]) -> Result<SP, String> {
    let expanded = crate::flint_str::expand(src)?;
    let mut prog: Program = crate::frontend::parse(&expanded)?;
    // Merge each imported module's functions qualified as `module.func` (so qualified calls keep
    // working) AND add an unprefixed alias (module + the bare name) when it is free, so the unified
    // plain-name convention also resolves. Both call forms stay valid.
    let mut merged = prog.clone();
    let mut taken: alloc::collections::BTreeSet<String> = merged.funcs.iter().map(|f| f.name.clone()).collect();
    let mut aliases: alloc::vec::Vec<crate::frontend::Func> = alloc::vec::Vec::new();
    for (name, msrc) in modules {
        let mexp = crate::flint_str::expand(msrc)?;
        let mut mp = crate::frontend::parse(&mexp)?;
        for f in &mut mp.funcs {
            let bare = f.name.clone();
            f.name = format!("{}.{}", name, bare);
            qualify_calls(&mut f.body, name);
            if !taken.contains(&bare) {
                let mut alias = f.clone();
                alias.name = bare.clone();
                aliases.push(alias);
                taken.insert(bare);
            }
        }
        merged.funcs.extend(mp.funcs);
        merged.structs.extend(mp.structs);
    }
    merged.funcs.extend(aliases);
    crate::mono::monomorphize(&mut merged).map_err(|e| format!("flint ssa: mono: {}", e))?;
    prog = merged;
    lower_program(&prog)
}

fn qualify_calls(blk: &mut Block, module: &str) {
    for s in &mut blk.stmts {
        match s {
            Stmt::Expr(Expr::Call { name, .. }) => {
                let builtin = name=="syscall"||name=="print"||name.starts_with("atomic_")||name=="faddr_of"||name=="ctx_switch"||name.starts_with("str_");
                if !builtin && !name.contains('.') { *name = format!("{}.{}", module, name); }
                if let Stmt::Expr(Expr::Call { args, .. }) = s { for a in args { qualify_expr(a, module); } }
            }
            Stmt::Expr(e) => qualify_expr(e, module),
            Stmt::Return(Some(e)) => qualify_expr(e, module),
            Stmt::Let { init, .. } => qualify_expr(init, module),
            Stmt::Assign { value, .. } => qualify_expr(value, module),
            Stmt::FieldAssign { value, .. } => qualify_expr(value, module),
            Stmt::IndexAssign { idx, value, .. } => { qualify_expr(idx, module); qualify_expr(value, module); }
            Stmt::If { cond, then, els } => { qualify_expr(cond, module); qualify_calls_block(then, module); if let Some(e) = els { qualify_calls_block(e, module); } }
            Stmt::While { cond, body } => { qualify_expr(cond, module); qualify_calls_block(body, module); }
            Stmt::For { start, end, body, .. } => { qualify_expr(start, module); qualify_expr(end, module); qualify_calls_block(body, module); }
            _ => {}
        }
    }
}
fn qualify_calls_block(b: &mut Block, m: &str) { qualify_calls(b, m); }
fn qualify_expr(e: &mut Expr, module: &str) {
    match e {
        Expr::Call { name, args } => {
            let builtin = name=="syscall"||name=="print"||name.starts_with("atomic_")
                ||name=="faddr_of"||name=="ctx_switch"||name.starts_with("str_");
            if !builtin && !name.contains('.') { *name = format!("{}.{}", module, name); }
            for a in args { qualify_expr(a, module); }
        }
        Expr::Binary { lhs, rhs, .. } => { qualify_expr(lhs, module); qualify_expr(rhs, module); }
        Expr::Unary { e, .. } | Expr::AddrOf(e) | Expr::Field { base: e, .. } => qualify_expr(e, module),
        Expr::Index { base, idx } => { qualify_expr(base, module); qualify_expr(idx, module); }
        Expr::PathCall { args, .. } => { for a in args { qualify_expr(a, module); } }
        _ => {}
    }
}

pub fn lower_program(prog: &Program) -> Result<SP, String> {
    let structs: BTreeMap<String, Vec<(String, i64, String)>> =
        prog.structs.iter().map(|s| {
            let mut off = 0i64;
            let mut layout = Vec::new();
            for (f, ty) in &s.fields {
                layout.push((f.clone(), off, ty.clone()));
                // field size: fixed array [T;N] -> N*8, else 8
                let sz = if let Some(inner) = ty.trim().strip_prefix('[') {
                    inner.trim_end_matches(']').split(';').nth(1).and_then(|n| n.trim().parse::<i64>().ok()).map(|n| (n.max(0) * 8)).unwrap_or(8)
                } else if ty.trim().starts_with("ref [") {
                    // ref array is a pointer field
                    8
                } else { 8 };
                off += sz;
            }
            (s.name.clone(), layout)
        }).collect();
    let mut order: Vec<&Func> = prog.funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: BTreeMap<String, u16> = BTreeMap::new();
    for (i, f) in order.iter().enumerate() {
        if !f.type_params.is_empty() { return Err("flint ssa: generics not in subset".into()); }
        idx.insert(f.name.clone(), i as u16);
    }
    let gens: alloc::collections::BTreeSet<u16> = order.iter().enumerate().filter(|(_, f)| f.is_gen).map(|(i, _)| i as u16).collect();
    let mut pb = SPB::new();
    for f in &order {
        let params: Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        b.gens = gens.clone();
        let mut cx = Cx { fns: &idx, structs: &structs, aggs: Agg { kinds: BTreeMap::new() }, defer_stack: Vec::new(), int_kind: BTreeMap::new() };
        for (i, (n, ty)) in f.params.iter().enumerate() {
            let base_ty = ty.trim_start_matches("ref ").trim();
            if let Some(fields) = structs.get(base_ty) {
                cx.aggs.kinds.insert(n.clone(), (i as Reg, Kind::Struct, fields.clone()));
            } else {
                b.define(n, i as Reg);
            }
        }
        lower_block(&mut b, &f.body, &mut cx)?;
        if !b.is_terminated() {
            let z = b.const_i64(0);
            b.ret(z);
        }
        pb.add(b.finish());
    }
    pb.build()
}
