//! **Opal bytecode → canonical SSA IR.** A direct lowering of the Opal stack bytecode into
//! SSA (virtual registers + basic blocks + block params), so Opal's scalar / control-flow /
//! container programs run on the unified SSA pipeline (`ssa::Interp`) instead of the legacy
//! `ir::Interp`. Generators / async / network stay on Opal's own runtime (return `Err` here),
//! because they need suspendable continuations the SSA interpreter doesn't model.
//!
//! This is a classic stack→SSA translation: dataflow computes the operand-stack height at
//! each pc; every jump target starts a block whose params are the stack values live there;
//! locals live in a value-typed cell array (LocalAlloc/LocalGet/LocalSet).

use crate::opal::{Instr as P, OpalBuiltin};
use crate::ssa::{Block, CollOp, Func, Inst as S, Program as SProgram, ProgramBuilder, Term, Ty};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// One user function prototype: its own local-slot count + bytecode.
pub struct Proto<'a> {
    pub params: usize,
    pub nslots: u16,
    pub code: &'a [P],
}

/// Translate the `main` bytecode (plus user fn protos) into an SSA program.
///
/// Program numbering: main is function 0; proto `i` becomes function `i + 1`. Opal's
/// `CallUser(proto_idx, argc)` therefore maps to SSA function `proto_idx + 1`.
pub fn lower(main: &[P], main_nslots: u16, protos: &[Proto]) -> Result<SProgram, String> {
    let mut pb = ProgramBuilder::new();
    pb.add(convert(main, main_nslots, 0, "main")?);
    for (i, p) in protos.iter().enumerate() {
        pb.add(convert(p.code, p.nslots, p.params, &alloc::format!("fn{}", i))?);
    }
    pb.build()
}

fn unsupported(ins: &P) -> String {
    alloc::format!("opal-ssa: unsupported `{:?}` (kept in Opal runtime)", ins)
}

/// Map an Opal builtin (with its arity) to the shared SSA builtin `ir::B`, if supported.
fn map_builtin(b: OpalBuiltin, argc: usize) -> Option<crate::ir::B> {
    use crate::ir::B;
    use OpalBuiltin::*;
    Some(match (b, argc) {
        (Len, 1) => return None, // handled specially (coll len)
        (Str, 1) => B::Str,
        (Int, 1) => B::Str,
        (Upper, 1) => B::Upper,
        (Lower, 1) => B::Lower,
        (Strip, 1) => B::Strip,
        (DictKeys, 1) => B::Keys,
        (DictValues, 1) => B::Values,
        (DictItems, 1) => B::Items,
        (Sum, 1) => B::Sum,
        (Sorted, 1) => B::Sorted,
        (Enumerate, 1) => B::Enumerate,
        (Reversed, 1) => B::Reversed,
        (SetNew, 1) => B::SetNew,
        (Copy, 1) => B::Copy,
        (TypeOf, 1) => B::TypeOf,
        (Abs, 1) => B::Abs,
        (ListPop, 1) => B::Pop,
        (Any, 1) => B::Any,
        (All, 1) => B::All,
        (TupleNew, 1) => B::ToTuple,
        (Range, 1) => B::Range1,
        (IsOk, 1) => B::IsOk,
        (IsErr, 1) => B::IsErr,
        (Unwrap, 1) => B::Unwrap,
        (UnwrapErr, 1) => B::UnwrapErr,
        (OkNew, 1) => B::OkNew,
        (ErrNew, 1) => B::ErrNew,
        (OkVal, 1) => B::OkVal,
        (ErrVal, 1) => B::ErrVal,
        (Split, 2) => B::Split,
        (Join, 2) => B::Join,
        (Find, 2) => B::Find,
        (StartsWith, 2) => B::StartsWith,
        (EndsWith, 2) => B::EndsWith,
        (Min, 1) => B::MinList,
        (Max, 1) => B::MaxList,
        (Min, 2) => B::Min,
        (Max, 2) => B::Max,
        (Zip, 2) => B::Zip,
        (SetAdd, 2) => B::SetAdd,
        (SetUnion, 2) => B::SetUnion,
        (SetIntersection, 2) => B::SetIntersection,
        (SetDifference, 2) => B::SetDifference,
        (ListCount, 2) => B::Count,
        (ListAppend, 2) => B::Append,
        (ListIndex, 2) => B::ListIndexStrict,
        (Replace, 2) => B::Replace,
        (Range, 2) => B::Range,
        (Contains, 2) => B::Contains,
        (DictPop, 2) => B::DictPop,
        (DictUpdate, 2) => B::DictUpdate,
        (UnwrapOr, 2) => B::UnwrapOr,
        (Expect, 2) => B::Expect,
        (MapOk, 2) => B::MapOk,
        (MapErr, 2) => B::MapErr,
        (AndThen, 2) => B::AndThen,
        (NetConnect, 1) => B::NetConnect,
        (NetClose, 1) => B::NetClose,
        (NetRecvLine, 1) => B::NetRecvLine,
        (NetTryRecv, 1) => B::NetTryRecv,
        (NetSend, 2) => B::NetSend,
        (Replace, 3) => B::Replace3,
        (DictPop, 3) => B::DictPop,
        (SetDefault, 3) => B::SetDefault,
        _ => return None,
    })
}

fn call_shape(i: &P) -> Option<(OpalBuiltin, usize)> {
    match i {
        P::Call(b) => Some((*b, 1)),
        P::Call2(b) => Some((*b, 2)),
        P::Call3(b) => Some((*b, 3)),
        _ => None,
    }
}

/// True if every instruction is in the direct-SSA subset (callers fall back to Opal's VM
/// for the rest: generators / async / network / exotic builtins).
pub fn supported(code: &[P]) -> bool {
    code.iter().all(|i| {
        if let Some((b, argc)) = call_shape(i) {
            return matches!(b, OpalBuiltin::Len)
                || matches!((b, argc), (OpalBuiltin::SendTo, 2) | (OpalBuiltin::RecvFrom, 1))
                || map_builtin(b, argc).is_some();
        }
        matches!(
            i,
            P::PushInt(_) | P::PushBool(_) | P::PushStr(_) | P::Load(_) | P::Store(_)
                | P::Add | P::Sub | P::Mul | P::Div | P::Rem | P::Pow | P::FloorDiv
                | P::Eq | P::Ne | P::Lt | P::Gt | P::Le | P::Ge | P::Neg | P::Not | P::And | P::Or
                | P::Jmp(_) | P::Jz(_) | P::JzKeep(_) | P::JnzKeep(_)
                | P::List(_) | P::Dict(_) | P::IndexGet | P::IndexSet | P::Slice
                | P::StrFormat | P::DictGet
                | P::CallUser(_, _) | P::Return | P::Print | P::Halt | P::Pop
                | P::GenNew(_, _) | P::GenNext | P::Yield | P::Spawn(_) | P::Await
        )
    })
}

/// Successors with the operand-stack height expected at each. Most instructions have a
/// single successor at a fixed height; the short-circuit `*Keep` ops fork to two heights.
fn effect(ins: &P, hi: i32, pc: usize) -> Result<Vec<(usize, i32)>, String> {
    Ok(match ins {
        P::PushInt(_) | P::PushBool(_) | P::PushStr(_) | P::Load(_) => alloc::vec![(pc + 1, hi + 1)],
        P::Store(_) | P::Pop => alloc::vec![(pc + 1, hi - 1)],
        P::Neg | P::Not => alloc::vec![(pc + 1, hi)],
        P::Add | P::Sub | P::Mul | P::Div | P::Rem
        | P::Eq | P::Ne | P::Lt | P::Gt | P::Le | P::Ge | P::And | P::Or => {
            alloc::vec![(pc + 1, hi - 1)]
        }
        P::Pow | P::FloorDiv => alloc::vec![(pc + 1, hi - 1)],
        P::List(n) => alloc::vec![(pc + 1, hi - *n as i32 + 1)],
        P::Dict(n) => alloc::vec![(pc + 1, hi - 2 * *n as i32 + 1)],
        P::IndexGet => alloc::vec![(pc + 1, hi - 1)],
        P::IndexSet => alloc::vec![(pc + 1, hi - 2)],
        // slice: pop end, start, container -> push (net -2)
        P::Slice => alloc::vec![(pc + 1, hi - 2)],
        // str.format: pop args-list, fmt -> push (net -1)
        P::StrFormat => alloc::vec![(pc + 1, hi - 1)],
        // dict.get(key, default): pop 3 -> push (net -2)
        P::DictGet => alloc::vec![(pc + 1, hi - 2)],
        P::Jmp(t) => alloc::vec![(*t as usize, hi)],
        P::Jz(t) => alloc::vec![(pc + 1, hi - 1), (*t as usize, hi - 1)],
        // *Keep forks: fall-through pops the TOS; the jump keeps it (one more on the stack).
        P::JzKeep(t) | P::JnzKeep(t) => alloc::vec![(pc + 1, hi - 1), (*t as usize, hi)],
        P::CallUser(_, argc) => alloc::vec![(pc + 1, hi - *argc as i32 + 1)],
        P::GenNew(_, argc) => alloc::vec![(pc + 1, hi - *argc as i32 + 1)],
        P::GenNext => alloc::vec![(pc + 1, hi + 1)], // pop gen, push value+found
        P::Yield => alloc::vec![(pc + 1, hi - 1)],
        P::Spawn(argc) => alloc::vec![(pc + 1, hi - *argc as i32)],
        P::Await => alloc::vec![(pc + 1, hi)], // pop handle, push result
        P::Return => Vec::new(),
        P::Print => alloc::vec![(pc + 1, hi - 1)],
        P::Halt => Vec::new(),
        _ => {
            if let Some((b, argc)) = call_shape(ins) {
                // SendTo(value, to) pops 2 -> no push (net -2). RecvFrom: Opal pushes 0 then call,
                // so pop 1 push 1 (net 0).
                return Ok(match (b, argc) {
                    (OpalBuiltin::SendTo, 2) => alloc::vec![(pc + 1, hi - 1)],
                    (OpalBuiltin::RecvFrom, 1) => alloc::vec![(pc + 1, hi + 0)],
                    _ => alloc::vec![(pc + 1, hi - argc as i32 + 1)],
                });
            }
            return Err(unsupported(ins));
        }
    })
}

fn convert(code: &[P], nslots: u16, nparams: usize, name: &str) -> Result<Func, String> {
    if !supported(code) {
        return Err(String::from("opal-ssa: program outside SSA subset"));
    }
    let n = code.len();
    if n == 0 {
        return Ok(Func { name: String::from(name), blocks: alloc::vec![Block { params: Vec::new(), insts: Vec::new(), term: Term::Halt }], types: Vec::new() });
    }

    // ---- stack-height dataflow ----
    let mut h = alloc::vec![-1i32; n];
    h[0] = 0;
    let mut changed = true;
    let mut guard = 0;
    while changed {
        changed = false;
        guard += 1;
        if guard > 1_000_000 {
            return Err(String::from("opal-ssa: height analysis did not converge"));
        }
        for i in 0..n {
            if h[i] < 0 {
                continue;
            }
            let succs = effect(&code[i], h[i], i)?;
            for (s, out_h) in succs {
                if s < n {
                    if h[s] < 0 {
                        h[s] = out_h;
                        changed = true;
                    } else if h[s] != out_h {
                        return Err(alloc::format!("opal-ssa: stack height mismatch at pc {}", s));
                    }
                }
            }
        }
    }

    // ---- leaders ----
    let mut leader = alloc::vec![false; n];
    leader[0] = true;
    for (i, ins) in code.iter().enumerate() {
        match ins {
            P::Jmp(t) | P::Jz(t) | P::JzKeep(t) | P::JnzKeep(t) => {
                if (*t as usize) < n {
                    leader[*t as usize] = true;
                }
                if !matches!(ins, P::Jmp(_)) && i + 1 < n {
                    leader[i + 1] = true;
                }
            }
            P::Return | P::Halt => {}
            _ => {}
        }
    }
    // pc -> block id (1-based; block 0 is the function prologue).
    let mut pc_to_block: BTreeMap<usize, u32> = BTreeMap::new();
    let mut starts: Vec<usize> = Vec::new();
    for i in 0..n {
        if leader[i] {
            pc_to_block.insert(i, starts.len() as u32 + 1);
            starts.push(i);
        }
    }

    let mut types: Vec<Ty> = Vec::new();
    let mut next_reg: u32 = 0;

    // Block params = the operand stack at each block entry.
    let mut block_params: Vec<Vec<u32>> = Vec::with_capacity(starts.len() + 1);
    // Block 0 is the prologue; its params ARE the function parameters (one per arg).
    let mut prologue_params: Vec<u32> = Vec::with_capacity(nparams);
    for _ in 0..nparams {
        prologue_params.push(next_reg);
        next_reg += 1;
        types.push(Ty::I64);
    }
    block_params.push(prologue_params.clone());
    for &s in &starts {
        let stk = if h[s] < 0 { 0 } else { h[s] as usize };
        let mut ps = Vec::with_capacity(stk);
        for _ in 0..stk {
            ps.push(next_reg);
            next_reg += 1;
            types.push(Ty::I64);
        }
        block_params.push(ps);
    }
    let locals_base = next_reg;
    next_reg += 1;
    types.push(Ty::I64);

    let mut blocks: Vec<Block> = Vec::with_capacity(starts.len() + 1);
    // Prologue: allocate the locals array, then fall into the first code block.
    let mut prologue_insts: Vec<S> = alloc::vec![S::LocalAlloc(locals_base, nslots)];
    // Copy incoming args into local slots 0..nparams (Opal's calling convention).
    for (slot, pr) in prologue_params.iter().enumerate() {
        let idx = {
            let r = next_reg; next_reg += 1; types.push(Ty::I64); r
        };
        prologue_insts.push(S::I64(idx, slot as i64));
        prologue_insts.push(S::LocalSet(locals_base, idx, *pr));
    }
    blocks.push(Block {
        params: prologue_params,
        insts: prologue_insts,
        term: Term::Jmp(1, block_params[1].clone()),
    });

    for (bi, &start) in starts.iter().enumerate() {
        let end = if bi + 1 < starts.len() { starts[bi + 1] } else { n };
        let params = block_params[bi + 1].clone();
        let mut insts: Vec<S> = Vec::new();
        let mut stack: Vec<u32> = params.clone();
        let mut term: Option<Term> = None;

        macro_rules! fresh {
            ($ty:expr) => {{
                let r = next_reg;
                next_reg += 1;
                types.push($ty);
                r
            }};
        }
        // Materialise a constant slot index register (locals are indexed by a register).
        macro_rules! slot_reg {
            ($slot:expr) => {{
                let r = fresh!(Ty::I64);
                insts.push(S::I64(r, $slot as i64));
                r
            }};
        }

        let mut i = start;
        while i < end && term.is_none() {
            let ins = &code[i];
            match ins {
                P::PushInt(v) => {
                    let r = fresh!(Ty::I64);
                    insts.push(S::I64(r, *v));
                    stack.push(r);
                }
                P::PushBool(v) => {
                    let r = fresh!(Ty::Bool);
                    insts.push(S::Bool(r, *v));
                    stack.push(r);
                }
                P::PushStr(s) => {
                    let r = fresh!(Ty::Str);
                    insts.push(S::Str(r, s.clone()));
                    stack.push(r);
                }
                P::Load(sl) => {
                    let idx = slot_reg!(*sl);
                    let r = fresh!(Ty::I64);
                    insts.push(S::LocalGet(r, locals_base, idx));
                    stack.push(r);
                }
                P::Store(sl) => {
                    let v = stack.pop().ok_or("store underflow")?;
                    let idx = slot_reg!(*sl);
                    insts.push(S::LocalSet(locals_base, idx, v));
                }
                P::Pop => {
                    stack.pop();
                }
                P::Neg => {
                    let a = stack.pop().ok_or("neg underflow")?;
                    let r = fresh!(Ty::I64);
                    insts.push(S::Neg(r, a));
                    stack.push(r);
                }
                P::Not => {
                    let a = stack.pop().ok_or("not underflow")?;
                    let r = fresh!(Ty::Bool);
                    insts.push(S::Not(r, a));
                    stack.push(r);
                }
                P::Add | P::Sub | P::Mul | P::Div | P::Rem
                | P::Eq | P::Ne | P::Lt | P::Gt | P::Le | P::Ge | P::And | P::Or => {
                    let b = stack.pop().ok_or("bin rhs underflow")?;
                    let a = stack.pop().ok_or("bin lhs underflow")?;
                    let op = match ins {
                        P::Add => crate::ssa::BinOp::Add,
                        P::Sub => crate::ssa::BinOp::Sub,
                        P::Mul => crate::ssa::BinOp::Mul,
                        P::Div => crate::ssa::BinOp::Div,
                        P::Rem => crate::ssa::BinOp::Mod,
                        P::Eq => crate::ssa::BinOp::Eq,
                        P::Ne => crate::ssa::BinOp::Ne,
                        P::Lt => crate::ssa::BinOp::Lt,
                        P::Gt => crate::ssa::BinOp::Gt,
                        P::Le => crate::ssa::BinOp::Le,
                        P::Ge => crate::ssa::BinOp::Ge,
                        P::And => crate::ssa::BinOp::And,
                        _ => crate::ssa::BinOp::Or,
                    };
                    let ty = if op.is_compare() || matches!(op, crate::ssa::BinOp::And | crate::ssa::BinOp::Or) {
                        Ty::Bool
                    } else {
                        Ty::I64
                    };
                    let r = fresh!(ty);
                    insts.push(S::Bin(r, op, a, b));
                    stack.push(r);
                }
                P::List(cnt) => {
                    let mut elems = Vec::with_capacity(*cnt);
                    for _ in 0..*cnt {
                        elems.push(stack.pop().ok_or("list elem underflow")?);
                    }
                    elems.reverse();
                    let r = fresh!(Ty::I64);
                    insts.push(S::CollOp(r, CollOp::NewList, elems));
                    stack.push(r);
                }
                P::Dict(cnt) => {
                    let mut flat = Vec::with_capacity(2 * *cnt);
                    for _ in 0..(2 * *cnt) {
                        flat.push(stack.pop().ok_or("dict elem underflow")?);
                    }
                    flat.reverse();
                    let r = fresh!(Ty::I64);
                    insts.push(S::CollOp(r, CollOp::NewDict, flat));
                    stack.push(r);
                }
                P::IndexGet => {
                    let idx = stack.pop().ok_or("indexget idx underflow")?;
                    let coll = stack.pop().ok_or("indexget coll underflow")?;
                    let r = fresh!(Ty::I64);
                    // ListGet dispatches on the runtime collection kind (list index / dict key).
                    insts.push(S::CollOp(r, CollOp::ListGet, alloc::vec![coll, idx]));
                    stack.push(r);
                }
                P::IndexSet => {
                    // stack: coll, idx, val (val on top); Opal yields the value.
                    let val = stack.pop().ok_or("indexset val underflow")?;
                    let idx = stack.pop().ok_or("indexset idx underflow")?;
                    let coll = stack.pop().ok_or("indexset coll underflow")?;
                    let r = fresh!(Ty::I64);
                    insts.push(S::CollOp(r, CollOp::DictSet, alloc::vec![coll, idx, val]));
                    stack.push(val);
                }
                P::Pow | P::FloorDiv => {
                    let b = stack.pop().ok_or("pow rhs underflow")?;
                    let a = stack.pop().ok_or("pow lhs underflow")?;
                    let bi = if matches!(ins, P::Pow) { crate::ir::B::Pow } else { crate::ir::B::FloorDiv };
                    let r = fresh!(Ty::I64);
                    insts.push(S::Builtin(r, bi, alloc::vec![a, b]));
                    stack.push(r);
                }
                P::Slice => {
                    let end = stack.pop().ok_or("slice end underflow")?;
                    let start = stack.pop().ok_or("slice start underflow")?;
                    let coll = stack.pop().ok_or("slice coll underflow")?;
                    let r = fresh!(Ty::I64);
                    insts.push(S::CollOp(r, CollOp::Slice, alloc::vec![coll, start, end]));
                    stack.push(r);
                }
                P::StrFormat => {
                    let args = stack.pop().ok_or("format args underflow")?;
                    let fmt = stack.pop().ok_or("format fmt underflow")?;
                    let r = fresh!(Ty::Str);
                    insts.push(S::Builtin(r, crate::ir::B::Format, alloc::vec![fmt, args]));
                    stack.push(r);
                }
                P::DictGet => {
                    let dflt = stack.pop().ok_or("dictget default underflow")?;
                    let key = stack.pop().ok_or("dictget key underflow")?;
                    let coll = stack.pop().ok_or("dictget coll underflow")?;
                    let r = fresh!(Ty::I64);
                    insts.push(S::CollOp(r, CollOp::DictGetOr, alloc::vec![coll, key, dflt]));
                    stack.push(r);
                }
                P::Call(OpalBuiltin::Len) => {
                    let a = stack.pop().ok_or("len underflow")?;
                    let r = fresh!(Ty::I64);
                    insts.push(S::CollOp(r, CollOp::Len, alloc::vec![a]));
                    stack.push(r);
                }
                _ if matches!(call_shape(ins), Some((OpalBuiltin::SendTo, 2))) => {
                    // send(value, to): stack has value, to (to on top); returns 0.
                    let to = stack.pop().ok_or("send to underflow")?;
                    let val = stack.pop().ok_or("send val underflow")?;
                    insts.push(S::SendMsgTo(to, val));
                    let z = fresh!(Ty::I64); insts.push(S::I64(z, 0)); stack.push(z);
                }
                _ if matches!(call_shape(ins), Some((OpalBuiltin::RecvFrom, 1))) => {
                    let _sentinel = stack.pop().ok_or("recv sentinel underflow")?;
                    let r = fresh!(Ty::I64);
                    insts.push(S::RecvMsg(r));
                    stack.push(r);
                }
                _ if call_shape(ins).is_some() => {
                    let (b, argc) = call_shape(ins).unwrap();
                    let mut args = Vec::with_capacity(argc);
                    for _ in 0..argc { args.push(stack.pop().ok_or("builtin arg underflow")?); }
                    args.reverse();
                    let bi = map_builtin(b, argc).ok_or_else(|| unsupported(ins))?;
                    let ty = if matches!(bi, crate::ir::B::IsOk | crate::ir::B::IsErr | crate::ir::B::Contains
                        | crate::ir::B::StartsWith | crate::ir::B::EndsWith | crate::ir::B::Any | crate::ir::B::All) { Ty::Bool } else { Ty::I64 };
                    let r = fresh!(ty);
                    insts.push(S::Builtin(r, bi, args));
                    stack.push(r);
                }
                P::CallUser(idx, argc) => {
                    let mut args = Vec::with_capacity(*argc as usize);
                    for _ in 0..*argc {
                        args.push(stack.pop().ok_or("call arg underflow")?);
                    }
                    args.reverse();
                    let r = fresh!(Ty::I64);
                    insts.push(S::Call(r, *idx + 1, args)); // proto i -> program func i+1
                    stack.push(r);
                }
                P::GenNew(idx, argc) => {
                    let mut args = Vec::with_capacity(*argc as usize);
                    for _ in 0..*argc { args.push(stack.pop().ok_or("gen args underflow")?); }
                    args.reverse();
                    let r = fresh!(Ty::I64);
                    insts.push(S::GenNew(r, *idx + 1, args)); // proto i -> func i+1
                    stack.push(r);
                }
                P::GenNext => {
                    let gen = stack.pop().ok_or("gennext underflow")?;
                    // resume -> (value, found); push value then found (found on top).
                    let v = fresh!(Ty::I64);
                    let f = fresh!(Ty::I64);
                    insts.push(S::GenStep(v, f, gen));
                    stack.push(v);
                    stack.push(f);
                }
                P::Yield => {
                    let v = stack.pop().ok_or("yield underflow")?;
                    insts.push(S::Yield(v));
                }
                P::Spawn(argc) => {
                    // Opal: `spawn(fn())` — the target fn index was pushed before args; but the
                    // bytecode pops argc args and the function index is on the stack top below.
                    // Simplify: the fn index is the literal pushed just before (handled by the
                    // compiler as Spawn(argc) with idx pushed on stack). Pop idx then args.
                    let idx = stack.pop().ok_or("spawn idx underflow")?;
                    let mut args = Vec::with_capacity(*argc as usize);
                    for _ in 0..*argc { args.push(stack.pop().ok_or("spawn args underflow")?); }
                    args.reverse();
                    // idx is a runtime value; we require it to be a constant literal — look it up.
                    // Fall back: treat idx reg as unrepresentable; use a dynamic spawn.
                    let h = fresh!(Ty::I64);
                    insts.push(S::SpawnDyn(h, idx, args));
                    stack.push(h);
                }
                P::Await => {
                    let h = stack.pop().ok_or("await underflow")?;
                    let r = fresh!(Ty::Unit);
                    insts.push(S::Await(r, h));
                    stack.push(r);
                }
                P::Print => {
                    let v = stack.pop().ok_or("print underflow")?;
                    insts.push(S::Print(v));
                }
                P::Jmp(t) => {
                    let tgt = *pc_to_block.get(&(*t as usize)).ok_or("jmp target")?;
                    term = Some(Term::Jmp(tgt, stack.clone()));
                }
                P::Jz(t) => {
                    let c = stack.pop().ok_or("jz underflow")?;
                    let tgt = *pc_to_block.get(&(*t as usize)).ok_or("jz target")?;
                    let els = *pc_to_block.get(&(i + 1)).ok_or("jz fallthrough")?;
                    term = Some(Term::Br(c, els, stack.clone(), tgt, stack.clone()));
                }
                P::JzKeep(t) => {
                    // peek TOS; falsey -> jump keeping it (result is that value); truthy -> pop, fall.
                    let c = *stack.last().ok_or("jzkeep underflow")?;
                    let tgt = *pc_to_block.get(&(*t as usize)).ok_or("jzkeep target")?;
                    let els = *pc_to_block.get(&(i + 1)).ok_or("jzkeep fallthrough")?;
                    let mut fall = stack.clone();
                    fall.pop();
                    term = Some(Term::Br(c, els, fall, tgt, stack.clone()));
                }
                P::JnzKeep(t) => {
                    // peek TOS; truthy -> jump keeping it; falsey -> pop, fall.
                    let c = *stack.last().ok_or("jnzkeep underflow")?;
                    let tgt = *pc_to_block.get(&(*t as usize)).ok_or("jnzkeep target")?;
                    let els = *pc_to_block.get(&(i + 1)).ok_or("jnzkeep fallthrough")?;
                    let mut fall = stack.clone();
                    fall.pop();
                    term = Some(Term::Br(c, tgt, stack.clone(), els, fall));
                }
                P::Return => {
                    let v = match stack.pop() {
                        Some(v) => v,
                        None => {
                            let r = fresh!(Ty::I64);
                            insts.push(S::I64(r, 0));
                            r
                        }
                    };
                    term = Some(Term::Ret(v));
                }
                P::Halt => {
                    term = Some(Term::Halt);
                }
                other => return Err(unsupported(other)),
            }
            i += 1;
        }

        let term = match term {
            Some(t) => t,
            None => {
                if bi + 1 < starts.len() {
                    Term::Jmp((bi + 2) as u32, stack.clone())
                } else {
                    Term::Halt
                }
            }
        };
        blocks.push(Block { params, insts, term });
    }

    Ok(Func { name: String::from(name), blocks, types })
}
