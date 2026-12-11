//! Convert the legacy stack IR ([`crate::ir::Program`]) into the canonical SSA IR
//! ([`crate::ssa::Program`]).
//!
//! Several languages (Basalt, Opal's IR subset) already lower to the stack `ir::Program`.
//! This adapter runs them through the **one** SSA pipeline (and therefore all SSA backends)
//! without re-implementing their front-ends. It is a classic **stack → SSA** translation:
//!
//!   * we compute the stack height at every program point (dataflow over the flat pc CFG);
//!   * each *jump target* begins a new SSA basic block whose **block parameters** are the
//!     operand-stack values live on entry;
//!   * straight-line stack ops become SSA instructions operating on a symbolic value stack;
//!   * `Jz`/`Jnz`/`Jmp` become SSA `Br`/`Jmp` threading the value stack as block arguments;
//!     `Stash`/`Load` are a linear local array (in the SSA interpreter's cell arena via a
//!     dedicated local vector is overkill, so locals become SSA record fields).
//!
//! The supported subset is scalars (int/bool/str), arithmetic/compare/logic, locals,
//! `Call`/`Return`/`Halt`, and `Print`. Anything else returns `Err` so callers fall back to
//! the stack interpreter (honest tiering, not miscompilation).

use crate::ir::Instr;
use crate::ssa::{Block, Func, Inst as SInst, Program as SProgram, Term, Ty};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// Translate one stack function body to an SSA `Func`. `fidx_of` maps a call target (stack
/// func index) — preserved 1:1 since both use the same function ordering.
fn convert_func(name: &str, code: &[Instr], nparams: u8, nlocals: u16) -> Result<Func, String> {
    // -------- stack-height dataflow --------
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
                Instr::Stash(_) => (hi, alloc::vec![i + 1]),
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

    // -------- basic-block leaders: pc 0, every jump target, every fall-through after terminator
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

    // -------- allocate SSA registers: locals first (nlocals), then value stack regs --------
    // Locals are mutable across the function; SSA values are single-assignment, so we model
    // locals as a per-function "local array" via fresh Copy chains is complex. Instead we
    // give each local slot a stable register that is redefined by `Stash` — but SSA forbids
    // multiple defs. We model locals with a per-block block-parameter trick: seed each block's
    // param list with the current local registers. To keep it correct and simple, we keep a
    // value-stack-only SSA and translate Stash/Load by threading locals through block params
    // exactly like the operand stack.
    //
    // Practically: block params = [locals.., stack..]. We compute, per block, the incoming
    // locals and stack from the predecessor. This is a standard construction.

    // We need, for each block, the number of stack values at entry (= h[pc]) and the locals
    // (a fixed-size vector, always nlocals wide). So block param count = nlocals + h[entry].
    let mut blocks: Vec<Block> = Vec::with_capacity(starts.len());
    let mut types: Vec<Ty> = Vec::new();
    let mut next_reg = 0u32;
    let mut fresh = |types: &mut Vec<Ty>, ty: Ty| -> u32 {
        let r = next_reg;
        next_reg += 1;
        types.push(ty);
        r
    };

    // per-block: param regs (locals then stack). The ENTRY block is special: its params are
    // only the function's real parameters (call args); locals are zero-initialised in-block,
    // and the operand stack starts empty.
    let nl = nlocals as usize;
    let mut block_params: Vec<Vec<u32>> = Vec::with_capacity(starts.len());
    for (bi, &s) in starts.iter().enumerate() {
        if bi == 0 {
            // params = the function's declared parameters (nparams)
            let mut ps = Vec::with_capacity(nparams as usize);
            for _ in 0..nparams {
                ps.push(fresh(&mut types, Ty::I64));
            }
            block_params.push(ps);
        } else {
            let stk = if h[s] < 0 { 0 } else { h[s] as usize };
            let mut ps = Vec::with_capacity(nl + stk);
            for _ in 0..nl {
                ps.push(fresh(&mut types, Ty::I64));
            }
            for _ in 0..stk {
                ps.push(fresh(&mut types, Ty::I64));
            }
            block_params.push(ps);
        }
    }

    // Emit each block.
    let mut fixups: Vec<(usize, u32, Vec<u32>)> = Vec::new(); // handled inline
    for (bi, &start) in starts.iter().enumerate() {
        let end = if bi + 1 < starts.len() { starts[bi + 1] } else { n };
        let params = block_params[bi].clone();
        // local regs = params[0..nl], value stack = params[nl..]; entry block params are the
        // function args (become the first nparams locals); extra locals are zero-initialised.
        let mut insts: Vec<SInst> = Vec::new();
        let (mut locals, mut stack): (Vec<u32>, Vec<u32>) = if bi == 0 {
            let mut loc: Vec<u32> = params.clone();
            while loc.len() < nl {
                let r = fresh(&mut types, Ty::I64);
                insts.push(SInst::I64(r, 0));
                loc.push(r);
            }
            (loc, Vec::new())
        } else {
            (params[0..nl].to_vec(), params[nl..].to_vec())
        };
        let mut term: Option<Term> = None;

        let mut i = start;
        while i < end && term.is_none() {
            match &code[i] {
                Instr::PushInt(v) => {
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::I64(r, *v));
                    stack.push(r);
                }
                Instr::PushBool(v) => {
                    let r = fresh(&mut types, Ty::Bool);
                    insts.push(SInst::Bool(r, *v));
                    stack.push(r);
                }
                Instr::StrLit(s) => {
                    let r = fresh(&mut types, Ty::Str);
                    insts.push(SInst::Str(r, s.clone()));
                    stack.push(r);
                }
                Instr::Load(slot) => {
                    let v = *locals.get(*slot as usize).ok_or("load slot oob")?;
                    let r = fresh(&mut types, Ty::I64);
                    insts.push(SInst::Copy(r, v));
                    stack.push(r);
                }
                Instr::Stash(slot) => {
                    let v = *stack.last().ok_or("stash underflow")?;
                    let si = *slot as usize;
                    if si < locals.len() {
                        // redefine local: use a Copy into a fresh reg bound as the new local
                        let r = fresh(&mut types, Ty::I64);
                        insts.push(SInst::Copy(r, v));
                        locals[si] = r;
                    } else {
                        return Err("stash slot out of range".into());
                    }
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
                    // string ops are not in the SSA scalar subset yet -> honest fallback
                    return Err("stack->ssa: string ops not in subset".into());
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
                    term = Some(Term::Jmp(*pc_to_block.get(&(*t as usize)).ok_or("jmp target not a leader")?, thread(&locals, &stack)));
                }
                Instr::Jz(t) => {
                    // Jz: if c == 0 (falsey) jump to target; else fall through. In SSA Br,
                    // the first (then) edge is taken when cond is truthy -> fallthrough.
                    let c = stack.pop().ok_or("jz underflow")?;
                    let tgt = *pc_to_block.get(&(*t as usize)).ok_or("jz target not a leader")?;
                    let els = *pc_to_block.get(&(i + 1)).ok_or("jz fallthrough not a leader")?;
                    term = Some(Term::Br(c, els, thread(&locals, &stack), tgt, thread(&locals, &stack)));
                }
                Instr::Jnz(t) => {
                    // Jnz: if c != 0 (truthy) jump to target; Br then-edge=truthy -> target.
                    let c = stack.pop().ok_or("jnz underflow")?;
                    let tgt = *pc_to_block.get(&(*t as usize)).ok_or("jnz target not a leader")?;
                    let els = *pc_to_block.get(&(i + 1)).ok_or("jnz fallthrough not a leader")?;
                    term = Some(Term::Br(c, tgt, thread(&locals, &stack), els, thread(&locals, &stack)));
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
                // fell through the block boundary: continue into next block (should be a
                // leader), threading locals+stack.
                if bi + 1 < starts.len() {
                    Term::Jmp((bi + 1) as u32, thread(&locals, &stack))
                } else {
                    Term::Halt
                }
            }
        };
        blocks.push(Block { params, insts, term });
    }

    let _ = fixups;
    Ok(Func { name: String::from(name), blocks, types })
}

fn thread(locals: &[u32], stack: &[u32]) -> Vec<u32> {
    let mut v = Vec::with_capacity(locals.len() + stack.len());
    v.extend_from_slice(locals);
    v.extend_from_slice(stack);
    v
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
