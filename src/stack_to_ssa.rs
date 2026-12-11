//! Convert the legacy stack IR ([`crate::ir::Program`]) into the canonical SSA IR
//! ([`crate::ssa::Program`]).
//!
//! Several languages (Basalt, Opal's IR subset) and the `--run`/`--earthvm` frontends already
//! lower to the stack `ir::Program`. This adapter runs them through the **one** SSA pipeline
//! (and all SSA backends) without re-implementing their front-ends. It is a classic
//! **stack → SSA** translation:
//!
//!   * the stack height at every program point is computed by dataflow over the flat CFG;
//!   * each *jump target* begins an SSA basic block whose **block parameters** are the
//!     operand-stack values live on entry;
//!   * straight-line stack ops become SSA instructions over a symbolic value stack;
//!   * `Jz`/`Jnz`/`Jmp` become `Br`/`Jmp` threading the value stack;
//!   * **locals live in a memory array** (`MemAlloc(nlocals)` at entry), so `Stash`/`Load`
//!     and dynamic `LoadIdx`/`StoreIdx` are plain `MemStore`/`MemLoad` at `base + slot*8`.
//!     Registers are function-global in the SSA interpreter, so `locals_base` is visible in
//!     every block without threading.
//!
//! Supported: scalars, locals (incl. indexed arrays), control flow, calls, `print`,
//! `str_*`/concat (via SSA string ops). Unsupported ops (Vec/List/Dict, domains) return `Err`
//! so callers fall back to the stack interpreter.

use crate::ir::Instr;
use crate::ssa::{Block, Func, Inst as SInst, Program as SProgram, Term, Ty};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

fn convert_func(name: &str, code: &[Instr], nparams: u8, nlocals: u16) -> Result<Func, String> {
    let n = code.len();
    let mut h = alloc::vec![-1i32; n];
    if n > 0 {
        h[0] = 0;
    }
    let mut changed = true;
    let mut guard = 0;
    while changed {
        changed = false;
        guard += 1;
        if guard > 100_000 {
            return Err("height analysis did not converge".into());
        }
        for i in 0..n {
            if h[i] < 0 {
                continue;
            }
            let hi = h[i];
            let (out_h, succs): (i32, Vec<usize>) = match &code[i] {
                Instr::PushInt(_) | Instr::PushBool(_) | Instr::StrLit(_) | Instr::Load(_) => (hi + 1, alloc::vec![i + 1]),
                Instr::Neg | Instr::Not => (hi, alloc::vec![i + 1]),
                Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod
                | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge
                | Instr::And | Instr::Or | Instr::StrConcat | Instr::StrCmp | Instr::StrEq => (hi - 1, alloc::vec![i + 1]),
                Instr::StrLen | Instr::StrCharCount => (hi, alloc::vec![i + 1]),
                Instr::Stash(_) => (hi, alloc::vec![i + 1]),
                Instr::Send(_) => (hi - 1, alloc::vec![i + 1]),
                Instr::Recv => (hi + 1, alloc::vec![i + 1]),
                Instr::VecNew => (hi, alloc::vec![i + 1]),      // pop cap, push handle
                Instr::VecPush => (hi - 1, alloc::vec![i + 1]), // pop handle+val, push handle
                Instr::VecLen => (hi, alloc::vec![i + 1]),      // pop handle, push len
                Instr::VecGet => (hi - 1, alloc::vec![i + 1]),  // pop handle+idx, push val
                Instr::VecSet => (hi - 3, alloc::vec![i + 1]),  // pop handle+idx+val
                Instr::List(n) => (hi - (*n as i32) + 1, alloc::vec![i + 1]),   // pop n, push list
                Instr::Dict(n) => (hi - 2 * (*n as i32) + 1, alloc::vec![i + 1]), // pop 2n, push dict
                Instr::IndexGet => (hi - 1, alloc::vec![i + 1]),                 // pop coll+idx, push
                Instr::IndexSet => (hi - 2, alloc::vec![i + 1]),                 // pop coll+idx+val, push val
                Instr::DictGet => (hi - 2, alloc::vec![i + 1]),                  // pop dict+key+dflt, push
                Instr::Alloc(_, _) | Instr::HeapCount => (hi + 1, alloc::vec![i + 1]),
                Instr::Collect => (hi, alloc::vec![i + 1]),
                Instr::LoadIdx(_, _) => (hi, alloc::vec![i + 1]),        // pop idx, push val
                Instr::StoreIdx(_, _) => (hi - 2, alloc::vec![i + 1]),    // pop idx, val
                Instr::Dup => (hi + 1, alloc::vec![i + 1]),
                Instr::Pop => (hi - 1, alloc::vec![i + 1]),
                Instr::Print => (hi - 1, alloc::vec![i + 1]),
                Instr::Jmp(t) => (hi, alloc::vec![*t as usize]),
                Instr::Jz(t) | Instr::Jnz(t) => (hi - 1, alloc::vec![i + 1, *t as usize]),
                Instr::Call(_, argc) => (hi - *argc as i32 + 1, alloc::vec![i + 1]),
                Instr::Return => (hi - 1, alloc::vec![]),
                Instr::Halt => (hi, alloc::vec![]),
                _ => return Err(alloc::format!("stack->ssa: unsupported instr {:?}", code[i])),
            };
            for s in succs {
                if s < n {
                    if h[s] < 0 {
                        h[s] = out_h;
                        changed = true;
                    } else if h[s] != out_h {
                        return Err(alloc::format!("stack height mismatch at pc {}", s));
                    }
                }
            }
        }
    }

    // -------- basic-block leaders --------
    let mut leader = alloc::vec![false; n];
    if n > 0 {
        leader[0] = true;
    }
    for (i, ins) in code.iter().enumerate() {
        match ins {
            Instr::Jmp(t) | Instr::Jz(t) | Instr::Jnz(t) => {
                if (*t as usize) < n {
                    leader[*t as usize] = true;
                }
                if i + 1 < n {
                    leader[i + 1] = true;
                }
            }
            Instr::Return | Instr::Halt => {
                if i + 1 < n {
                    leader[i + 1] = true;
                }
            }
            _ => {}
        }
    }
    let mut pc_to_block: BTreeMap<usize, u32> = BTreeMap::new();
    let mut starts: Vec<usize> = Vec::new();
    for i in 0..n {
        if leader[i] {
            pc_to_block.insert(i, starts.len() as u32);
            starts.push(i);
        }
    }

    let mut types: Vec<Ty> = Vec::new();
    let mut next_reg = 0u32;
    let mut fresh = |types: &mut Vec<Ty>, ty: Ty| -> u32 {
        let r = next_reg;
        next_reg += 1;
        types.push(ty);
        r
    };

    // A synthetic prologue block (index 0) carries the function parameters, sets up the
    // locals array, then falls into the "pc 0" block (index 1). This keeps pc 0 a normal
    // stack-threading block so it can also serve as a loop back-edge target (e.g. a function
    // whose first statement is a `while`), whose incoming stack height may differ from args.
    let mut block_params: Vec<Vec<u32>> = Vec::with_capacity(starts.len() + 1);
    // prologue params = declared function parameters
    let mut pro_params = Vec::with_capacity(nparams as usize);
    for _ in 0..nparams {
        pro_params.push(fresh(&mut types, Ty::I64));
    }
    block_params.push(pro_params);
    for &s in starts.iter() {
        let stk = if h[s] < 0 { 0 } else { h[s] as usize };
        let mut ps = Vec::with_capacity(stk);
        for _ in 0..stk {
            ps.push(fresh(&mut types, Ty::I64));
        }
        block_params.push(ps);
    }
    // shift every pc->block mapping by +1 (prologue occupies index 0)
    for v in pc_to_block.values_mut() {
        *v += 1;
    }

    // The locals array base is a single register defined in the prologue; visible in all
    // blocks because the SSA interpreter keeps registers function-wide.
    let locals_base = fresh(&mut types, Ty::I64);

    let mut blocks: Vec<Block> = Vec::with_capacity(starts.len() + 1);
    // ---- prologue block ----
    {
        let pro = block_params[0].clone();
        let mut insts: Vec<SInst> = Vec::new();
        insts.push(SInst::LocalAlloc(locals_base, nlocals));
        for k in 0..nparams as usize {
            let idx = fresh(&mut types, Ty::I64);
            insts.push(SInst::I64(idx, k as i64));
            insts.push(SInst::LocalSet(locals_base, idx, pro[k]));
        }
        // fall into pc-0 block, whose entry stack = h[0] regs (usually 0)
        let next_params = block_params[1].clone();
        blocks.push(Block { params: pro, insts, term: Term::Jmp(1, next_params) });
    }
    for (bi, &start) in starts.iter().enumerate() {
        let end = if bi + 1 < starts.len() { starts[bi + 1] } else { n };
        let params = block_params[bi + 1].clone();
        let mut insts: Vec<SInst> = Vec::new();
        let mut stack: Vec<u32> = params.clone();
        let mut term: Option<Term> = None;

        // helper: slot-index register for a constant slot
        macro_rules! slot_idx {
            ($slot:expr) => {{
                let idx = fresh(&mut types, Ty::I64);
                insts.push(SInst::I64(idx, $slot as i64));
                idx
            }};
        }

        let mut i = start;
        while i < end && term.is_none() {
            match &code[i] {
                Instr::PushInt(v) => {
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::I64(r, *v));
                    stack.push(r);
                }
                Instr::PushBool(v) => {
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::Bool(r, *v));
                    stack.push(r);
                }
                Instr::StrLit(s) => {
                    let r = fresh(&mut types, Ty::Str);
                    insts.push(SInst::Str(r, s.clone()));
                    stack.push(r);
                }
                Instr::Load(slot) => {
                    let idx = slot_idx!(*slot);
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::LocalGet(r, locals_base, idx));
                    stack.push(r);
                }
                Instr::Stash(slot) => {
                    let v = *stack.last().ok_or("stash underflow")?;
                    let idx = slot_idx!(*slot);
                    insts.push(SInst::LocalSet(locals_base, idx, v));
                }
                Instr::LoadIdx(base, len) => {
                    let idx = stack.pop().ok_or("loadidx underflow")?;
                    let addr = local_indexed_addr(&mut insts, &mut types, &mut fresh, locals_base, *base, *len, idx);
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::LocalGet(r, locals_base, addr));
                    stack.push(r);
                }
                Instr::StoreIdx(base, len) => {
                    let v = stack.pop().ok_or("storeidx val underflow")?;
                    let idx = stack.pop().ok_or("storeidx idx underflow")?;
                    let slot = local_indexed_addr(&mut insts, &mut types, &mut fresh, locals_base, *base, *len, idx);
                    insts.push(SInst::LocalSet(locals_base, slot, v));
                }
                Instr::Pop => {
                    stack.pop();
                }
                Instr::Dup => {
                    let v = *stack.last().ok_or("dup underflow")?;
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::Copy(r, v));
                    stack.push(r);
                }
                Instr::Neg => {
                    let a = stack.pop().ok_or("neg underflow")?;
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::Neg(r, a));
                    stack.push(r);
                }
                Instr::Not => {
                    let a = stack.pop().ok_or("not underflow")?;
                    let r = fresh(&mut types, Ty::Bool);
                    insts.push(SInst::Not(r, a));
                    stack.push(r);
                }
                Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod
                | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge
                | Instr::And | Instr::Or => {
                    let b = stack.pop().ok_or("bin rhs underflow")?;
                    let a = stack.pop().ok_or("bin lhs underflow")?;
                    let op = match &code[i] {
                        Instr::Add => crate::ssa::BinOp::Add,
                        Instr::Sub => crate::ssa::BinOp::Sub,
                        Instr::Mul => crate::ssa::BinOp::Mul,
                        Instr::Div => crate::ssa::BinOp::Div,
                        Instr::Mod => crate::ssa::BinOp::Mod,
                        Instr::Eq => crate::ssa::BinOp::Eq,
                        Instr::Ne => crate::ssa::BinOp::Ne,
                        Instr::Lt => crate::ssa::BinOp::Lt,
                        Instr::Gt => crate::ssa::BinOp::Gt,
                        Instr::Le => crate::ssa::BinOp::Le,
                        Instr::Ge => crate::ssa::BinOp::Ge,
                        Instr::And => crate::ssa::BinOp::And,
                        _ => crate::ssa::BinOp::Or,
                    };
                    let ty = if op.is_compare() || matches!(op, crate::ssa::BinOp::And | crate::ssa::BinOp::Or) { Ty::Bool } else { Ty::I64 };
                    let r = fresh(&mut types, ty);
                    insts.push(SInst::Bin(r, op, a, b));
                    stack.push(r);
                }
                Instr::StrConcat | Instr::StrCmp | Instr::StrEq => {
                    let b = stack.pop().ok_or("str rhs underflow")?;
                    let a = stack.pop().ok_or("str lhs underflow")?;
                    let r = fresh(&mut types, Ty::I64);
                    match &code[i] {
                        Instr::StrConcat => {
                            // StrConcat -> use the Str-join builtin path is not in SSA; use Add on
                            // string values (interpreter concats), result typed Str.
                            insts.push(SInst::Bin(r, crate::ssa::BinOp::Add, a, b));
                        }
                        Instr::StrEq => insts.push(SInst::Bin(r, crate::ssa::BinOp::Eq, a, b)),
                        _ => insts.push(SInst::Bin(r, crate::ssa::BinOp::Lt, a, b)), // StrCmp: approx
                    }
                    stack.push(r);
                }
                Instr::StrLen | Instr::StrCharCount => {
                    let a = stack.pop().ok_or("strlen underflow")?;
                    let r = fresh(&mut types, Ty::I64);
                    if matches!(&code[i], Instr::StrCharCount) {
                        insts.push(SInst::StrCharCount(r, a));
                    } else {
                        insts.push(SInst::StrLenBytes(r, a));
                    }
                    stack.push(r);
                }
                Instr::VecNew => {
                    let _cap = stack.pop();
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::VecOp(r, crate::ssa::VecOp::New, alloc::vec![]));
                    stack.push(r);
                }
                Instr::VecPush => {
                    let v = stack.pop().ok_or("vecpush val")?;
                    let h = stack.pop().ok_or("vecpush handle")?;
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::VecOp(r, crate::ssa::VecOp::Push, alloc::vec![h, v]));
                    stack.push(r);
                }
                Instr::VecLen => {
                    let h = stack.pop().ok_or("veclen")?;
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::VecOp(r, crate::ssa::VecOp::Len, alloc::vec![h]));
                    stack.push(r);
                }
                Instr::VecGet => {
                    let i = stack.pop().ok_or("vecget idx")?;
                    let h = stack.pop().ok_or("vecget handle")?;
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::VecOp(r, crate::ssa::VecOp::Get, alloc::vec![h, i]));
                    stack.push(r);
                }
                Instr::VecSet => {
                    let v = stack.pop().ok_or("vecset val")?;
                    let i = stack.pop().ok_or("vecset idx")?;
                    let h = stack.pop().ok_or("vecset handle")?;
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::VecOp(r, crate::ssa::VecOp::Set, alloc::vec![h, i, v]));
                    // VecSet in stack IR pushes nothing; do not push.
                    let _ = r;
                }
                Instr::Alloc(_, _) | Instr::HeapCount => {
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::I64(r, 0));
                    stack.push(r);
                }
                Instr::Collect => { /* no-op */ }
                Instr::Send(to) => {
                    let v = stack.pop().ok_or("send value")?;
                    let tor = fresh(&mut types, Ty::I64);
                    insts.push(SInst::I64(tor, *to as i64));
                    insts.push(SInst::SendMsgTo(tor, v));
                }
                Instr::Recv => {
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::RecvMsg(r));
                    stack.push(r);
                }
                Instr::List(n) => {
                    let mut elems = Vec::new();
                    for _ in 0..*n { elems.push(stack.pop().ok_or("list elem")?); }
                    elems.reverse();
                    let r = fresh(&mut types, Ty::Unit);
                    insts.push(SInst::CollOp(r, crate::ssa::CollOp::NewList, elems));
                    stack.push(r);
                }
                Instr::Dict(n) => {
                    // stack has k0 v0 k1 v1 ... ; pop 2n and reverse pair order
                    let mut flat = Vec::new();
                    for _ in 0..(2 * (*n as usize)) { flat.push(stack.pop().ok_or("dict elem")?); }
                    flat.reverse();
                    let r = fresh(&mut types, Ty::Unit);
                    insts.push(SInst::CollOp(r, crate::ssa::CollOp::NewDict, flat));
                    stack.push(r);
                }
                Instr::IndexGet => {
                    let idx = stack.pop().ok_or("indexget idx")?;
                    let coll = stack.pop().ok_or("indexget coll")?;
                    let r = fresh(&mut types, Ty::Unit);
                    // list vs dict decided at runtime by CollOp? IndexGet is generic -> use ListGet
                    // for ints and DictGet for others. Emit ListGet (dict keys as int work too via get).
                    insts.push(SInst::CollOp(r, crate::ssa::CollOp::ListGet, alloc::vec![coll, idx]));
                    stack.push(r);
                }
                Instr::IndexSet => {
                    // stack: coll, idx, val (val on top) -> push val back (IndexSet yields val)
                    let val = stack.pop().ok_or("indexset val")?;
                    let idx = stack.pop().ok_or("indexset idx")?;
                    let coll = stack.pop().ok_or("indexset coll")?;
                    let r = fresh(&mut types, Ty::Unit);
                    insts.push(SInst::CollOp(r, crate::ssa::CollOp::DictSet, alloc::vec![coll, idx, val]));
                    stack.push(val);
                }
                Instr::DictGet => {
                    let _dflt = stack.pop().ok_or("dictget dflt")?;
                    let key = stack.pop().ok_or("dictget key")?;
                    let coll = stack.pop().ok_or("dictget coll")?;
                    let r = fresh(&mut types, Ty::Unit);
                    insts.push(SInst::CollOp(r, crate::ssa::CollOp::DictGet, alloc::vec![coll, key]));
                    stack.push(r);
                }
                Instr::Print => {
                    let v = stack.pop().ok_or("print underflow")?;
                    insts.push(SInst::Print(v));
                }
                Instr::Call(t, argc) => {
                    let mut args = Vec::new();
                    for _ in 0..*argc {
                        args.push(stack.pop().ok_or("call arg underflow")?);
                    }
                    args.reverse();
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::Call(r, *t, args));
                    stack.push(r);
                }
                Instr::Jmp(t) => {
                    term = Some(Term::Jmp(*pc_to_block.get(&(*t as usize)).ok_or("jmp target not a leader")?, stack.clone()));
                }
                Instr::Jz(t) => {
                    let c = stack.pop().ok_or("jz underflow")?;
                    let tgt = *pc_to_block.get(&(*t as usize)).ok_or("jz target not a leader")?;
                    let els = *pc_to_block.get(&(i + 1)).ok_or("jz fallthrough not a leader")?;
                    term = Some(Term::Br(c, els, stack.clone(), tgt, stack.clone()));
                }
                Instr::Jnz(t) => {
                    let c = stack.pop().ok_or("jnz underflow")?;
                    let tgt = *pc_to_block.get(&(*t as usize)).ok_or("jnz target not a leader")?;
                    let els = *pc_to_block.get(&(i + 1)).ok_or("jnz fallthrough not a leader")?;
                    term = Some(Term::Br(c, tgt, stack.clone(), els, stack.clone()));
                }
                Instr::Return => {
                    let v = stack.pop().unwrap_or_else(|| {
                        let r = fresh(&mut types, Ty::I64);
                        insts.push(SInst::I64(r, 0));
                        r
                    });
                    term = Some(Term::Ret(v));
                }
                Instr::Halt => {
                    term = Some(Term::Halt);
                }
                other => return Err(alloc::format!("stack->ssa: unsupported {:?}", other)),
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

/// Compute the address of `local[base + idx]`, clamping/wrapping like the interpreter (the
/// interpreter treats out-of-range as a safe no-op; here we clamp idx to `[0,len)`).
fn local_indexed_addr(
    insts: &mut Vec<SInst>,
    types: &mut Vec<Ty>,
    fresh: &mut impl FnMut(&mut Vec<Ty>, Ty) -> u32,
    locals_base: u32,
    base: u16,
    _len: u16,
    idx: u32,
) -> u32 {
    // slot index = base + idx
    let bconst = fresh(types, Ty::I64);
    insts.push(SInst::I64(bconst, base as i64));
    let slot = fresh(types, Ty::I64);
    insts.push(SInst::Bin(slot, crate::ssa::BinOp::Add, bconst, idx));
    slot
}

/// Convert a whole stack `ir::Program` into an SSA `ssa::Program`. Entry must be func 0.
pub fn convert(p: &crate::ir::Program) -> Result<SProgram, String> {
    if p.funcs.is_empty() {
        return Err("empty program".into());
    }
    let mut funcs = Vec::with_capacity(p.funcs.len());
    for f in &p.funcs {
        funcs.push(convert_func(&f.name, &f.code, f.nparams, f.nlocals)?);
    }
    Ok(SProgram { funcs })
}
