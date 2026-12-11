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

/// All cranelift compiles — backend (AOT) and JIT — share ONE global lock because
/// the vendored cranelift timing uses a process-global RefCell. Hold the backend's
/// guard inside JitGuard so both paths exclude each other (parallel tests race otherwise).
struct JitGuard(CompileGuard);
impl JitGuard { fn acquire() -> JitGuard { JitGuard(CompileGuard::acquire()) } }

/// Process-global lock serializing cranelift compiles (the vendored cranelift's timing uses
/// a process-global RefCell). Lives here now (was in backend.rs, which is retiring).
static COMPILE_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub struct CompileGuard;
impl CompileGuard {
    pub fn acquire() -> Self {
        use core::sync::atomic::Ordering;
        while COMPILE_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            core::hint::spin_loop();
        }
        CompileGuard
    }
}
impl Drop for CompileGuard {
    fn drop(&mut self) { COMPILE_LOCK.store(false, core::sync::atomic::Ordering::Release); }
}

/// Public RAII guard so other cranelift-using backend modules (ssa_native) serialize.
pub fn guard() -> CompileGuard {
    CompileGuard::acquire()
}

pub fn make_isa() -> Result<Arc<dyn TargetIsa>, String> {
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
        Instr::PushInt(_) | Instr::PushBool(_) | Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod
        | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge
        | Instr::Neg | Instr::Jmp(_) | Instr::Jz(_) | Instr::Halt))
}

/// Can this program be JIT-compiled WITH runtime-service calls? (numeric + the
/// service ops Alloc/Collect/HeapCount/Send/Print; no Stash/Load/Str/Recv.)
pub fn is_jittable_services(program: &[Instr]) -> bool {
    program.iter().all(|i| matches!(i,
        Instr::PushInt(_) | Instr::PushBool(_) | Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod
        | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge | Instr::Neg
        | Instr::Jmp(_) | Instr::Jz(_) | Instr::Halt
        | Instr::Alloc(_, _) | Instr::Collect | Instr::HeapCount | Instr::Send(_) | Instr::Print
        | Instr::Stash(_) | Instr::Load(_) | Instr::LoadIdx(_, _) | Instr::StoreIdx(_, _) | Instr::Pop
        | Instr::VecNew | Instr::VecPush | Instr::VecLen | Instr::VecGet | Instr::VecSet))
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
                Instr::Call(_, argc) => (h[i] - *argc as i32 + 1, alloc::vec![i + 1]),
                Instr::VecNew => (h[i], alloc::vec![i + 1]),
                Instr::VecPush => (h[i] - 1, alloc::vec![i + 1]),
                Instr::VecLen => (h[i], alloc::vec![i + 1]),
                Instr::VecGet => (h[i] - 1, alloc::vec![i + 1]),
                Instr::VecSet => (h[i] - 3, alloc::vec![i + 1]),
                Instr::Stash(_) => (h[i], alloc::vec![i + 1]),
                Instr::Load(_) => (h[i] + 1, alloc::vec![i + 1]),
                Instr::LoadIdx(_, _) => (h[i], alloc::vec![i + 1]),
                Instr::StoreIdx(_, _) => (h[i] - 2, alloc::vec![i + 1]),
                Instr::Return => (h[i] - 1, alloc::vec![]),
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
    fn unrelated_nonjittable_funcs_do_not_block_jit() {
        // A program whose entry only calls jittable funcs should JIT even if an
        // unrelated function (e.g. string-based stdlib) is present.
        use crate::ir::{Func, Program};
        let entry = Func { name: "main".into(), nparams: 0, nlocals: 1,
            code: vec![Instr::PushInt(7), Instr::Print, Instr::Halt] };
        let stringy = Func { name: "greet".into(), nparams: 1, nlocals: 1,
            code: vec![Instr::StrLit("hi".into()), Instr::Return] };
        let prog = Program { funcs: vec![entry, stringy] };
        assert!(is_jittable_program(&prog), "reachable-only: stringy func is unreachable");
        assert!(compile_program(&prog).is_ok());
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
    // wide service shape: extern fn(ctx, dom, a, b, c) -> i64 (vector services)
    let mut wsig = Signature::new(isa.default_call_conv());
    for _ in 0..5 { wsig.params.push(AbiParam::new(types::I64)); }
    wsig.returns.push(AbiParam::new(types::I64));
    let wide_sig = fb.import_signature(wsig);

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
            Instr::VecNew => {
                let cap = st.pop().ok_or("underflow")?;
                let f = load_svc(&mut fb, vsvc, 48);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0);
                let c = fb.ins().call_indirect(wide_sig, f, &[ctx, dom, cap, z, z]);
                let r = fb.inst_results(c)[0]; st.push(r); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::VecPush => {
                let v = st.pop().ok_or("underflow")?; let h = st.pop().ok_or("underflow")?;
                let f = load_svc(&mut fb, vsvc, 56);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0);
                let c = fb.ins().call_indirect(wide_sig, f, &[ctx, dom, h, v, z]);
                let r = fb.inst_results(c)[0]; st.push(r); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::VecLen => {
                let h = st.pop().ok_or("underflow")?;
                let f = load_svc(&mut fb, vsvc, 64);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0);
                let c = fb.ins().call_indirect(wide_sig, f, &[ctx, dom, h, z, z]);
                let r = fb.inst_results(c)[0]; st.push(r); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::VecGet => {
                let idx = st.pop().ok_or("underflow")?; let h = st.pop().ok_or("underflow")?;
                let f = load_svc(&mut fb, vsvc, 72);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0);
                let c = fb.ins().call_indirect(wide_sig, f, &[ctx, dom, h, idx, z]);
                let r = fb.inst_results(c)[0]; st.push(r); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::VecSet => {
                let val = st.pop().ok_or("underflow")?; let idx = st.pop().ok_or("underflow")?; let h = st.pop().ok_or("underflow")?;
                let f = load_svc(&mut fb, vsvc, 80);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                fb.ins().call_indirect(wide_sig, f, &[ctx, dom, h, idx, val]);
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
                Instr::PushInt(_) | Instr::PushBool(_) | Instr::Alloc(_, _) | Instr::HeapCount => (h[i] + 1, alloc::vec![i + 1]),
                Instr::Neg => (h[i], alloc::vec![i + 1]),
                Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod
                | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge
                | Instr::And | Instr::Or => (h[i] - 1, alloc::vec![i + 1]),
                Instr::Not => (h[i], alloc::vec![i + 1]),
                Instr::Send(_) | Instr::Print | Instr::Pop => (h[i] - 1, alloc::vec![i + 1]),
                Instr::Stash(_) => (h[i], alloc::vec![i + 1]),
                Instr::Load(_) => (h[i] + 1, alloc::vec![i + 1]),
                Instr::LoadIdx(_, _) => (h[i], alloc::vec![i + 1]),
                Instr::StoreIdx(_, _) => (h[i] - 2, alloc::vec![i + 1]),
                Instr::VecNew => (h[i], alloc::vec![i + 1]),        // pop cap, push handle
                Instr::VecPush => (h[i] - 1, alloc::vec![i + 1]),   // pop handle+val, push handle
                Instr::VecLen => (h[i], alloc::vec![i + 1]),        // pop handle, push len
                Instr::VecGet => (h[i] - 1, alloc::vec![i + 1]),    // pop handle+idx, push val
                Instr::VecSet => (h[i] - 3, alloc::vec![i + 1]),    // pop handle+idx+val
                Instr::StrLit(_) => (h[i] + 1, alloc::vec![i + 1]),
                Instr::StrLen | Instr::StrCharCount => (h[i], alloc::vec![i + 1]),
                Instr::StrConcat | Instr::StrCmp | Instr::StrEq => (h[i] - 1, alloc::vec![i + 1]),
                Instr::Collect => (h[i], alloc::vec![i + 1]),
                Instr::Jmp(t) => (h[i], alloc::vec![*t as usize]),
                Instr::Jz(t) => (h[i] - 1, alloc::vec![i + 1, *t as usize]),
                Instr::Call(_, argc) => (h[i] - *argc as i32 + 1, alloc::vec![i + 1]),
                Instr::Return => (h[i] - 1, alloc::vec![]),
                Instr::Halt => (h[i], alloc::vec![]),
                _ => return Err("non-service-jittable".into()),
            };
            for s in succs { if s < n { if h[s] < 0 { h[s] = out_h; changed = true; } else if h[s] != out_h { return Err(alloc::format!("stack height mismatch at {}", s)); } } }
        }
    }
    Ok(h)
}

// ==================== whole-program JIT (Call/Return) ====================
// Each function compiles to: extern "C" fn(ctx, svc, dom, a0, a1, a2) -> i64
// (up to 3 params in registers — enough for the mini frontends). Functions are laid
// out contiguously; inter-function `Call` relocations are patched to their starts.
// Frame locals live in a per-call machine-stack array (cranelift stack slot).
// int63 tagging for the whole-program JIT:
//   int: (v<<1)|1 ; ref: (tag<<48)|(handle<<1)  [low bit distinguishes]
const TAG_STR: i64 = 1;
const TAG_BOOL: i64 = 2;
const TAG_VEC: i64 = 3;
// byte offsets into nodule::Services (usize fn pointers)
const OFF_STR_LEN: i64 = 88;
const OFF_STR_CHAR_COUNT: i64 = 96;
const OFF_STR_FROM_LIT: i64 = 136;
const OFF_PRINT_VAL: i64 = 144;
const OFF_STR_CONCAT2: i64 = 152;
const OFF_STR_CMP2: i64 = 160;

struct CompiledFn2 { bytes: Vec<u8>, /// (field_off, target_func_idx)
    call_fixups: Vec<(usize, u16)> }

/// Can this multi-function program be JIT-compiled whole? (service-jittable bodies,
/// ≤3 params per function, no strings.)
fn jit_ok(i: &Instr) -> bool {
    matches!(i,
        Instr::PushInt(_) | Instr::PushBool(_) | Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod
        | Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge | Instr::Neg
        | Instr::And | Instr::Or | Instr::Not
        | Instr::Jmp(_) | Instr::Jz(_) | Instr::Halt | Instr::Return | Instr::Call(_, _)
        | Instr::Alloc(_, _) | Instr::Collect | Instr::HeapCount | Instr::Send(_) | Instr::Print
        | Instr::Stash(_) | Instr::Load(_) | Instr::LoadIdx(_, _) | Instr::StoreIdx(_, _) | Instr::Pop
        | Instr::VecNew | Instr::VecPush | Instr::VecLen | Instr::VecGet | Instr::VecSet
        | Instr::StrLit(_) | Instr::StrLen | Instr::StrCharCount | Instr::StrConcat
        | Instr::StrCmp | Instr::StrEq)
}

/// Functions reachable from the entry (function 0) via direct `Call`s. A program is
/// "whole-jittable" iff every *reachable* function is jittable — unrelated functions
/// (e.g. a string-based stdlib) don't force the whole program to fall back.
fn reachable_funcs(p: &crate::ir::Program) -> Vec<bool> {
    let n = p.funcs.len();
    let mut seen = alloc::vec![false; n];
    let mut stack = alloc::vec![0usize];
    seen[0] = true;
    while let Some(fi) = stack.pop() {
        for ins in &p.funcs[fi].code {
            if let Instr::Call(t, _) = ins {
                let t = *t as usize;
                if t < n && !seen[t] { seen[t] = true; stack.push(t); }
            }
        }
    }
    seen
}

pub fn is_jittable_program(p: &crate::ir::Program) -> bool {
    if p.funcs.is_empty() { return false; }
    let reach = reachable_funcs(p);
    p.funcs.iter().enumerate().all(|(fi, f)| !reach[fi] || (f.nparams <= 3 && f.code.iter().all(jit_ok)))
}

/// Compile a whole program to native code; entry is function 0. Returns (bytes, entry_offset=0).
pub fn compile_program(p: &crate::ir::Program) -> Result<Vec<u8>, String> {
    let _guard = JitGuard::acquire();
    if !is_jittable_program(p) { return Err("program not whole-jittable".into()); }
    let isa = make_isa()?;
    let reach = reachable_funcs(p);
    // Compile only reachable functions, in original order, tracked by original index.
    let mut order: Vec<usize> = Vec::new();
    let mut compiled: Vec<CompiledFn2> = Vec::new();
    for (fi, f) in p.funcs.iter().enumerate() {
        if !reach[fi] { continue; }
        order.push(fi);
        compiled.push(compile_one_fn(&*isa, f, &p.funcs, fi as u16)?);
    }
    // remap original func index -> compact index
    let mut remap: Vec<u16> = alloc::vec![u16::MAX; p.funcs.len()];
    for (ci, &orig) in order.iter().enumerate() { remap[orig] = ci as u16; }
    // layout
    let mut starts: Vec<usize> = Vec::new();
    let mut off = 0usize;
    for cf in &compiled { starts.push(off); off += cf.bytes.len(); }
    let mut body: Vec<u8> = Vec::with_capacity(off);
    for cf in &compiled { body.extend_from_slice(&cf.bytes); }
    // patch inter-function call relocs (targets are original indices -> remap)
    for (ci, cf) in compiled.iter().enumerate() {
        for &(field_off, target) in &cf.call_fixups {
            let field_pos = starts[ci] + field_off;
            let tcompact = remap[target as usize] as usize;
            let rel = starts[tcompact] as i64 - (field_pos as i64 + 4);
            body[field_pos..field_pos + 4].copy_from_slice(&(rel as i32).to_le_bytes());
        }
    }
    Ok(body)
}

fn compile_one_fn(isa: &dyn TargetIsa, f: &crate::ir::Func, all: &[crate::ir::Func], fi: u16) -> Result<CompiledFn2, String> {
    let program = &f.code;
    let mut sig = Signature::new(isa.default_call_conv());
    for _ in 0..6 { sig.params.push(AbiParam::new(types::I64)); } // ctx,svc,dom,a0,a1,a2
    sig.returns.push(AbiParam::new(types::I64));
    let mut func = Function::with_name_signature(UserFuncName::user(0, 0), sig);
    let mut ctx2 = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut func, &mut ctx2);

    // import every function so we can `call` them (patched later)
    let mut funcrefs: Vec<ir::FuncRef> = Vec::new();
    for (j, _g) in all.iter().enumerate() {
        let mut csig = Signature::new(isa.default_call_conv());
        for _ in 0..6 { csig.params.push(AbiParam::new(types::I64)); }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: j as u32 });
        let fr = fb.import_function(ir::ExtFuncData { name: ir::ExternalName::user(nref), signature: sr, colocated: true });
        funcrefs.push(fr);
    }

    let n = program.len();
    let mut nslots: usize = f.nlocals as usize + 1;
    let locals_slot = fb.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData {
        kind: cranelift_codegen::ir::StackSlotKind::ExplicitSlot, size: (nslots * 8) as u32, align_shift: 3,
    });
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    let mut blocks: Vec<ir::Block> = Vec::with_capacity(n);
    for _ in 0..n { blocks.push(fb.create_block()); }

    let vctx = Variable::from_u32(0); let vsvc = Variable::from_u32(1); let vdom = Variable::from_u32(2);
    fb.declare_var(vctx, types::I64); fb.declare_var(vsvc, types::I64); fb.declare_var(vdom, types::I64);
    let mut csig = Signature::new(isa.default_call_conv());
    for _ in 0..3 { csig.params.push(AbiParam::new(types::I64)); }
    csig.returns.push(AbiParam::new(types::I64));
    let call_sig = fb.import_signature(csig);
    // wide service shape: extern fn(ctx, dom, a, b, c) -> i64
    let mut wsig = Signature::new(isa.default_call_conv());
    for _ in 0..5 { wsig.params.push(AbiParam::new(types::I64)); }
    wsig.returns.push(AbiParam::new(types::I64));
    let wide_sig = fb.import_signature(wsig);
    // 4-arg shape: fn(ctx, dom, a, b) -> i64  (print/pair/literal services)
    let mut qsig = Signature::new(isa.default_call_conv());
    for _ in 0..4 { qsig.params.push(AbiParam::new(types::I64)); }
    qsig.returns.push(AbiParam::new(types::I64));
    let quad_sig = fb.import_signature(qsig);

    let heights = stack_heights_services(program)?;
    fb.switch_to_block(entry); fb.seal_block(entry);
    let params = fb.block_params(entry).to_vec();
    fb.def_var(vctx, params[0]); fb.def_var(vsvc, params[1]); fb.def_var(vdom, params[2]);
    let local_base = |fb: &mut FunctionBuilder| fb.ins().stack_addr(types::I64, locals_slot, 0);
    for k in 0..f.nparams as usize {
        let a = params[3 + k];
        let base = local_base(&mut fb);
        fb.ins().store(ir::MemFlags::trusted(), a, base, (k as i32) * 8);
    }
    let mut block_params: Vec<Vec<ir::Value>> = Vec::with_capacity(n);
    for i in 0..n {
        let h = heights[i].max(0) as usize;
        let mut ps = Vec::with_capacity(h);
        for _ in 0..h { ps.push(fb.append_block_param(blocks[i], types::I64)); }
        block_params.push(ps);
    }
    fb.ins().jump(blocks[0], &[]);

    let load_svc = |fb: &mut FunctionBuilder, vsvc: Variable, off: i64| -> ir::Value {
        let svc = fb.use_var(vsvc); fb.ins().load(types::I64, ir::MemFlags::trusted(), svc, off as i32)
    };

    // ---- int63 tagging helpers ----
    // int:  (v << 1) | 1                       [low bit 1]
    // ref:  (tag << 48) | (handle << 1)        [low bit 0]
    let ref_is = |fb: &mut FunctionBuilder, v: ir::Value| -> ir::Value {
        let one = fb.ins().iconst(types::I64, 1);
        let low = fb.ins().band(v, one);
        let z = fb.ins().iconst(types::I64, 0);
        fb.ins().icmp(ir::condcodes::IntCC::Equal, low, z)
    };
    let ref_tag = |fb: &mut FunctionBuilder, v: ir::Value| -> ir::Value {
        fb.ins().ushr_imm(v, 48)
    };
    let ref_handle = |fb: &mut FunctionBuilder, v: ir::Value| -> ir::Value {
        let sh = fb.ins().ushr_imm(v, 1);
        let mask = fb.ins().iconst(types::I64, 0x0000_7FFF_FFFF_FFFF);
        fb.ins().band(sh, mask)
    };
    let tag_ref = |fb: &mut FunctionBuilder, tag: i64, handle: ir::Value| -> ir::Value {
        let hshift = fb.ins().ishl_imm(handle, 1);
        let t = fb.ins().iconst(types::I64, tag << 48);
        fb.ins().bor(t, hshift)
    };
    let tag_int = |fb: &mut FunctionBuilder, v: ir::Value| -> ir::Value {
        let v64 = if fb.func.dfg.value_type(v) == types::I8 { fb.ins().uextend(types::I64, v) } else { v };
        let sh = fb.ins().ishl_imm(v64, 1);
        let one = fb.ins().iconst(types::I64, 1);
        fb.ins().bor(sh, one)
    };
    let untag_int = |fb: &mut FunctionBuilder, v: ir::Value| -> ir::Value {
        fb.ins().sshr_imm(v, 1)
    };
    // truthiness of a tagged value: int -> untagged != 0 ; ref -> handle(low bits) != 0
    let truthy = |fb: &mut FunctionBuilder, v: ir::Value| -> ir::Value {
        let isr = { let one = fb.ins().iconst(types::I64, 1); let low = fb.ins().band(v, one); let z = fb.ins().iconst(types::I64, 0); let c = fb.ins().icmp(ir::condcodes::IntCC::Equal, low, z); let cu = fb.ins().uextend(types::I64, c); fb.ins().ineg(cu) };
        let iv = fb.ins().sshr_imm(v, 1);
        let iz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, iv, 0);
        let iz64 = fb.ins().uextend(types::I64, iz);
        let mask = fb.ins().iconst(types::I64, 0x0000_7FFF_FFFF_FFFF);
        let href = fb.ins().band(v, mask);
        let hz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, href, 0);
        let hz64 = fb.ins().uextend(types::I64, hz);
        let rv = fb.ins().bitselect(isr, hz64, iz64);
        // rv is 0 or 1 (i64): truthiness is already boolean; return it directly.
        rv
    };

    let mut i = 0usize;
    while i < n {
        fb.switch_to_block(blocks[i]);
        let mut st: Vec<ir::Value> = block_params[i].clone();
        match &program[i] {
            Instr::PushInt(v) => { let raw = fb.ins().iconst(types::I64, *v); let x = tag_int(&mut fb, raw); st.push(x); fb.ins().jump(blocks[i + 1], &st); }
            Instr::PushBool(b) => { let raw = fb.ins().iconst(types::I64, if *b { 1 } else { 0 }); let x = tag_ref(&mut fb, TAG_BOOL, raw); st.push(x); fb.ins().jump(blocks[i + 1], &st); }
            Instr::StrLit(sv) => {
                // materialize bytes on stack, then svc_str_from_lit(ctx,dom,ptr,len)
                let nbytes = sv.len();
                let slot = fb.create_sized_stack_slot(cranelift_codegen::ir::StackSlotData {
                    kind: cranelift_codegen::ir::StackSlotKind::ExplicitSlot, size: nbytes.max(1) as u32, align_shift: 0,
                });
                let b = sv.as_bytes(); let mut off = 0usize;
                while off < nbytes {
                    let mut word = 0u64;
                    for k in 0..8usize { if off + k < nbytes { word |= (b[off + k] as u64) << (8 * k); } }
                    let wv = fb.ins().iconst(types::I64, word as i64);
                    let addr = fb.ins().stack_addr(types::I64, slot, off as i32);
                    fb.ins().store(ir::MemFlags::trusted(), wv, addr, 0);
                    off += 8;
                }
                let ptr = fb.ins().stack_addr(types::I64, slot, 0);
                let len = fb.ins().iconst(types::I64, nbytes as i64);
                let f2 = load_svc(&mut fb, vsvc, OFF_STR_FROM_LIT);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                let c = fb.ins().call_indirect(quad_sig, f2, &[ctx, dom, ptr, len]);
                let h = fb.inst_results(c)[0];
                let t = tag_ref(&mut fb, TAG_STR, h);
                st.push(t); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Add | Instr::Sub | Instr::Mul | Instr::Div | Instr::Mod => {
                let b = st.pop().ok_or("underflow")?; let a = st.pop().ok_or("underflow")?;
                let sblk = fb.create_block(); let nblk = fb.create_block(); let mblk = fb.create_block();
                fb.append_block_param(mblk, types::I64);
                let isr = ref_is(&mut fb, a);
                fb.ins().brif(isr, sblk, &[], nblk, &[]);
                fb.switch_to_block(sblk);
                let f2 = load_svc(&mut fb, vsvc, OFF_STR_CONCAT2);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                let ah = ref_handle(&mut fb, a); let bh = ref_handle(&mut fb, b);
                let cc0 = fb.ins().call_indirect(quad_sig, f2, &[ctx, dom, ah, bh]);
                let hm = fb.inst_results(cc0)[0];
                let st_expr = tag_ref(&mut fb, TAG_STR, hm);
                fb.ins().jump(mblk, &[st_expr]);
                fb.switch_to_block(nblk);
                let ai = untag_int(&mut fb, a); let bi = untag_int(&mut fb, b);
                // Division/modulo: guard divisor==0 -> result 0 (JIT cannot trap; the
                // interpreter returns a div0 runtime error for the same program).
                let is_div = matches!(&program[i], Instr::Div | Instr::Mod);
                let nv0 = if is_div {
                    let dz = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, bi, 0);
                    let zblk = fb.create_block(); let dblk = fb.create_block(); let dmb = fb.create_block();
                    fb.append_block_param(dmb, types::I64);
                    fb.ins().brif(dz, zblk, &[], dblk, &[]);
                    fb.switch_to_block(zblk); let z = fb.ins().iconst(types::I64, 0); fb.ins().jump(dmb, &[z]);
                    fb.switch_to_block(dblk);
                    let dv = match &program[i] { Instr::Div => fb.ins().sdiv(ai, bi), _ => fb.ins().srem(ai, bi) };
                    fb.ins().jump(dmb, &[dv]);
                    fb.switch_to_block(dmb);
                    fb.block_params(dmb)[0]
                } else {
                    match &program[i] { Instr::Add => fb.ins().iadd(ai, bi), Instr::Sub => fb.ins().isub(ai, bi), _ => fb.ins().imul(ai, bi) }
                };
                let nv = tag_int(&mut fb, nv0);
                fb.ins().jump(mblk, &[nv]);
                fb.switch_to_block(mblk);
                let res = fb.block_params(mblk)[0];
                st.push(res); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Neg => { let a = st.pop().ok_or("underflow")?; let ai = untag_int(&mut fb, a); let v0 = fb.ins().ineg(ai); let v = tag_int(&mut fb, v0); st.push(v); fb.ins().jump(blocks[i + 1], &st); }
            Instr::And | Instr::Or => {
                let b = st.pop().ok_or("underflow")?; let a = st.pop().ok_or("underflow")?;
                let az = truthy(&mut fb, a); let bz = truthy(&mut fb, b);
                let cc = match &program[i] { Instr::And => fb.ins().band(az, bz), _ => fb.ins().bor(az, bz) };
                let v = tag_ref(&mut fb, TAG_BOOL, cc);
                st.push(v); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Not => {
                let a = st.pop().ok_or("underflow")?;
                let t = truthy(&mut fb, a);
                let one = fb.ins().iconst(types::I64, 1);
                let nv = fb.ins().bxor(t, one);
                let v = tag_ref(&mut fb, TAG_BOOL, nv);
                st.push(v); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Eq | Instr::Ne | Instr::Lt | Instr::Gt | Instr::Le | Instr::Ge => {
                use ir::condcodes::IntCC;
                let b = st.pop().ok_or("underflow")?; let a = st.pop().ok_or("underflow")?;
                let cc = match &program[i] { Instr::Eq => IntCC::Equal, Instr::Ne => IntCC::NotEqual, Instr::Lt => IntCC::SignedLessThan, Instr::Gt => IntCC::SignedGreaterThan, Instr::Le => IntCC::SignedLessThanOrEqual, _ => IntCC::SignedGreaterThanOrEqual };
                let sblk = fb.create_block(); let nblk = fb.create_block(); let mblk = fb.create_block();
                fb.append_block_param(mblk, types::I64);
                let isr = ref_is(&mut fb, a);
                fb.ins().brif(isr, sblk, &[], nblk, &[]);
                fb.switch_to_block(sblk);
                let f2 = load_svc(&mut fb, vsvc, OFF_STR_CMP2);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                let ah = ref_handle(&mut fb, a); let bh = ref_handle(&mut fb, b);
                let cc0 = fb.ins().call_indirect(quad_sig, f2, &[ctx, dom, ah, bh]);
                let ord = fb.inst_results(cc0)[0];
                let zz = fb.ins().iconst(types::I64, 0);
                let cs = fb.ins().icmp(cc, ord, zz);
                let cs64 = fb.ins().uextend(types::I64, cs);
                let sv = tag_ref(&mut fb, TAG_BOOL, cs64);
                fb.ins().jump(mblk, &[sv]);
                fb.switch_to_block(nblk);
                let ai = untag_int(&mut fb, a); let bi = untag_int(&mut fb, b);
                let cn = fb.ins().icmp(cc, ai, bi);
                let cn64 = fb.ins().uextend(types::I64, cn);
                let nv = tag_ref(&mut fb, TAG_BOOL, cn64);
                fb.ins().jump(mblk, &[nv]);
                fb.switch_to_block(mblk);
                let res = fb.block_params(mblk)[0];
                st.push(res); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::StrLen | Instr::StrCharCount => {
                let h = st.pop().ok_or("underflow")?;
                let f2 = load_svc(&mut fb, vsvc, if matches!(&program[i], Instr::StrLen) { OFF_STR_LEN } else { OFF_STR_CHAR_COUNT });
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                let hp = ref_handle(&mut fb, h); let z = fb.ins().iconst(types::I64, 0);
                let c = fb.ins().call_indirect(wide_sig, f2, &[ctx, dom, hp, z, z]);
                let r0 = fb.inst_results(c)[0]; let r = tag_int(&mut fb, r0); st.push(r); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::StrConcat => {
                let b = st.pop().ok_or("underflow")?; let a = st.pop().ok_or("underflow")?;
                let f2 = load_svc(&mut fb, vsvc, OFF_STR_CONCAT2);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                let ah = ref_handle(&mut fb, a); let bh = ref_handle(&mut fb, b);
                let c = fb.ins().call_indirect(quad_sig, f2, &[ctx, dom, ah, bh]);
                let h = fb.inst_results(c)[0]; let t = tag_ref(&mut fb, TAG_STR, h);
                st.push(t); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::StrCmp => {
                let b = st.pop().ok_or("underflow")?; let a = st.pop().ok_or("underflow")?;
                let f2 = load_svc(&mut fb, vsvc, OFF_STR_CMP2);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                let ah = ref_handle(&mut fb, a); let bh = ref_handle(&mut fb, b);
                let c = fb.ins().call_indirect(quad_sig, f2, &[ctx, dom, ah, bh]);
                let r0 = fb.inst_results(c)[0]; let r = tag_int(&mut fb, r0); st.push(r); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::StrEq => {
                let b = st.pop().ok_or("underflow")?; let a = st.pop().ok_or("underflow")?;
                let f2 = load_svc(&mut fb, vsvc, OFF_STR_CMP2);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                let ah = ref_handle(&mut fb, a); let bh = ref_handle(&mut fb, b);
                let c = fb.ins().call_indirect(quad_sig, f2, &[ctx, dom, ah, bh]);
                let ord = fb.inst_results(c)[0];
                let eq = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, ord, 0);
                let eq64 = fb.ins().uextend(types::I64, eq);
                let v = tag_ref(&mut fb, TAG_BOOL, eq64); st.push(v); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Pop => { let _ = st.pop(); fb.ins().jump(blocks[i + 1], &st); }
            Instr::Stash(slot) => { let v = *st.last().ok_or("underflow")?; let base = local_base(&mut fb); fb.ins().store(ir::MemFlags::trusted(), v, base, (*slot as i32) * 8); fb.ins().jump(blocks[i + 1], &st); }
            Instr::Load(slot) => { let base = local_base(&mut fb); let v = fb.ins().load(types::I64, ir::MemFlags::trusted(), base, (*slot as i32) * 8); st.push(v); fb.ins().jump(blocks[i + 1], &st); }
            Instr::LoadIdx(slot, len) => {
                let idx = st.pop().ok_or("underflow")?;
                let idx = untag_int(&mut fb, idx);
                // bounds: 0 <= idx < len ; if OOB push tagged 0 (deterministic, no garbage)
                let lz = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, idx, 0);
                let ge = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, idx, *len as i64);
                let oob = fb.ins().bor(lz, ge);
                let t = fb.create_block(); let ok = fb.create_block(); let m = fb.create_block();
                fb.append_block_param(m, types::I64);
                fb.ins().brif(oob, t, &[], ok, &[]);
                fb.switch_to_block(t);
                let zero = fb.ins().iconst(types::I64, 1); // tagged int 0 = (0<<1)|1
                fb.ins().jump(m, &[zero]);
                fb.switch_to_block(ok);
                let base = local_base(&mut fb);
                let off = fb.ins().imul_imm(idx, 8);
                let addr = fb.ins().iadd(base, off);
                let v = fb.ins().load(types::I64, ir::MemFlags::trusted(), addr, (*slot as i32) * 8);
                fb.ins().jump(m, &[v]);
                fb.switch_to_block(m);
                st.push(fb.block_params(m)[0]); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::StoreIdx(slot, len) => {
                let v = st.pop().ok_or("underflow")?;
                let idx = st.pop().ok_or("underflow")?;
                let idx = untag_int(&mut fb, idx);
                let lz = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, idx, 0);
                let ge = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, idx, *len as i64);
                let oob = fb.ins().bor(lz, ge);
                let skip = fb.create_block(); let ok = fb.create_block();
                fb.ins().brif(oob, skip, &[], ok, &[]);
                fb.switch_to_block(ok);
                let base = local_base(&mut fb);
                let off = fb.ins().imul_imm(idx, 8);
                let addr = fb.ins().iadd(base, off);
                fb.ins().store(ir::MemFlags::trusted(), v, addr, (*slot as i32) * 8);
                fb.ins().jump(skip, &[]);
                fb.switch_to_block(skip);
                fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Alloc(tag, _) => {
                let f2 = load_svc(&mut fb, vsvc, 8); let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                let tagv = fb.ins().iconst(types::I64, *tag as i64);
                let h = fb.ins().call_indirect(call_sig, f2, &[ctx, dom, tagv]); let r = fb.inst_results(h)[0];
                st.push(r); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Collect => { let f2 = load_svc(&mut fb, vsvc, 16); let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0); fb.ins().call_indirect(call_sig, f2, &[ctx, dom, z]); fb.ins().jump(blocks[i + 1], &st); }
            Instr::HeapCount => { let f2 = load_svc(&mut fb, vsvc, 32); let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0); let c = fb.ins().call_indirect(call_sig, f2, &[ctx, dom, z]); let r0 = fb.inst_results(c)[0]; let r = tag_int(&mut fb, r0); st.push(r); fb.ins().jump(blocks[i + 1], &st); }
            Instr::Send(to) => { let v = st.pop().ok_or("underflow")?; let f2 = load_svc(&mut fb, vsvc, 40); let ctx = fb.use_var(vctx); let tov = fb.ins().iconst(types::I64, *to as i64); fb.ins().call_indirect(call_sig, f2, &[ctx, tov, v]); fb.ins().jump(blocks[i + 1], &st); }
            Instr::Print => {
                let v = st.pop().ok_or("underflow")?;
                let isr = ref_is(&mut fb, v);
                let is_int8 = fb.ins().bxor_imm(isr, 1);   // i8: 1 if int, 0 if ref
                let is_int = fb.ins().uextend(types::I64, is_int8);
                let zero = fb.ins().iconst(types::I64, 0);
                let tg = ref_tag(&mut fb, v);
                let tag = fb.ins().bitselect(is_int, zero, tg);      // int->0, ref->its tag
                let hint = untag_int(&mut fb, v);
                let href = ref_handle(&mut fb, v);
                let payload = fb.ins().bitselect(is_int, hint, href); // int->value, ref->handle
                let f2 = load_svc(&mut fb, vsvc, OFF_PRINT_VAL);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom);
                fb.ins().call_indirect(quad_sig, f2, &[ctx, dom, payload, tag]);
                fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::VecNew => { let cap = st.pop().ok_or("underflow")?; let capr = untag_int(&mut fb, cap); let f2 = load_svc(&mut fb, vsvc, 48); let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0); let c = fb.ins().call_indirect(wide_sig, f2, &[ctx, dom, capr, z, z]); let r0 = fb.inst_results(c)[0]; let r = tag_ref(&mut fb, TAG_VEC, r0); st.push(r); fb.ins().jump(blocks[i + 1], &st); }
            Instr::VecPush => { let v = st.pop().ok_or("underflow")?; let h = st.pop().ok_or("underflow")?; let val = untag_int(&mut fb, v); let hh = ref_handle(&mut fb, h); let f2 = load_svc(&mut fb, vsvc, 56); let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0); let c = fb.ins().call_indirect(wide_sig, f2, &[ctx, dom, hh, val, z]); let r0 = fb.inst_results(c)[0]; let r = tag_ref(&mut fb, TAG_VEC, r0); st.push(r); fb.ins().jump(blocks[i + 1], &st); }
            Instr::VecLen => {
                let h = st.pop().ok_or("underflow")?;
                let isr = ref_is(&mut fb, h); let tg = ref_tag(&mut fb, h);
                let isstr = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, tg, TAG_STR);
                let cond = fb.ins().band(isr, isstr);
                let sblk = fb.create_block(); let vblk = fb.create_block(); let mblk = fb.create_block();
                fb.append_block_param(mblk, types::I64);
                fb.ins().brif(cond, sblk, &[], vblk, &[]);
                fb.switch_to_block(sblk);
                let fs = load_svc(&mut fb, vsvc, OFF_STR_CHAR_COUNT);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0);
                let hps = ref_handle(&mut fb, h);
                let cs = fb.ins().call_indirect(wide_sig, fs, &[ctx, dom, hps, z, z]);
                let rs0 = fb.inst_results(cs)[0]; let rs = tag_int(&mut fb, rs0); fb.ins().jump(mblk, &[rs]);
                fb.switch_to_block(vblk);
                let fv = load_svc(&mut fb, vsvc, 64);
                let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0);
                let hpv = ref_handle(&mut fb, h);
                let cv = fb.ins().call_indirect(wide_sig, fv, &[ctx, dom, hpv, z, z]);
                let rv0 = fb.inst_results(cv)[0]; let rv = tag_int(&mut fb, rv0); fb.ins().jump(mblk, &[rv]);
                fb.switch_to_block(mblk);
                let res = fb.block_params(mblk)[0];
                st.push(res); fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::VecGet => { let idx = st.pop().ok_or("underflow")?; let h = st.pop().ok_or("underflow")?; let ii = untag_int(&mut fb, idx); let hh = ref_handle(&mut fb, h); let f2 = load_svc(&mut fb, vsvc, 72); let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); let z = fb.ins().iconst(types::I64, 0); let c = fb.ins().call_indirect(wide_sig, f2, &[ctx, dom, hh, ii, z]); let r0 = fb.inst_results(c)[0]; let r = tag_int(&mut fb, r0); st.push(r); fb.ins().jump(blocks[i + 1], &st); }
            Instr::VecSet => { let val = st.pop().ok_or("underflow")?; let idx = st.pop().ok_or("underflow")?; let h = st.pop().ok_or("underflow")?; let vv = untag_int(&mut fb, val); let ii = untag_int(&mut fb, idx); let hh = ref_handle(&mut fb, h); let f2 = load_svc(&mut fb, vsvc, 80); let ctx = fb.use_var(vctx); let dom = fb.use_var(vdom); fb.ins().call_indirect(wide_sig, f2, &[ctx, dom, hh, ii, vv]); fb.ins().jump(blocks[i + 1], &st); }
            Instr::Call(tfi, argc) => {
                let mut args: Vec<ir::Value> = Vec::new();
                for _ in 0..*argc { args.push(st.pop().ok_or("underflow")?); }
                args.reverse();
                let ctx = fb.use_var(vctx); let svc = fb.use_var(vsvc); let dom = fb.use_var(vdom);
                let mut callargs = alloc::vec![ctx, svc, dom];
                for k in 0..3 { callargs.push(if k < args.len() { args[k] } else { fb.ins().iconst(types::I64, 0) }); }
                let c = fb.ins().call(funcrefs[*tfi as usize], &callargs);
                let r = fb.inst_results(c)[0]; st.push(r);
                fb.ins().jump(blocks[i + 1], &st);
            }
            Instr::Return => { let v = st.pop().unwrap_or_else(|| fb.ins().iconst(types::I64, 0)); fb.ins().return_(&[v]); }
            Instr::Jmp(t) => { fb.ins().jump(blocks[*t as usize], &st); }
            Instr::Jz(t) => {
                let c = st.pop().ok_or("underflow")?;
                let isr = ref_is(&mut fb, c);
                let is_int = fb.ins().bxor_imm(isr, 1);
                let ci = untag_int(&mut fb, c);
                let iszi = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, ci, 0);
                let falsey_int = fb.ins().band(is_int, iszi);
                // bool ref with handle 0 is also falsey
                let tg = ref_tag(&mut fb, c);
                let isb = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, tg, TAG_BOOL);
                let h = ref_handle(&mut fb, c);
                let hz = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, h, 0);
                let falsey_bool = fb.ins().band(isb, hz);
                let falsey = fb.ins().bor(falsey_int, falsey_bool);
                fb.ins().brif(falsey, blocks[*t as usize], &st, blocks[i + 1], &st);
            }
            Instr::Halt => { let v = st.pop().unwrap_or_else(|| fb.ins().iconst(types::I64, 0)); fb.ins().return_(&[v]); }
            _ => return Err("non-whole-jittable instr".into()),
        }
        i += 1;
    }
    fb.seal_all_blocks(); fb.finalize();

    let mut user_idx: alloc::collections::BTreeMap<u32, u16> = alloc::collections::BTreeMap::new();
    {
        let table = func.params.user_named_funcs();
        for (r, un) in table.iter() { user_idx.insert(r.as_u32(), un.index as u16); }
    }
    let mut ctx = Context::for_function(func);
    let mut cp = ControlPlane::default();
    let compiled = ctx.compile(isa, &mut cp).map_err(|e| alloc::format!("{:?}", e))?;
    let bytes = compiled.code_buffer().to_vec();
    let mut call_fixups = Vec::new();
    for r in compiled.buffer.relocs() {
        use cranelift_codegen::binemit::Reloc;
        use cranelift_codegen::FinalizedRelocTarget;
        if let FinalizedRelocTarget::ExternalName(ir::ExternalName::User(tref)) = &r.target {
            if matches!(r.kind, Reloc::X86CallPCRel4) {
                if let Some(&tgt) = user_idx.get(&tref.as_u32()) { call_fixups.push((r.offset as usize, tgt)); }
            }
        }
    }
    let _ = fi;
    Ok(CompiledFn2 { bytes, call_fixups })
}

