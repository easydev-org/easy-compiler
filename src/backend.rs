//! Flint backend (M2) — value semantics + `ref T` + auto-deref, on cranelift
//! (no_std via FunctionBuilder).
//!
//! Representation:
//!   * scalar (i64/bool) local  -> cranelift `Variable` (i64)
//!   * struct local             -> a stack slot; the "value" is its address
//!   * `ref T` value            -> an i64 holding a pointer
//! Field access `base.field`:
//!   * base is a struct local  -> addr = stack_addr(slot); load [addr+off]
//!   * base is a `ref`/pointer -> addr = pointer value;         load [addr+off]
//! The address is computed at the base's type; offsets come from `flint_ty::TyCtx`.

use crate::flint_ty::{Ty, TyCtx};
use crate::frontend::{BinOp, Block, Expr, Func, Program, Stmt};
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{
    self, types, AbiParam, Function, InstBuilder, Signature, StackSlotData, StackSlotKind,
    UserFuncName, Value,
};
use cranelift_codegen::isa::{self, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};

pub fn make_isa() -> Result<Arc<dyn TargetIsa>, String> {
    let mut b = settings::builder();
    b.set("is_pic", "false").map_err(|e| alloc::format!("{}", e))?;
    // opt level: default (none) for now
    let flags = settings::Flags::new(b);
    use core::str::FromStr;
    let triple = target_lexicon::Triple::from_str("x86_64-unknown-none")
        .map_err(|e| alloc::format!("{}", e))?;
    let isa_builder = isa::lookup(triple).map_err(|e| alloc::format!("{}", e))?;
    isa_builder.finish(flags).map_err(|e| alloc::format!("{}", e))
}

struct CompiledFn { bytes: Vec<u8>, fixups: Vec<(usize, usize, u8)> }

/// Build a TyCtx from the program's struct declarations.
fn build_tyctx(program: &Program) -> Result<TyCtx, String> {
    let mut c = TyCtx::new();
    for sd in &program.structs {
        let mut fields = Vec::new();
        for (f, t) in &sd.fields {
            fields.push((f.clone(), parse_ty(t)?));
        }
        c.declare(crate::flint_ty::StructDef { name: sd.name.clone(), fields });
    }
    Ok(c)
}

fn ty_to_text(t: &Ty) -> String { crate::flint_ty::ty_text(t) }

fn parse_ty(t: &str) -> Result<Ty, String> {
    return crate::flint_ty::parse_ty_text(t);
}

pub fn compile_with_entry(program: &Program, target: easy_elf::Target) -> Result<(Vec<u8>, u64), String> {
    compile_with_modules(program, None, target)
}

/// Compile a program together with imported modules. Each imported `module.func`
/// is emitted as a real function in the SAME image (direct typed call, zero
/// marshalling) — the family module system. Modules must be runtime-compatible
/// (same family ABI); that is the caller's contract (see docs/modules.md).
/// Global compile lock: the vendored cranelift timing uses a global RefCell that is
/// not safe under concurrent compiles (parallel tests). Serialize compiler runs.
static COMPILE_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub(crate) struct CompileGuard;
impl CompileGuard { pub(crate) fn acquire() -> Self { use core::sync::atomic::Ordering;
    while COMPILE_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { core::hint::spin_loop(); } CompileGuard } }
impl Drop for CompileGuard { fn drop(&mut self) { COMPILE_LOCK.store(false, core::sync::atomic::Ordering::Release); } }

pub fn compile_with_modules(program: &Program, modules: Option<&crate::module::ModuleSet>, target: easy_elf::Target) -> Result<(Vec<u8>, u64), String> {
    let _guard = CompileGuard::acquire();
    let isa = make_isa()?;
    let tyctx = build_tyctx(program)?;

    // Global, stable symbol order: all local funcs, then (deduped) imported module
    // funcs keyed by "module.func". ext_idx is the SAME for every function, which
    // is what makes cross-function fixups resolvable in one pass.
    let mut name_to_idx: BTreeMap<String, usize> = BTreeMap::new();
    let mut ext_index: BTreeMap<String, u32> = BTreeMap::new();
    let mut arity: BTreeMap<String, usize> = BTreeMap::new();
    let mut sigs: BTreeMap<String, (Vec<Ty>, Ty)> = BTreeMap::new();
    let mut idx = 0usize;
    let mut assign = |name: String, nparams: usize, sig: (Vec<Ty>, Ty),
                      name_to_idx: &mut BTreeMap<String, usize>,
                      ext_index: &mut BTreeMap<String, u32>,
                      arity: &mut BTreeMap<String, usize>,
                      sigs: &mut BTreeMap<String, (Vec<Ty>, Ty)>, idx: &mut usize| {
        name_to_idx.insert(name.clone(), *idx);
        ext_index.insert(name.clone(), *idx as u32);
        arity.insert(name.clone(), nparams);
        sigs.insert(name, sig);
        *idx += 1;
    };
    for f in &program.funcs {
        let mut ps = Vec::new();
        for (_, t) in &f.params { ps.push(parse_ty(t)?); }
        assign(f.name.clone(), f.params.len(), (ps, Ty::I64), &mut name_to_idx, &mut ext_index, &mut arity, &mut sigs, &mut idx);
    }
    // Imported module functions: compile the module source and emit the funcs.
    let mut mod_funcs: Vec<Func> = Vec::new();
    if let Some(ms) = modules {
        for m in ms.modules.values() {
            // names of this module's own functions (for qualifying internal calls)
            let own: alloc::collections::BTreeSet<String> = m.funcs.iter().map(|f| f.name.clone()).collect();
            for mf in &m.funcs {
                let key = alloc::format!("{}.{}", m.name, mf.name);
                if name_to_idx.contains_key(&key) { continue; }
                let ps: Vec<Ty> = mf.params.iter().map(|(_, t)| t.clone()).collect();
                assign(key.clone(), mf.params.len(), (ps, mf.ret.clone()), &mut name_to_idx, &mut ext_index, &mut arity, &mut sigs, &mut idx);
                // build a Func to compile the module body (params/ret as text)
                let params = mf.params.iter().map(|(n, t)| (n.clone(), ty_to_text(t))).collect();
                let ret_ty = ty_to_text(&mf.ret);
                let mut body = match &mf.body {
                    Some(b) => b.clone(),
                    None => return Err(alloc::format!(
                        "module `{}`: function `{}` has no native body (foreign/deployed module) — \
                         it must be reached through the marshalled boundary, not linked in-image",
                        m.name, mf.name)),
                };
                qualify_calls(&mut body, &m.name, &own);
                mod_funcs.push(Func { name: key.clone(), params, ret_ty, type_params: mf.params.iter().map(|_| String::new()).collect(), body, is_export: true });
            }
        }
    }
    // Synthetic callee: syscall. Appended stub; give it an index after everything.
    let syscall_idx = idx;
    let idx = idx + 1;
    name_to_idx.insert("syscall".to_string(), syscall_idx);
    ext_index.insert("syscall".to_string(), syscall_idx as u32);
    arity.insert("syscall".to_string(), 7);
    sigs.insert("syscall".to_string(), (alloc::vec![Ty::I64, Ty::I64, Ty::I64, Ty::I64, Ty::I64, Ty::I64, Ty::I64], Ty::I64));
    let ctx_idx = idx;
    name_to_idx.insert("ctx_switch".to_string(), ctx_idx);
    ext_index.insert("ctx_switch".to_string(), ctx_idx as u32);
    arity.insert("ctx_switch".to_string(), 2);
    sigs.insert("ctx_switch".to_string(), (alloc::vec![Ty::I64, Ty::I64], Ty::I64));
    let index = name_to_idx;

    // (re)build tyctx with module structs so layouts match.
    let mut tyctx = tyctx;
    if let Some(ms) = modules { ms.import_all(&mut tyctx)?; }

    let mut compiled = Vec::with_capacity(program.funcs.len() + mod_funcs.len());
    for f in &program.funcs { compiled.push(compile_one(&*isa, f, &index, &arity, &sigs, &tyctx, &ext_index)?); }
    for f in &mod_funcs { compiled.push(compile_one(&*isa, f, &index, &arity, &sigs, &tyctx, &ext_index)?); }


    let mut starts = Vec::with_capacity(compiled.len() + 1);
    let mut off = 0usize;
    for cf in &compiled { starts.push(off); off += cf.bytes.len(); }
    let mut body = Vec::with_capacity(off + 32);
    for cf in &compiled { body.extend_from_slice(&cf.bytes); }
    // Append the x86-64 syscall trampoline; record its offset as starts[syscall_idx].
    // SysV in: rdi=nr, rsi=a, rdx=b, rcx=c, r8=d, r9=e
    // syscall ABI: rax=nr, rdi=a, rsi=b, rdx=c, r10=d, r8=e
    starts.push(body.len());
    body.extend_from_slice(&[
        0x4d, 0x89, 0xc2,             // mov r10, r8       (a4)
        0x4d, 0x89, 0xcb,             // mov r11, r9       (save a5)
        0x4c, 0x8b, 0x4c, 0x24, 0x08, // mov r9, [rsp+8]   (a6)
        0x4d, 0x89, 0xd8,             // mov r8, r11       (a5)
        0x49, 0x89, 0xfb,             // mov r11, rdi      (nr)
        0x48, 0x89, 0xf7,             // mov rdi, rsi      (a1)
        0x48, 0x89, 0xd6,             // mov rsi, rdx      (a2)
        0x48, 0x89, 0xca,             // mov rdx, rcx      (a3)
        0x4c, 0x89, 0xd8,             // mov rax, r11      (nr)
        0x0f, 0x05,                   // syscall
        0xc3,                         // ret
    ]);
    // ctx_switch(&save_slot, next_sp): save callee-saved + rsp, switch stack, restore.
    starts.push(body.len());
    body.extend_from_slice(&[
        0x55, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, // push rbp,rbx,r12,r13,r14,r15
        0x48, 0x89, 0x27,             // mov [rdi], rsp
        0x48, 0x89, 0xf4,             // mov rsp, rsi
        0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5b, 0x5d, // pop r15,r14,r13,r12,rbx,rbp
        0xc3,                         // ret
    ]);
    for (fi, cf) in compiled.iter().enumerate() {
        let base = starts[fi];
        for &(field_off, target_idx, kind) in &cf.fixups {
            let field_pos = base + field_off;
            if kind == 1 {
                // Abs8: final runtime VA (ET_EXEC mapped at target.base(); body sits at
                // base + ELF header size 120 in the file mapping).
                let va = target.base() + 120 + starts[target_idx] as u64;
                body[field_pos..field_pos + 8].copy_from_slice(&va.to_le_bytes());
            } else {
                let rel = starts[target_idx] as i64 - (field_pos as i64 + 4);
                body[field_pos..field_pos + 4].copy_from_slice(&(rel as i32).to_le_bytes());
            }
        }
    }

    let entry_idx = index.get("main").copied().unwrap_or(0);
    let entry_off = starts[entry_idx] as u64;
    match target {
        easy_elf::Target::Easyos => Ok((body, entry_off)),
        easy_elf::Target::Linux => {
            let stub_len: i32 = 15;
            let mut stub = Vec::new();
            stub.push(0xe8);
            let call_target = stub_len as i64 + entry_off as i64;
            stub.extend_from_slice(&((call_target - 5) as i32).to_le_bytes());
            stub.extend_from_slice(&[0x48, 0x89, 0xc7]);
            stub.extend_from_slice(&[0xb8, 0x3c, 0x00, 0x00, 0x00]);
            stub.extend_from_slice(&[0x0f, 0x05]);
            let mut code = stub; code.extend_from_slice(&body); Ok((code, 0))
        }
    }
}

fn compile_one(
    isa: &dyn TargetIsa,
    f: &Func,
    index: &BTreeMap<String, usize>,
    arity: &BTreeMap<String, usize>,
    sigs: &BTreeMap<String, (Vec<Ty>, Ty)>,
    tyctx: &TyCtx,
    ext_index: &BTreeMap<String, u32>,
) -> Result<CompiledFn, String> {
    let mut sig = Signature::new(isa.default_call_conv());
    for _ in &f.params { sig.params.push(AbiParam::new(types::I64)); }
    sig.returns.push(AbiParam::new(types::I64));
    let mut func = Function::with_name_signature(UserFuncName::user(0, 0), sig);

    let mut funcrefs: BTreeMap<String, ir::FuncRef> = BTreeMap::new();
    for (name, idx) in index.iter() {
        let nparams = *arity.get(name).unwrap_or(&0);
        let mut csig = Signature::new(isa.default_call_conv());
        for _ in 0..nparams { csig.params.push(AbiParam::new(types::I64)); }
        csig.returns.push(AbiParam::new(types::I64));
        let sig_ref = func.import_signature(csig);
        let ext = *ext_index.get(name).unwrap_or(&(*idx as u32));
        let nref = func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: ext });
        let fr = func.import_function(ir::ExtFuncData {
            name: ir::ExternalName::user(nref), signature: sig_ref, colocated: true,
        });
        funcrefs.insert(name.clone(), fr);
    }

    let mut ctx2 = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut func, &mut ctx2);
    let entry = fb.create_block();
    fb.append_block_params_for_function_params(entry);
    fb.switch_to_block(entry);
    fb.seal_block(entry);

    let mut vars: BTreeMap<String, Variable> = BTreeMap::new();
    let mut locals: BTreeMap<String, Local> = BTreeMap::new();
    for (i, (pname, pty)) in f.params.iter().enumerate() {
        let ty = parse_ty(pty)?;
        // every param arrives as an i64 word: scalar value, or a raw pointer for ref/struct
        let var = Variable::from_u32(i as u32);
        fb.declare_var(var, types::I64);
        let val = fb.block_params(entry)[i];
        fb.def_var(var, val);
        match ty {
            Ty::Int { .. } | Ty::Bool | Ty::Ref(_) => {
                vars.insert(pname.clone(), var);
                locals.insert(pname.clone(), Local::Scalar(ty));
            }
            Ty::Struct(_) | Ty::Array(_, _) => {
                // struct/array passed by value arrives as a pointer into memory
                vars.insert(pname.clone(), var);
                locals.insert(pname.clone(), Local::PtrStruct(ty));
            }
        }
    }

    let prog_sigs = sigs.clone();
    {
        let mut bs = BuildState {
            vars: &mut vars, locals: &mut locals, next_var: f.params.len() as u32,
            funcrefs: &funcrefs, tyctx, sigs: &prog_sigs, ret: None, defers: Vec::new(), loops: Vec::new(),
        };
        bs.block(&mut fb, &f.body)?;
        if !fb.is_unreachable() {
            let zero = fb.ins().iconst(types::I64, 0);
            fb.ins().return_(&[zero]);
        }
    }
    fb.seal_all_blocks();
    fb.finalize();

    // Map each UserExternalNameRef (declaration order) to its external index, which
    // we set == the target function index. (The reloc carries the *ref*, whose
    // order is import order, NOT the external index — must translate explicitly.)
    let mut user_idx: BTreeMap<u32, usize> = BTreeMap::new();
    {
        let table = func.params.user_named_funcs();
        for (i, un) in table.iter() { user_idx.insert(i.as_u32(), un.index as usize); }
    }
    let mut ctx = Context::for_function(func);
    let mut cp = ControlPlane::default();
    let compiled = ctx.compile(isa, &mut cp).map_err(|e| alloc::format!("{:?}", e))?;
    let bytes = compiled.code_buffer().to_vec();
    let mut fixups = Vec::new();
    for r in compiled.buffer.relocs() {
        use cranelift_codegen::binemit::Reloc;
        use cranelift_codegen::FinalizedRelocTarget;
        if let FinalizedRelocTarget::ExternalName(ir::ExternalName::User(target_ref)) = &r.target {
            let kind = match r.kind {
                Reloc::X86CallPCRel4 => Some(0u8), // pc-relative 4-byte (call / lea)
                Reloc::Abs8 => Some(1u8),          // absolute 8-byte (movabs $sym)
                _ => None,
            };
            if let Some(k) = kind {
                if let Some(&idx) = user_idx.get(&target_ref.as_u32()) {
                    fixups.push((r.offset as usize, idx, k));
                }
            }
        }
    }
    Ok(CompiledFn { bytes, fixups })
}

/// What a local variable is.
#[derive(Clone)]
enum Local {
    /// scalar value in a Variable; Ty is I64/Bool/Ref
    Scalar(Ty),
    /// struct stored in a stack slot
    Slot(Ty, ir::StackSlot),
    /// struct passed in as a pointer (ref param bound to a struct)
    PtrStruct(Ty),
}


fn widen(fb: &mut FunctionBuilder, b: Value) -> Value {
    fb.ins().uextend(types::I64, b)
}

/// Cranelift type for an integer of `bits` width.
fn int_type(bits: u8) -> ir::Type {
    match bits { 8 => types::I8, 16 => types::I16, 32 => types::I32, _ => types::I64 }
}

/// The in-register value type for a Flint scalar: its own integer width, or I64
/// for bool/ref (both kept as full words). Narrow ints stay narrow in registers so
/// that loads/stores use exact widths; arithmetic must use `widen_to` first.
fn reg_type(t: &Ty) -> ir::Type {
    match t { Ty::Int { bits, .. } => int_type(*bits), _ => types::I64 }
}

/// Zero/sign-extend a value to i64 (for arithmetic, comparisons and call args).
fn widen_to_i64(fb: &mut FunctionBuilder, v: Value, signed: bool) -> Value {
    let cur = fb.func.dfg.value_type(v);
    if cur == types::I64 { return v; }
    if signed { fb.ins().sextend(types::I64, v) } else { fb.ins().uextend(types::I64, v) }
}

/// Narrow an i64 (or wider) value down to `bits` width for storing into a field.
fn narrow(fb: &mut FunctionBuilder, v: Value, bits: u8) -> Value {
    let t = int_type(bits);
    let cur = fb.func.dfg.value_type(v);
    if cur == t { return v; }
    fb.ins().ireduce(t, v)
}

/// Normalize an i64 value to a declared integer width, keeping it an i64 register:
/// truncate to `bits` then zero-extend (unsigned) or sign-extend (signed). This is
/// how assignment to a narrow variable wraps (e.g. store -1 into u8 -> 255).
fn normalize(fb: &mut FunctionBuilder, v: Value, bits: u8, signed: bool) -> Value {
    if bits >= 64 { return v; }
    let small = fb.ins().ireduce(int_type(bits), v);
    if signed { fb.ins().sextend(types::I64, small) } else { fb.ins().uextend(types::I64, small) }
}

struct BuildState<'a> {
    vars: &'a mut BTreeMap<String, Variable>,
    locals: &'a mut BTreeMap<String, Local>,
    next_var: u32,
    funcrefs: &'a BTreeMap<String, ir::FuncRef>,
    tyctx: &'a TyCtx,
    sigs: &'a BTreeMap<String, (Vec<Ty>, Ty)>,
    ret: Option<Value>,
    /// defer stack: one Vec per lexical block scope, LIFO within a scope.
    defers: Vec<Vec<Stmt>>,
    /// enclosing loops for `break`/`continue`: (continue_bt, break_bt, defers_floor).
    loops: Vec<(ir::Block, ir::Block, usize)>,
}

impl<'a> BuildState<'a> {
    fn new_var(&mut self, fb: &mut FunctionBuilder, name: &str, ty: Ty) -> Variable {
        let v = Variable::from_u32(self.next_var);
        self.next_var += 1;
        fb.declare_var(v, types::I64);
        self.vars.insert(name.into(), v);
        self.locals.insert(name.into(), Local::Scalar(ty));
        v
    }

    fn block(&mut self, fb: &mut FunctionBuilder, b: &Block) -> Result<(), String> {
        self.block_exits(fb, b, true)
    }

    /// True if the block the builder is currently positioned at is already
    /// terminated (has a terminator). Unlike is_unreachable() this is true even
    /// for the entry block and for a `break`/`continue`-terminated block.
    fn cur_filled(fb: &FunctionBuilder) -> bool {
        // A block has "ended" (no more instructions may be appended) if it is
        // already terminated (return/jump/brif/trap, e.g. break/continue), or if it
        // is a sealed, predecessor-less dead block (created after a `return`).
        let terminated = match fb.current_block() {
            Some(b) => fb.func.layout.last_inst(b).map(|i| {
                fb.func.dfg.insts[i].opcode().is_terminator()
            }).unwrap_or(false),
            None => false,
        };
        terminated || fb.is_unreachable()
    }

    /// Compile a block. `run_scoped_defers_on_exit` runs this scope's defers when
    /// the block falls through (`break`/`continue`/`return` compile their own
    /// exits and run defers themselves, so pass false for loop bodies).
    fn block_exits(&mut self, fb: &mut FunctionBuilder, b: &Block, run_scoped_defers_on_exit: bool) -> Result<(), String> {
        self.defers.push(Vec::new());
        for s in &b.stmts { self.stmt(fb, s)?; }
        let scoped = self.defers.pop().unwrap_or_default();
        // return / break / continue already ran (and terminated) this block's
        // defers; only run them on normal fall-through.
        if run_scoped_defers_on_exit && !Self::cur_filled(fb) {
            self.run_defers(fb, &scoped)?;
        }
        Ok(())
    }

    fn run_defers(&mut self, fb: &mut FunctionBuilder, defers: &[Stmt]) -> Result<(), String> {
        // LIFO
        for d in defers.iter().rev() {
            self.stmt(fb, d)?;
        }
        Ok(())
    }

    /// Run pending defers for scopes with index >= floor (innermost first), without
    /// popping. Used by break/continue: a loop body's inner scopes unwind, but the
    /// loop's own scope(s) (index < floor) stay live.
    fn run_defers_upto(&mut self, fb: &mut FunctionBuilder, floor: usize) -> Result<(), String> {
        let all: Vec<Vec<Stmt>> = self.defers.clone();
        let mut idx = all.len();
        while idx > floor {
            idx -= 1;
            for d in all[idx].iter().rev() { self.stmt(fb, d)?; }
        }
        Ok(())
    }

    /// Run ALL pending defers (all enclosing scopes, innermost first) for `return`.
    fn run_all_defers(&mut self, fb: &mut FunctionBuilder) -> Result<(), String> {
        // clone to avoid borrow issues while executing
        let all: Vec<Vec<Stmt>> = self.defers.clone();
        for scope in all.iter().rev() {
            for d in scope.iter().rev() { self.stmt(fb, d)?; }
        }
        Ok(())
    }

    fn stmt(&mut self, fb: &mut FunctionBuilder, s: &Stmt) -> Result<(), String> {
        match s {
            Stmt::Break => {
                if let Some((_, brk, floor)) = self.loops.last().copied() {
                    self.run_defers_upto(fb, floor)?;
                    fb.ins().jump(brk, &[]);
                } else { return Err("flint: break outside loop".into()); }
                return Ok(());
            }
            Stmt::Continue => {
                if let Some((cont, _, floor)) = self.loops.last().copied() {
                    self.run_defers_upto(fb, floor)?;
                    fb.ins().jump(cont, &[]);
                } else { return Err("flint: continue outside loop".into()); }
                return Ok(());
            }
            _ => {}
        }
        self.stmt_core(fb, s)
    }

    fn stmt_core(&mut self, fb: &mut FunctionBuilder, s: &Stmt) -> Result<(), String> {
        match s {
            Stmt::Break | Stmt::Continue => unreachable!("handled in stmt()"),
            Stmt::Let { name, ty: decl, init } => {
                let (v, inferred) = self.expr_ty(fb, init)?;
                // `let name: T = expr;` — an explicit type overrides inference.
                // This is how a raw address (i64 from syscall) becomes a
                // usable `ref [T; N]` base: `let p: ref [i64; N] = addr;`
                let ty = match decl { Some(t) => parse_ty(t)?, None => inferred };
                let v = match &ty { Ty::Int { bits, signed } => normalize(fb, v, *bits, *signed), _ => v };
                let var = self.new_var(fb, name, ty.clone());
                match &ty {
                    // a declared ref-to-aggregate arrives as a pointer word: keep the
                    // word, but treat it as a pointer-typed lvalue (PtrStruct / array).
                    Ty::Ref(inner) => match &**inner {
                        Ty::Struct(_) | Ty::Array(_, _) => {
                            self.locals.insert(name.clone(), Local::PtrStruct(ty.clone()));
                        }
                        _ => {}
                    },
                    _ => {}
                }
                fb.def_var(var, v);
            }
            Stmt::LetDecl { name, ty } => {
                let t = parse_ty(ty)?;
                match t {
                    Ty::Struct(_) | Ty::Array(_, _) => {
                        let size = self.tyctx.size_of(&t).max(8);
                        let align = self.tyctx.align_of(&t).max(1);
                        let slot = fb.create_sized_stack_slot(StackSlotData {
                            kind: StackSlotKind::ExplicitSlot, size: size as u32, align_shift: align.trailing_zeros() as u8,
                        });
                        // zero-initialize: leave as-is (stack), but write a zero to be safe
                        let addr = fb.ins().stack_addr(types::I64, slot, 0);
                        let z = fb.ins().iconst(types::I64, 0);
                        fb.ins().store(ir::MemFlags::new(), z, addr, 0);
                        self.locals.insert(name.clone(), Local::Slot(t, slot));
                    }
                    other => {
                        // scalar declared without init -> 0
                        let var = self.new_var(fb, name, other);
                        let z = fb.ins().iconst(types::I64, 0);
                        fb.def_var(var, z);
                    }
                }
            }
            Stmt::Assign { name, value } => {
                let v = self.expr(fb, value)?;
                let ty = match self.locals.get(name) { Some(Local::Scalar(t)) => Some(t.clone()), _ => None };
                let v = match &ty {
                    Some(Ty::Int { bits, signed }) => normalize(fb, v, *bits, *signed),
                    _ => v,
                };
                let var = *self.vars.get(name).ok_or_else(|| alloc::format!("undef var {}", name))?;
                fb.def_var(var, v);
            }
            Stmt::IndexAssign { base, idx, value } => {
                let (addr, ety) = self.index_addr(fb, base, idx)?;
                let v = self.expr(fb, value)?;
                let v = match ety.scalar_bytes() { Some(n) => narrow(fb, v, (n * 8) as u8), None => v };
                fb.ins().store(ir::MemFlags::new(), v, addr, 0);
            }
            Stmt::FieldAssign { base, field, value } => {
                let addr = self.addr_of_field(fb, base, field)?;
                // field width: look up the struct field type.
                let (_, bty) = self.lvalue_addr(fb, base)?;
                let sname = match bty { Ty::Struct(n) => n, Ty::Ref(i) => match *i { Ty::Struct(n) => n, _ => return Err("flint: bad".into()) }, _ => return Err("flint: field assign on non-struct".into()) };
                let fty = self.tyctx.field_type(&sname, field).map_err(|e| alloc::format!("{:?}", e))?;
                let v = self.expr(fb, value)?;
                let v = match fty.scalar_bytes() { Some(n) => narrow(fb, v, (n * 8) as u8), None => v };
                fb.ins().store(ir::MemFlags::new(), v, addr, 0);
            }
            Stmt::Return(e) => {
                let v = match e { Some(x) => self.expr(fb, x)?, None => fb.ins().iconst(types::I64, 0) };
                // guard return value against defers clobbering registers
                let rvar = Variable::from_u32(self.next_var);
                self.next_var += 1;
                fb.declare_var(rvar, types::I64);
                fb.def_var(rvar, v);
                self.run_all_defers(fb)?;
                let rv = fb.use_var(rvar);
                fb.ins().return_(&[rv]);
                self.ret = Some(rv);
                // fresh block for the implicit trailing return (filled by compile_one)
                let dead = fb.create_block();
                fb.switch_to_block(dead);
                fb.seal_block(dead);
            }
            Stmt::Switch { subject, arms } => {
                let v = self.expr(fb, subject)?;
                let join = fb.create_block();
                // one block per arm, plus a chain of test blocks.
                let mut armed: Vec<(Option<&crate::frontend::SwitchPat>, &Block, ir::Block)> = Vec::new();
                for arm in arms {
                    let b = fb.create_block();
                    armed.push((arm.pat.as_ref(), &arm.body, b));
                }
                let mut default_blk: Option<ir::Block> = None;
                let mut test = fb.create_block();
                fb.ins().jump(test, &[]);
                for (pat, _body, blk) in &armed {
                    fb.switch_to_block(test);
                    match pat {
                        Some(crate::frontend::SwitchPat::One(e)) => {
                            let k = self.expr(fb, e)?;
                            let c = fb.ins().icmp(ir::condcodes::IntCC::Equal, v, k);
                            let miss = fb.create_block();
                            fb.ins().brif(c, *blk, &[], miss, &[]);
                            fb.seal_block(test);
                            test = miss;
                        }
                        Some(crate::frontend::SwitchPat::Range { lo, hi, inclusive }) => {
                            let lo_v = self.expr(fb, lo)?;
                            let hi_v = self.expr(fb, hi)?;
                            let ge = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, v, lo_v);
                            let cc = if *inclusive { ir::condcodes::IntCC::SignedLessThanOrEqual } else { ir::condcodes::IntCC::SignedLessThan };
                            let le = fb.ins().icmp(cc, v, hi_v);
                            let hit = fb.ins().band(ge, le);
                            let miss = fb.create_block();
                            fb.ins().brif(hit, *blk, &[], miss, &[]);
                            fb.seal_block(test);
                            test = miss;
                        }
                        None => { default_blk = Some(*blk); }
                    }
                }
                // end of chain: default or join.
                fb.switch_to_block(test);
                if let Some(d) = default_blk { fb.ins().jump(d, &[]); } else { fb.ins().jump(join, &[]); }
                fb.seal_block(test);
                // bodies
                for (_pat, body, blk) in &armed {
                    fb.switch_to_block(*blk);
                    fb.seal_block(*blk);
                    self.block(fb, body)?;
                    if !Self::cur_filled(fb) { fb.ins().jump(join, &[]); }
                }
                fb.switch_to_block(join);
                fb.seal_block(join);
            }
            Stmt::For { var, start, end, inclusive, body } => {
                let lo = self.expr(fb, start)?;
                let hi = self.expr(fb, end)?;   // loop-invariant bound (dominates head)
                let cvar = self.new_var(fb, var, Ty::I64);
                fb.def_var(cvar, lo);
                let head = fb.create_block(); let body_b = fb.create_block();
                let step_b = fb.create_block(); let exit = fb.create_block();
                fb.ins().jump(head, &[]);
                fb.switch_to_block(head);
                let cv = fb.use_var(cvar);
                let cc = if *inclusive { ir::condcodes::IntCC::SignedLessThanOrEqual } else { ir::condcodes::IntCC::SignedLessThan };
                let cond = fb.ins().icmp(cc, cv, hi);
                fb.ins().brif(cond, body_b, &[], exit, &[]);
                // body: continue -> step_b, break -> exit; defers floor = current depth.
                fb.switch_to_block(body_b);
                let floor = self.defers.len();
                self.loops.push((step_b, exit, floor));
                // compile the body inline (NOT via block()): a `break`/`continue`
                // already terminated the current block, so the trailing defers must
                // run only on real fall-through — handled here, after the body.
                self.defers.push(Vec::new());
                for st in &body.stmts { self.stmt(fb, st)?; }
                let scoped = self.defers.pop().unwrap_or_default();
                self.loops.pop();
                if !Self::cur_filled(fb) {
                    self.run_defers(fb, &scoped)?;
                    fb.ins().jump(step_b, &[]);
                }
                fb.switch_to_block(step_b);
                let cv2 = fb.use_var(cvar);
                let one = fb.ins().iconst(types::I64, 1);
                let nx = fb.ins().iadd(cv2, one);
                fb.def_var(cvar, nx);
                fb.ins().jump(head, &[]);
                fb.switch_to_block(exit);
                fb.seal_block(head); fb.seal_block(body_b); fb.seal_block(step_b); fb.seal_block(exit);
            }
            Stmt::Import { .. } => {} // handled by compile_with_modules
            Stmt::Expr(e) => { self.expr(fb, e)?; }
            Stmt::Defer(inner) => {
                if let Some(top) = self.defers.last_mut() { top.push((**inner).clone()); }
            }
            Stmt::If { cond, then, els } => {
                let c = self.expr(fb, cond)?;
                let then_b = fb.create_block(); let else_b = fb.create_block(); let join = fb.create_block();
                fb.ins().brif(c, then_b, &[], else_b, &[]);
                fb.switch_to_block(then_b); self.block(fb, then)?; if !Self::cur_filled(fb) { fb.ins().jump(join, &[]); }
                fb.switch_to_block(else_b); if let Some(e) = els { self.block(fb, e)?; } if !Self::cur_filled(fb) { fb.ins().jump(join, &[]); }
                fb.switch_to_block(join);
                fb.seal_block(then_b); fb.seal_block(else_b); fb.seal_block(join);
            }
            Stmt::While { cond, body } => {
                let head = fb.create_block(); let body_b = fb.create_block(); let exit = fb.create_block();
                fb.ins().jump(head, &[]);
                fb.switch_to_block(head);
                let c = self.expr(fb, cond)?;
                fb.ins().brif(c, body_b, &[], exit, &[]);
                fb.switch_to_block(body_b);
                let floor = self.defers.len();
                self.loops.push((head, exit, floor));   // continue -> head, break -> exit
                self.block(fb, body)?;
                self.loops.pop();
                if !Self::cur_filled(fb) { fb.ins().jump(head, &[]); }
                fb.switch_to_block(exit);
                fb.seal_block(head); fb.seal_block(body_b); fb.seal_block(exit);
            }
        }
        Ok(())
    }

    /// Compute the ADDRESS of `base.field` with auto-deref, and its field type.
    fn addr_of_field(&mut self, fb: &mut FunctionBuilder, base: &Expr, field: &str) -> Result<Value, String> {
        let (addr, base_ty) = self.lvalue_addr(fb, base)?;
        // resolve struct type (deref a ref)
        let sname = match &base_ty {
            Ty::Struct(n) => n.clone(),
            Ty::Ref(inner) => match &**inner { Ty::Struct(n) => n.clone(), _ => return Err("flint: field on non-struct ref".into()) },
            _ => return Err("flint: field access on non-struct".into()),
        };
        let (off, _fty) = self.tyctx.field_offset(&sname, field).map_err(|e| alloc::format!("{:?}", e))?;
        Ok(if off == 0 { addr } else { fb.ins().iadd_imm(addr, off as i64) })
    }

    /// Address of an lvalue expr + its type (auto-deref struct locals / refs).
    fn lvalue_addr(&mut self, fb: &mut FunctionBuilder, e: &Expr) -> Result<(Value, Ty), String> {
        match e {
            Expr::Var(name) => {
                let l = self.locals.get(name).cloned().ok_or_else(|| alloc::format!("undef var {}", name))?;
                match l {
                    Local::Slot(ty, slot) => Ok((fb.ins().stack_addr(types::I64, slot, 0), ty)),
                    Local::PtrStruct(ty) => {
                        let var = *self.vars.get(name).unwrap();
                        Ok((fb.use_var(var), ty))
                    }
                    Local::Scalar(ty @ Ty::Ref(_)) => {
                        let var = *self.vars.get(name).unwrap();
                        let inner = match ty { Ty::Ref(i) => *i, _ => unreachable!() };
                        Ok((fb.use_var(var), inner))
                    }
                    Local::Scalar(_) => Err("flint: cannot take address of scalar".into()),
                }
            }
            Expr::Field { base, field } => {
                let addr = self.addr_of_field(fb, base, field)?;
                // field value type: derive via the base struct
                let (_, bty) = self.lvalue_addr(fb, base)?;
                let sname = match bty { Ty::Struct(n) => n, Ty::Ref(i) => match *i { Ty::Struct(n) => n, _ => return Err("flint: bad".into()) }, _ => return Err("flint: bad".into()) };
                let fty = self.tyctx.field_type(&sname, field).map_err(|e| alloc::format!("{:?}", e))?;
                Ok((addr, fty))
            }
            Expr::Index { base, idx } => {
                let (addr, ety) = self.index_addr(fb, base, idx)?;
                Ok((addr, ety))
            }
            _ => Err("flint: not an lvalue".into()),
        }
    }

    /// Compute address of base[idx] + element type.
    fn index_addr(&mut self, fb: &mut FunctionBuilder, base: &Expr, idx: &Expr) -> Result<(Value, Ty), String> {
        // base address + its (array) type
        let (baddr, bty) = self.array_base(fb, base)?;
        let elem = match &bty {
            Ty::Array(e, _) => (**e).clone(),
            _ => return Err("flint: index on non-array".into()),
        };
        let esz = self.tyctx.size_of(&elem).max(1) as i64;
        let i = self.expr(fb, idx)?;
        let scaled = fb.ins().imul_imm(i, esz);
        let addr = fb.ins().iadd(baddr, scaled);
        Ok((addr, elem))
    }

    /// Address of an array lvalue (a local array slot or a ref-to-array) + its type.
    fn array_base(&mut self, fb: &mut FunctionBuilder, base: &Expr) -> Result<(Value, Ty), String> {
        match base {
            Expr::Var(name) => {
                let l = self.locals.get(name).cloned().ok_or_else(|| alloc::format!("undef var {}", name))?;
                match l {
                    Local::Slot(ty, slot) => Ok((fb.ins().stack_addr(types::I64, slot, 0), ty)),
                    Local::PtrStruct(ty) => {
                        let var = *self.vars.get(name).unwrap();
                        // a `ref [T; N]` local: the word is the array's base address, the
                        // indexable type is the pointee array.
                        let arr = match ty { Ty::Ref(inner) => *inner, other => other };
                        Ok((fb.use_var(var), arr))
                    }
                    Local::Scalar(Ty::Ref(inner)) => { let var = *self.vars.get(name).unwrap(); Ok((fb.use_var(var), *inner)) }
                    _ => Err("flint: not an indexable value".into()),
                }
            }
            _ => { let (a, t) = self.lvalue_addr(fb, base)?; Ok((a, t)) }
        }
    }

    /// Load a scalar of type `ty` from `addr`, zero/sign-extended to an i64
    /// register (aggregates are handled as addresses elsewhere).
    fn load_scalar(&mut self, fb: &mut FunctionBuilder, addr: Value, ty: &Ty) -> Value {
        match ty {
            Ty::Int { bits, signed } => {
                let lt = int_type(*bits);
                let v = fb.ins().load(lt, ir::MemFlags::new(), addr, 0);
                if *bits < 64 { widen_to_i64(fb, v, *signed) } else { v }
            }
            Ty::Bool => {
                let v = fb.ins().load(types::I8, ir::MemFlags::new(), addr, 0);
                widen_to_i64(fb, v, false)
            }
            _ => fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0),
        }
    }

    fn expr(&mut self, fb: &mut FunctionBuilder, e: &Expr) -> Result<Value, String> {
        Ok(self.expr_ty(fb, e)?.0)
    }

    fn expr_ty(&mut self, fb: &mut FunctionBuilder, e: &Expr) -> Result<(Value, Ty), String> {
        match e {
            Expr::Int(v) => Ok((fb.ins().iconst(types::I64, *v), Ty::I64)),
            Expr::Bool(b) => Ok((fb.ins().iconst(types::I64, if *b { 1 } else { 0 }), Ty::Bool)),
            Expr::Var(name) => {
                let l = self.locals.get(name).cloned().ok_or_else(|| alloc::format!("undef var {}", name))?;
                match l {
                    Local::Scalar(ty) => {
                        let var = *self.vars.get(name).unwrap();
                        Ok((fb.use_var(var), ty))
                    }
                    Local::Slot(ty, slot) => Ok((fb.ins().stack_addr(types::I64, slot, 0), ty)),
                    Local::PtrStruct(ty) => {
                        let var = *self.vars.get(name).unwrap();
                        Ok((fb.use_var(var), ty))
                    }
                }
            }
            Expr::Unary { neg, e } => {
                let (v, t) = self.expr_ty(fb, e)?;
                if *neg { let w = widen_to_i64(fb, v, t.signed()); Ok((fb.ins().ineg(w), Ty::I64)) } else { Ok((v, t)) }
            }
            Expr::Binary { op, lhs, rhs } => {
                let (lv, lt) = self.expr_ty(fb, lhs)?;
                let (rv, rt) = self.expr_ty(fb, rhs)?;
                // Unsigned if any integer operand is unsigned: lets `u64_val > 1`
                // compare unsigned even though the literal `1` is a signed literal.
                let unsigned = (lt.is_int() && !lt.signed()) || (rt.is_int() && !rt.signed());
                let l = widen_to_i64(fb, lv, lt.signed());
                let r = widen_to_i64(fb, rv, rt.signed());
                use ir::condcodes::IntCC::*;
                let v = match op {
                    BinOp::Add => fb.ins().iadd(l, r), BinOp::Sub => fb.ins().isub(l, r),
                    BinOp::Mul => fb.ins().imul(l, r),
                    BinOp::Div => {
                        // guard div-by-zero: if r==0 result 0 (no SIGFPE)
                        let z8 = fb.ins().icmp_imm(Equal, r, 0);
                        let ze = fb.ins().uextend(types::I64, z8);
                        let z = fb.ins().ineg(ze); // 0 or -1 mask
                        let one = fb.ins().iconst(types::I64, 1);
                        let sr = fb.ins().bitselect(z, one, r);
                        let d = if unsigned { fb.ins().udiv(l, sr) } else { fb.ins().sdiv(l, sr) };
                        let zero = fb.ins().iconst(types::I64, 0);
                        fb.ins().bitselect(z, zero, d)
                    }
                    BinOp::Rem => {
                        let z8 = fb.ins().icmp_imm(Equal, r, 0);
                        let ze = fb.ins().uextend(types::I64, z8);
                        let z = fb.ins().ineg(ze); // 0 or -1 mask
                        let one = fb.ins().iconst(types::I64, 1);
                        let sr = fb.ins().bitselect(z, one, r);
                        let d = if unsigned { fb.ins().urem(l, sr) } else { fb.ins().srem(l, sr) };
                        let zero = fb.ins().iconst(types::I64, 0);
                        fb.ins().bitselect(z, zero, d)
                    }
                    BinOp::Eq => { let c = fb.ins().icmp(Equal, l, r); return Ok((widen(fb, c), Ty::Bool)); }
                    BinOp::Ne => { let c = fb.ins().icmp(NotEqual, l, r); return Ok((widen(fb, c), Ty::Bool)); }
                    BinOp::Lt => { let cc = if unsigned { UnsignedLessThan } else { SignedLessThan }; let c = fb.ins().icmp(cc, l, r); return Ok((widen(fb, c), Ty::Bool)); }
                    BinOp::Gt => { let cc = if unsigned { UnsignedGreaterThan } else { SignedGreaterThan }; let c = fb.ins().icmp(cc, l, r); return Ok((widen(fb, c), Ty::Bool)); }
                    BinOp::Le => { let cc = if unsigned { UnsignedLessThanOrEqual } else { SignedLessThanOrEqual }; let c = fb.ins().icmp(cc, l, r); return Ok((widen(fb, c), Ty::Bool)); }
                    BinOp::Ge => { let cc = if unsigned { UnsignedGreaterThanOrEqual } else { SignedGreaterThanOrEqual }; let c = fb.ins().icmp(cc, l, r); return Ok((widen(fb, c), Ty::Bool)); }
                };
                // result type: unsigned if both unsigned, else the default i64.
                let rt_out = if unsigned { Ty::U64 } else { Ty::I64 };
                Ok((v, rt_out))
            }
            Expr::Field { base, field } => {
                let addr = self.addr_of_field(fb, base, field)?;
                let (_, bty) = self.lvalue_addr(fb, base)?;
                let sname = match bty { Ty::Struct(n) => n, Ty::Ref(i) => match *i { Ty::Struct(n) => n, _ => return Err("flint: bad".into()) }, _ => return Err("flint: field on non-struct".into()) };
                let fty = self.tyctx.field_type(&sname, field).map_err(|e| alloc::format!("{:?}", e))?;
                let v = self.load_scalar(fb, addr, &fty);
                Ok((v, fty))
            }
            Expr::Index { base, idx } => {
                let (addr, ety) = self.index_addr(fb, base, idx)?;
                let v = self.load_scalar(fb, addr, &ety);
                Ok((v, ety))
            }
            Expr::AddrOf(inner) => {
                let (addr, ty) = self.lvalue_addr(fb, inner)?;
                Ok((addr, Ty::Ref(alloc::boxed::Box::new(ty))))
            }
            Expr::PathCall { module, func, args } => {
                let key = alloc::format!("{}.{}", module, func);
                self.call_named(fb, &key, args)
            }
            Expr::Call { name, args } => {
                self.call_named(fb, name, args)
            }
        }
    }

    /// Emit a call to a local or imported-module function by its resolved key.
    fn call_named(&mut self, fb: &mut FunctionBuilder, name: &str, args: &[Expr]) -> Result<(Value, Ty), String> {
        // `faddr_of(f)` — address of function `f` (for indirect calls / fibers).
        if name == "faddr_of" {
            let fname = match args.get(0) {
                Some(crate::frontend::Expr::Var(n)) => n.clone(),
                _ => return Err("faddr_of expects a function name".to_string()),
            };
            let fr = *self.funcrefs.get(&fname).ok_or_else(|| alloc::format!("faddr_of: unknown fn {}", fname))?;
            let addr = fb.ins().func_addr(types::I64, fr);
            return Ok((addr, Ty::I64));
        }
        // `call_fn(addr)` — indirect call of a 0-arg fn returning i64.
        if name == "call_fn" {
            let addr = self.expr(fb, args.get(0).ok_or("call_fn needs an address")?)?;
            let mut csig = ir::Signature::new(fb.func.signature.call_conv);
            csig.returns.push(ir::AbiParam::new(types::I64));
            let sig_ref = fb.import_signature(csig);
            let call = fb.ins().call_indirect(sig_ref, addr, &[]);
            let r = fb.inst_results(call).get(0).copied().unwrap_or(addr);
            return Ok((r, Ty::I64));
        }
        // Atomic intrinsics: neutral machine primitives (sequentially consistent).
        // `p` is a `ref i64` (an address). These are family-wide reusable primitives;
        // per-language std wraps them (AtomicU64, Spinlock, ...).
        match name {
            "atomic_load" => {
                let p = self.expr(fb, args.get(0).ok_or("atomic_load needs an address")?)?;
                let v = fb.ins().atomic_load(types::I64, ir::MemFlags::new(), p);
                return Ok((v, Ty::I64));
            }
            "atomic_store" => {
                let p = self.expr(fb, args.get(0).ok_or("atomic_store needs an address")?)?;
                let xv = self.expr(fb, args.get(1).ok_or("atomic_store needs a value")?)?;
                let x = widen_to_i64(fb, xv, true);
                fb.ins().atomic_store(ir::MemFlags::new(), x, p);
                return Ok((fb.ins().iconst(types::I64, 0), Ty::I64));
            }
            "atomic_add" | "atomic_sub" | "atomic_xchg" | "atomic_and" | "atomic_or" | "atomic_xor" => {
                let p = self.expr(fb, args.get(0).ok_or("atomic_* needs an address")?)?;
                let xv = self.expr(fb, args.get(1).ok_or("atomic_* needs a value")?)?;
                let x = widen_to_i64(fb, xv, true);
                let op = match name {
                    "atomic_add" => ir::AtomicRmwOp::Add,
                    "atomic_sub" => ir::AtomicRmwOp::Sub,
                    "atomic_xchg" => ir::AtomicRmwOp::Xchg,
                    "atomic_and" => ir::AtomicRmwOp::And,
                    "atomic_or" => ir::AtomicRmwOp::Or,
                    _ => ir::AtomicRmwOp::Xor,
                };
                let v = fb.ins().atomic_rmw(types::I64, ir::MemFlags::new(), op, p, x);
                return Ok((v, Ty::I64));
            }
            "atomic_cas" => {
                let p = self.expr(fb, args.get(0).ok_or("atomic_cas needs an address")?)?;
                let ev = self.expr(fb, args.get(1).ok_or("atomic_cas needs expected")?)?;
                let e = widen_to_i64(fb, ev, true);
                let xv = self.expr(fb, args.get(2).ok_or("atomic_cas needs new")?)?;
                let x = widen_to_i64(fb, xv, true);
                let v = fb.ins().atomic_cas(ir::MemFlags::new(), p, e, x);
                return Ok((v, Ty::I64));
            }
            "fence" => {
                fb.ins().fence();
                return Ok((fb.ins().iconst(types::I64, 0), Ty::I64));
            }
            _ => {}
        }
        {
                let fr = *self.funcrefs.get(name).ok_or_else(|| alloc::format!("undef fn {}", name))?;
                let params = self.sigs.get(name).cloned().map(|(p, _)| p).unwrap_or_default();
                let mut vals = Vec::with_capacity(args.len());
                for (i, a) in args.iter().enumerate() {
                    let want = params.get(i).cloned();
                    let (v, aty) = self.expr_ty(fb, a)?;
                    // auto-ref: passing a struct value to a `ref T` param takes its address
                    let v = match (&want, &aty) {
                        (Some(Ty::Ref(_)), Ty::Struct(_)) => v, // already an address (Slot yields addr)
                        _ => v,
                    };
                    vals.push(v);
                }
                let call = fb.ins().call(fr, &vals);
                let rty = self.sigs.get(name).map(|(_, r)| r.clone()).unwrap_or(Ty::I64);
                match fb.inst_results(call).get(0) { Some(v) => Ok((*v, rty)), None => Ok((fb.ins().iconst(types::I64, 0), rty)) }
        }
    }
}

/// Rewrite unqualified calls inside an imported module's body to qualified
/// `module.func(...)` (PathCall) for the module's OWN functions, so intra-module
/// calls resolve to the emitted `module.func` symbols in the same image.
fn qualify_calls(b: &mut crate::frontend::Block, module: &str, own: &alloc::collections::BTreeSet<String>) {
    for s in &mut b.stmts {
        match s {
            crate::frontend::Stmt::Let { init, .. } => qual_expr(init, module, own),
            crate::frontend::Stmt::Assign { value, .. } => qual_expr(value, module, own),
            crate::frontend::Stmt::Return(Some(e)) | crate::frontend::Stmt::Expr(e) => qual_expr(e, module, own),
            crate::frontend::Stmt::FieldAssign { base, value, .. } => { qual_expr(base, module, own); qual_expr(value, module, own); }
            crate::frontend::Stmt::IndexAssign { base, idx, value } => { qual_expr(base, module, own); qual_expr(idx, module, own); qual_expr(value, module, own); }
            crate::frontend::Stmt::If { cond, then, els } => { qual_expr(cond, module, own); qualify_calls(then, module, own); if let Some(e) = els { qualify_calls(e, module, own); } }
            crate::frontend::Stmt::While { cond, body } => { qual_expr(cond, module, own); qualify_calls(body, module, own); }
            crate::frontend::Stmt::For { body, .. } => qualify_calls(body, module, own),
            crate::frontend::Stmt::Switch { subject, arms } => { qual_expr(subject, module, own); for a in arms { qualify_calls(&mut a.body, module, own); } }
            crate::frontend::Stmt::Defer(inner) => { let mut one = crate::frontend::Block { stmts: alloc::vec![(**inner).clone()] }; qualify_calls(&mut one, module, own); if let Some(s0) = one.stmts.pop() { **inner = s0; } }
            _ => {}
        }
    }
}

fn qual_expr(e: &mut crate::frontend::Expr, module: &str, own: &alloc::collections::BTreeSet<String>) {
    match e {
        crate::frontend::Expr::Call { name, args } => {
            for a in args.iter_mut() { qual_expr(a, module, own); }
            if own.contains(name) {
                let f = name.clone();
                *e = crate::frontend::Expr::PathCall { module: module.to_string(), func: f, args: core::mem::take(args) };
            }
        }
        crate::frontend::Expr::Binary { lhs, rhs, .. } => { qual_expr(lhs, module, own); qual_expr(rhs, module, own); }
        crate::frontend::Expr::Unary { e, .. } | crate::frontend::Expr::AddrOf(e) => qual_expr(e, module, own),
        crate::frontend::Expr::Field { base, .. } => qual_expr(base, module, own),
        crate::frontend::Expr::Index { base, idx } => { qual_expr(base, module, own); qual_expr(idx, module, own); }
        _ => {}
    }
}
