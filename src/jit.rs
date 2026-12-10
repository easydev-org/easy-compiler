//! JIT tier for Nodule — compile the numeric core of the VM IR to native x86-64.
//!
//! This turns Nodule from "interpreted multi-domain VM" into a genuine **heavy
//! runtime** (R3): the same `Instr` IR can be either interpreted or lowered to
//! machine code via cranelift. This v0 JITs the **integer/compare/jump** subset to
//! a single native function `fn() -> i64` (the return value is the top-of-stack at
//! `Halt`); heap/IO ops fall back to the interpreter (a real runtime tiers: cold
//! code interpreted, hot numeric loops jitted).
//!
//! The codegen is `no_std` (cranelift). *Executing* the emitted bytes (mmap PROT_EXEC
//! + calling the pointer) is the host's job and lives in the std binary/test, since
//! it needs OS memory + `transmute`.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{self, types, AbiParam, Function, InstBuilder, Signature, UserFuncName};
use cranelift_codegen::isa::{self, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};

use crate::ir::Instr;

/// Serialize cranelift compiles: the vendored timing uses a global RefCell that is
/// not thread-safe under concurrent compiles (tests run in parallel). A no_std spin
/// lock makes compilation deterministic.
static JIT_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
struct JitGuard;
impl JitGuard {
    fn acquire() -> JitGuard {
        use core::sync::atomic::Ordering;
        while JIT_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            core::hint::spin_loop();
        }
        JitGuard
    }
}
impl Drop for JitGuard { fn drop(&mut self) { JIT_LOCK.store(false, core::sync::atomic::Ordering::Release); } }

fn make_isa() -> Result<Arc<dyn TargetIsa>, String> {
    let mut b = settings::builder();
    b.set("is_pic", "false").map_err(|e| alloc::format!("{}", e))?;
    let flags = settings::Flags::new(b);
    use core::str::FromStr;
    let triple = target_lexicon::Triple::from_str("x86_64-unknown-none").map_err(|e| alloc::format!("{}", e))?;
    isa::lookup(triple).map_err(|e| alloc::format!("{}", e))?.finish(flags).map_err(|e| alloc::format!("{}", e))
}

/// Can this program be JIT-compiled by the numeric subset? (no heap/IO/send/recv)
pub fn is_jittable(program: &[Instr]) -> bool {
    program.iter().all(|i| matches!(i,
        Instr::PushInt(_) | Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod
        | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge
        | Instr::Neg | Instr::Jmp(_) | Instr::Jz(_) | Instr::Halt))
}

/// Can this program be JIT-compiled WITH runtime-service calls? (numeric + the
/// service ops Alloc/Collect/HeapCount/Send/Print; no Stash/Load/Str/Recv.)
pub fn is_jittable_services(program: &[Instr]) -> bool {
    program.iter().all(|i| matches!(i,
        Instr::PushInt(_) | Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod
        | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge | Instr::Neg
        | Instr::Jmp(_) | Instr::Jz(_) | Instr::Halt
        | Instr::Alloc(_, _) | Instr::Collect | Instr::HeapCount | Instr::Send(_) | Instr::Print
        | Instr::Stash(_) | Instr::Load(_) | Instr::Pop))
}

/// Compile a jittable program to native-code bytes. The result is a function with
/// signature `fn() -> i64` returning the value on top of the (virtual) stack at Halt.
/// Uses a real machine stack of `V`-slots for pushes so the JIT matches the
/// interpreter's stack semantics for the numeric subset.
pub fn compile(program: &[Instr]) -> Result<Vec<u8>, String> {
    let _guard = JitGuard::acquire();
    if !is_jittable(program) { return Err("program not jittable (numeric subset only)".into()); }
    let isa = make_isa()?;
    let mut sig = Signature::new(isa.default_call_conv());
    sig.returns.push(AbiParam::new(types::I64));
    let mut func = Function::with_name_signature(UserFuncName::user(0, 0), sig);

    let mut ctx2 = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut func, &mut ctx2);

    // map each program pc to a cranelift block
    let n = program.len();
    let mut blocks: Vec<ir::Block> = Vec::with_capacity(n);
    let entry = fb.create_block();
    for _ in 0..n { blocks.push(fb.create_block()); }
    fb.append_block_params_for_function_params(entry);

    // operand stack held in BlockParams at each block boundary (simplest correct
    // model: each block takes the carried value stack as params). We instead use a
    // small fixed spill array on the machine stack for simplicity and correctness.
    let mut spill_var = Variable::from_u32(0);
    fb.declare_var(spill_var, types::I64);

    // entry: init spill pointer to a stack array via cranelift stack slots is awkward;
    // we use a register-tracked stack of up to N values using block params instead.
    // Simpler: model the operand stack as block params. Each block has `sp` params
    // where sp = height at that pc. We compute heights by a forward pass.
    // --- compute stack height at each pc (for jittable, straight-line+loops) ---
    let heights = stack_heights(program)?;

    // entry jumps to block 0 with empty stack
    fb.switch_to_block(entry);
    fb.seal_block(entry);

    // We must set block params before use; create params now.
    let mut block_params: Vec<Vec<ir::Value>> = Vec::with_capacity(n);
    for i in 0..n {
        let h = heights[i].max(0) as usize;
        let mut ps = Vec::with_capacity(h);
        for _ in 0..h { ps.push(fb.append_block_param(blocks[i], types::I64)); }
        block_params.push(ps);
    }
    fb.ins().jump(blocks[0], &[]);
    fb.seal_block(blocks[0]);

    let mut i = 0usize;
    while i < n {
        fb.switch_to_block(blocks[i]);
        let mut st: Vec<ir::Value> = block_params[i].clone();
        match &program[i] {
            Instr::PushInt(v) => { let x = fb.ins().iconst(types::I64, *v); st.push(x); fb.ins().jump(blocks[i + 1], &st); }
            Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod => {
                let b = st.pop().ok_or("underflow")?; let a = st.pop().ok_or("underflow")?;
                let v = match &program[i] { Instr::Add => fb.ins().iadd(a, b), Instr::Sub => fb.ins().isub(a, b), Instr::Mul => fb.ins().imul(a, b), Instr::Div => fb.ins().sdiv(a, b), _ => fb.ins().srem(a, b) };
                st.push(v); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Neg => { let a = st.pop().ok_or("underflow")?; let v = fb.ins().ineg(a); st.push(v); fb.ins().jump(blocks[i + 1], &st); }
            Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => {
                use ir::condcodes::IntCC;
                let b = st.pop().ok_or("underflow")?; let a = st.pop().ok_or("underflow")?;
                let cc = match &program[i] { Instr::Eq => IntCC::Equal, Instr::Ne => IntCC::NotEqual, Instr::Lt => IntCC::SignedLessThan, Instr::Gt => IntCC::SignedGreaterThan, Instr::Le => IntCC::SignedLessThanOrEqual, _ => IntCC::SignedGreaterThanOrEqual };
                let c = fb.ins().icmp(cc, a, b);
                let w = fb.ins().uextend(types::I64, c);
                st.push(w); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Jmp(t) => { fb.ins().jump(blocks[*t as usize], &st); }
            Instr::Jz(t) => {
                let c = st.pop().ok_or("underflow")?;
                let z = fb.ins().iconst(types::I64, 0);
                let isz = fb.ins().icmp(ir::condcodes::IntCC::Equal, c, z);
                fb.ins().brif(isz, blocks[*t as usize], &st, blocks[i + 1], &st);
            }
            Instr::Halt => {
                let v = st.pop().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
                fb.ins().return_(&[v]);
            }
            _ => return Err("non-jittable instr".into()),
        }
        i += 1;
    }
    // If we fell off the end without Halt (shouldn't), return 0.
    // (Halt always present in compiled programs.)

    fb.seal_all_blocks();
    fb.finalize();

    let mut ctx = Context::for_function(func);
    let mut cp = ControlPlane::default();
    let compiled = ctx.compile(&*isa, &mut cp).map_err(|e| alloc::format!("{:?}", e))?;
    Ok(compiled.code_buffer().to_vec())
}

/// Compute the operand-stack height at each pc via a forward dataflow. For valid
/// jittable programs heights converge; loops with balanced stacks are fine.
fn stack_heights(program: &[Instr]) -> Result<Vec<i32>, String> {
    let n = program.len();
    let mut h = alloc::vec![-1i32; n];
    h[0] = 0;
    let mut changed = true;
    let mut guard = 0;
    while changed {
        changed = false;
        guard += 1;
        if guard > 10_000 { return Err("height analysis did not converge".into()); }
        for i in 0..n {
            if h[i] < 0 { continue; }
            let (out_h, succs): (i32, Vec<usize>) = match &program[i] {
                Instr::PushInt(_) => (h[i] + 1, alloc::vec![i + 1]),
                Instr::Neg => (h[i], alloc::vec![i + 1]),
                Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod
                | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => (h[i] - 1, alloc::vec![i + 1]),
                Instr::Jmp(t) => (h[i], alloc::vec![*t as usize]),
                Instr::Jz(t) => (h[i] - 1, alloc::vec![i + 1, *t as usize]),
                Instr::Halt => (h[i], alloc::vec![]),
                _ => return Err("non-jittable".into()),
            };
            for s in succs {
                if s < n {
                    if h[s] < 0 { h[s] = out_h; changed = true; }
                    else if h[s] != out_h { return Err(alloc::format!("stack height mismatch at {}", s)); }
                }
            }
        }
    }
    Ok(h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    // JIT tests here only check *codegen* (bytes produced) since executing requires
    // mmap+transmute (std). Execution equivalence is tested in the std bin tests.
    #[test]
    fn compiles_numeric_program() {
        let prog = vec![Instr::PushInt(1), Instr::PushInt(2), Instr::Add, Instr::Halt];
        let bytes = compile(&prog).unwrap();
        assert!(!bytes.is_empty());
    }
    #[test]
    fn rejects_non_jittable() {
        let prog = vec![Instr::PushStr("x".into()), Instr::Halt];
        assert!(compile(&prog).is_err());
    }
    #[test]
    fn compiles_service_program() {
        let prog = vec![Instr::Alloc(1, 0), Instr::HeapCount, Instr::Print, Instr::Halt];
        assert!(is_jittable_services(&prog));
        let bytes = compile_services(&prog).unwrap();
        assert!(!bytes.is_empty());
    }

    #[test]
    fn heights_ok() {
        let prog = vec![Instr::PushInt(1), Instr::PushInt(2), Instr::Add, Instr::Halt];
        assert_eq!(stack_heights(&prog).unwrap()[0], 0);
    }
}

/// Compile a service-capable program to native code that CALLS BACK into the runtime.
/// Signature: `extern "C" fn(ctx: i64, svc_table: i64, dom: i64) -> i64`. Service
/// ops load a fn pointer from `svc_table` (a `nodule::Services`) and `call_indirect`:
///   Alloc(tag):   push val = alloc(ctx, dom, tag)      (a handle as i64)
///   Collect:      collect(ctx, dom, 0)
///   HeapCount:    push live_count(ctx, dom, 0)
///   Send(to):     v=pop; send(ctx, to, v)
///   Print:        v=pop; emit_int(ctx, dom, v)
pub fn compile_services(program: &[Instr]) -> Result<Vec<u8>, String> {
    let _guard = JitGuard::acquire();
    if !is_jittable_services(program) { return Err("program not service-jittable".into()); }
    let isa = make_isa()?;
    let mut sig = Signature::new(isa.default_call_conv());
    for _ in 0..3 { sig.params.push(AbiParam::new(types::I64)); } // ctx, svc, dom
    sig.returns.push(AbiParam::new(types::I64));
    let mut func = Function::with_name_signature(UserFuncName::user(0, 0), sig);
    let mut ctx2 = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut func, &mut ctx2);

    let n = program.len();
    // locals array on the machine stack: max slot index + 1 words.
    let mut nslots: usize = 1;
    for ins in program { match ins { Instr::Stash(slot) | Instr::Load(slot) => { let s = *slot as usize + 1; if s > nslots { nslots = s; } }, _ => {} } }
    let locals_slot = fb.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData {
        kind: cranelift_codegen::ir::StackSlotKind::ExplicitSlot,
        size: (nslots * 8) as u32,
        align_shift: 3,
    });
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    let mut blocks: Vec<ir::Block> = Vec::with_capacity(n);
    for _ in 0..n { blocks.push(fb.create_block()); }

    // ctx/svc/dom as variables so every block can use them.
    let vctx = Variable::from_u32(0); let vsvc = Variable::from_u32(1); let vdom = Variable::from_u32(2);
    fb.declare_var(vctx, types::I64); fb.declare_var(vsvc, types::I64); fb.declare_var(vdom, types::I64);
    // a flat "call shape": extern fn(ctx,a,b)->i64
    let mut csig = Signature::new(isa.default_call_conv());
    for _ in 0..3 { csig.params.push(AbiParam::new(types::I64)); }
    csig.returns.push(AbiParam::new(types::I64));
    let call_sig = fb.import_signature(csig);

    let heights = stack_heights_services(program)?;
    fb.switch_to_block(entry); fb.seal_block(entry);
    let params = fb.block_params(entry).to_vec();
    fb.def_var(vctx, params[0]); fb.def_var(vsvc, params[1]); fb.def_var(vdom, params[2]);

    let mut block_params: Vec<Vec<ir::Value>> = Vec::with_capacity(n);
    for i in 0..n {
        let h = heights[i].max(0) as usize;
        let mut ps = Vec::with_capacity(h);
        for _ in 0..h { ps.push(fb.append_block_param(blocks[i], types::I64)); }
        block_params.push(ps);
    }
    fb.ins().jump(blocks[0], &[]);
    fb.seal_block(blocks[0]);

    // helper to load a service fn pointer at byte offset `off`
    let load_svc = |fb: &mut FunctionBuilder, vsvc: Variable, off: i64| -> ir::Value {
        let svc = fb.use_var(vsvc);
        fb.ins().load(types::I64, ir::MemFlags::trusted(), svc, off as i32)
    };

    let mut i = 0usize;
    while i < n {
        fb.switch_to_block(blocks[i]);
        let mut st: Vec<ir::Value> = block_params[i].clone();
        match &program[i] {
            Instr::PushInt(v) => { let x = fb.ins().iconst(types::I64, *v); st.push(x); fb.ins().jump(blocks[i + 1], &st); }
            Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod => {
                let b = st.pop().ok_or("underflow")?; let a = st.pop().ok_or("underflow")?;
                let v = match &program[i] { Instr::Add => fb.ins().iadd(a, b), Instr::Sub => fb.ins().isub(a, b), Instr::Mul => fb.ins().imul(a, b), Instr::Div => fb.ins().sdiv(a, b), _ => fb.ins().srem(a, b) };
                st.push(v); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Neg => { let a = st.pop().ok_or("underflow")?; let v = fb.ins().ineg(a); st.push(v); fb.ins().jump(blocks[i + 1], &st); }
            Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => {
                use ir::condcodes::IntCC;
                let b = st.pop().ok_or("underflow")?; let a = st.pop().ok_or("underflow")?;
                let cc = match &program[i] { Instr::Eq => IntCC::Equal, Instr::Ne => IntCC::NotEqual, Instr::Lt => IntCC::SignedLessThan, Instr::Gt => IntCC::SignedGreaterThan, Instr::Le => IntCC::SignedLessThanOrEqual, _ => IntCC::SignedGreaterThanOrEqual };
                let c = fb.ins().icmp(cc, a, b); let w = fb.ins().uextend(types::I64, c); st.push(w); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Alloc(tag, _n) => {
                let f = load_svc(&mut fb, vsvc, 8);   // offset 8 = alloc
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                let tagv = fb.ins().iconst(types::I64, *tag as i64);
                let h = fb.ins().call_indirect(call_sig, f, &[ctx, dom, tagv]);
                let r = fb.inst_results(h)[0];
                st.push(r); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Collect => {
                let f = load_svc(&mut fb, vsvc, 16); // collect
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0);
                fb.ins().call_indirect(call_sig, f, &[ctx, dom, z]);
                fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::HeapCount => {
                let f = load_svc(&mut fb, vsvc, 32); // live_count
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0);
                let c = fb.ins().call_indirect(call_sig, f, &[ctx, dom, z]);
                let r = fb.inst_results(c)[0]; st.push(r); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Send(to) => {
                let v = st.pop().ok_or("underflow")?;
                let f = load_svc(&mut fb, vsvc, 40); // send
                let ctx = fb.use_var(vctx); let tov = fb.ins().iconst(types::I64, *to as i64);
                fb.ins().call_indirect(call_sig, f, &[ctx, tov, v]);
                fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Print => {
                let v = st.pop().ok_or("underflow")?;
                let f = load_svc(&mut fb, vsvc, 24); // emit_int
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                fb.ins().call_indirect(call_sig, f, &[ctx, dom, v]);
                fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Pop => { let _ = st.pop(); fb.ins().jump(blocks[i + 1], &st); }
            Instr::Stash(slot) => {
                let v = *st.last().ok_or("underflow")?;
                let base = fb.ins().stack_addr(types::I64, locals_slot, 0);
                fb.ins().store(ir::MemFlags::trusted(), v, base, (*slot as i32) * 8);
                fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Load(slot) => {
                let base = fb.ins().stack_addr(types::I64, locals_slot, 0);
                let v = fb.ins().load(types::I64, ir::MemFlags::trusted(), base, (*slot as i32) * 8);
                st.push(v); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Jmp(t) => { fb.ins().jump(blocks[*t as usize], &st); }
            Instr::Jz(t) => {
                let c = st.pop().ok_or("underflow")?;
                let z = fb.ins().iconst(types::I64, 0);
                let isz = fb.ins().icmp(ir::condcodes::IntCC::Equal, c, z);
                fb.ins().brif(isz, blocks[*t as usize], &st, blocks[i + 1], &st);
            }
            Instr::Halt => { let v = st.pop().unwrap_or_else(|| fb.ins().iconst(types::I64, 0)); fb.ins().return_(&[v]); }
            _ => return Err("non-service-jittable instr".into()),
        }
        i += 1;
    }
    fb.seal_all_blocks();
    fb.finalize();
    let mut ctx = Context::for_function(func);
    let mut cp = ControlPlane::default();
    let compiled = ctx.compile(&*isa, &mut cp).map_err(|e| alloc::format!("{:?}", e))?;
    Ok(compiled.code_buffer().to_vec())
}

fn stack_heights_services(program: &[Instr]) -> Result<Vec<i32>, String> {
    let n = program.len();
    let mut h = alloc::vec![-1i32; n];
    h[0] = 0;
    let mut changed = true; let mut guard = 0;
    while changed {
        changed = false; guard += 1; if guard > 10_000 { return Err("height analysis did not converge".into()); }
        for i in 0..n {
            if h[i] < 0 { continue; }
            let (out_h, succs): (i32, Vec<usize>) = match &program[i] {
                Instr::PushInt(_) | Instr::Alloc(_, _) | Instr::HeapCount => (h[i] + 1, alloc::vec![i + 1]),
                Instr::Neg => (h[i], alloc::vec![i + 1]),
                Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod
                | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => (h[i] - 1, alloc::vec![i + 1]),
                Instr::Send(_) | Instr::Print | Instr::Pop => (h[i] - 1, alloc::vec![i + 1]),
                Instr::Stash(_) => (h[i], alloc::vec![i + 1]),
                Instr::Load(_) => (h[i] + 1, alloc::vec![i + 1]),
                Instr::Collect => (h[i], alloc::vec![i + 1]),
                Instr::Jmp(t) => (h[i], alloc::vec![*t as usize]),
                Instr::Jz(t) => (h[i] - 1, alloc::vec![i + 1, *t as usize]),
                Instr::Halt => (h[i], alloc::vec![]),
                _ => return Err("non-service-jittable".into()),
            };
            for s in succs { if s < n { if h[s] < 0 { h[s] = out_h; changed = true; } else if h[s] != out_h { return Err(alloc::format!("stack height mismatch at {}", s)); } } }
        }
    }
    Ok(h)
}
