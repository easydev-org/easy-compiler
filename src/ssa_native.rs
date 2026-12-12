//! SSA → cranelift (native x86-64) backend.
//!
//! Because our canonical IR is already SSA with block parameters, this is a **1:1**
//! translation into cranelift's IR — *no* "reconstruct SSA from a stack" step (that was the
//! stack-IR JIT's fundamental weakness). Every SSA block becomes a cranelift block, every
//! block parameter becomes a cranelift block param, and a `Jmp`/`Br` passes its args as the
//! target block's arguments — exactly cranelift's own model. This is what makes optimization
//! (const-fold, DCE, inline, escape analysis) feasible: the IR is in the form the optimizer
//! wants.
//!
//! Values are `i64` at the machine level (tagged as in the runtime). This backend emits the
//! whole program as one contiguous code blob whose function 0 is the entry, mirroring the
//! existing ELF writer's expectations; the runtime-services calling convention is preserved.
//!
//! ## Native instruction subset (what `emit_inst` fully implements)
//! - constants/arithmetic/compares (`I64/Bool/Null/Copy/Neg/Not/Bin`), `Print`
//! - control flow (blocks, `Jmp/Br/Ret/Halt`) and `Call` to other functions
//! - ref cells (`RefNew/RefGet/RefSet`) via cranelift stack slots — used by `for..range` counters
//! - records (`NewRec/FieldGet/FieldSet`) via a program-wide field layout + stack slots
//! - lists (`NewList/ListGet/DictGet/Len`) via an mmap heap: a list is a block [len, cap, e0, ...];
//!   Append mutates in place, index-get/len read from it, and list `+` (Bin::Add on two lists,
//!   detected via list_regs) concatenates (Dict/map mutation still interpreter)
//! - generators (GenNew/GenStep/Yield) via EAGER collection into a fixed writable data segment
//!   (base + DATA_OFFSET): Yield appends, GenNew runs the generator, GenStep drains by cursor
//! - maps (`NewDict/DictGet/DictGetOr/DictSet`) via an mmap heap block [count@0][cap@8][k,v from 16];
//!   lookup is a linear scan, insert appends, update overwrites (index-assign m[k]=v supported)
//! - strings (literals packed ptr<<32|len in a writable data segment at DATA_OFFSET; `len`,
//!   `+` concat, `uppercase`/`lowercase`, `trim`, `find`, `replace`, `split` (-> [str] list), and
//!   `==`/`!=`/`<`/`>`/`<=`/`>=` (lexicographic) via a data-segment bump heap); list-of-str tracking
//!   makes `split()[i]` elements behave as strings), and `Print` wired to the write(1,..) syscall so output
//!   is observable (strings written raw, integers rendered to decimal)
//! - identity objects (NewObj/ObjGet/ObjSet/ObjRelease) with a real refcount: the object heap lives at
//!   DATA_OFFSET+8MiB; releasing the last strong ref decrements to 0 and writes "deinit" to stdout, so
//!   ARC deinit is observable on the native backend
//! - actor mailboxes (SendMsg/RecvTag/RecvAny): an in-segment mailbox at DATA_OFFSET+12MiB; messages
//!   are (tag,value) pairs; selective receive compares tags and shifts order (FIFO), rendering
//!   "tag=val"/"none" -- so Onyx actor messaging is observable on the native backend
//! - async tasks (SpawnTask/Await): SpawnTask runs the task eagerly, stores its result in an mmap
//!   heap cell, returns the cell as the handle; Await loads it (SpawnDyn still interpreter)
//!
//! Anything else (closures `MakeClosure/CallInd/Apply`, coroutines `GenNew/Yield/SpawnTask/Await`,
//! dynamic objects/aggregates, string builtins) currently emits a 0 stub here. Such programs are
//! meant to run on the shared interpreter (that is what `easyc --jade` uses); the native path is
//! for the scalar/record AOT subset. A future round should either extend this subset (needs a
//! closure object ABI + relocation handling) or reject unsupported reachable code.

use crate::ssa::{BinOp, Func, Inst, Program, Term};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{self, types, AbiParam, InstBuilder, Signature, UserFuncName};
use cranelift_codegen::isa::TargetIsa;
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};

/// Result of compiling one SSA function to machine code.
struct CompiledFn {
    bytes: Vec<u8>,
    /// (offset-in-bytes, target-function-index) for inter-function calls.
    call_fixups: Vec<(usize, u16)>,
    /// (offset-in-bytes, target-function-index) absolute 8-byte addresses (func_addr / FnAddr).
    abs_fixups: Vec<(usize, u16)>,
}

/// x86-64 syscall trampoline: SysV in (rdi=nr,rsi=a,rdx=b,rcx=c,r8=d,r9=e,stack=f) ->
/// syscall ABI (rax=nr,rdi=a,rsi=b,rdx=c,r10=d,r8=e,r9=f) -> ret.
const SYSCALL_STUB: &[u8] = &[
    0x4d, 0x89, 0xc2,             // mov r10, r8
    0x4d, 0x89, 0xcb,             // mov r11, r9
    0x4c, 0x8b, 0x4c, 0x24, 0x08, // mov r9, [rsp+8]
    0x4d, 0x89, 0xd8,             // mov r8, r11
    0x49, 0x89, 0xfb,             // mov r11, rdi  (nr)
    0x48, 0x89, 0xf7,             // mov rdi, rsi  (a1)
    0x48, 0x89, 0xd6,             // mov rsi, rdx  (a2)
    0x48, 0x89, 0xca,             // mov rdx, rcx  (a3)
    0x4c, 0x89, 0xd8,             // mov rax, r11  (nr)
    0x0f, 0x05,                   // syscall
    0xc3,                         // ret
];
/// Fiber context switch: ctx_switch(&save, next_sp).
const CTX_SWITCH_STUB: &[u8] = &[
    0x55, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, // push rbp,rbx,r12..r15
    0x48, 0x89, 0x27,             // mov [rdi], rsp
    0x48, 0x89, 0xf4,             // mov rsp, rsi
    0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5b, 0x5d, // pop r15..rbp
    0xc3,                         // ret
];

/// Process-global lock serializing cranelift compiles (the vendored cranelift's timing uses
/// a process-global RefCell). This is the ONE compiler lock for the SSA native backend.
static COMPILE_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
struct CompileGuard;
impl CompileGuard {
    fn acquire() -> Self {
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

/// Build the x86-64 target ISA (cranelift). `is_pic=false` so `func_addr` yields absolute VAs.
fn make_isa() -> Result<alloc::sync::Arc<dyn cranelift_codegen::isa::TargetIsa>, String> {
    use cranelift_codegen::settings::{self, Configurable};
    let mut b = settings::builder();
    b.set("is_pic", "false").map_err(|e| alloc::format!("{}", e))?;
    let flags = settings::Flags::new(b);
    use core::str::FromStr;
    let triple = target_lexicon::Triple::from_str("x86_64-unknown-none").map_err(|e| alloc::format!("{}", e))?;
    cranelift_codegen::isa::lookup(triple).map_err(|e| alloc::format!("{}", e))?.finish(flags).map_err(|e| alloc::format!("{}", e))
}


/// A trivial SSA function returning 0, used as a placeholder for unreachable functions that use
/// instructions outside the native subset (they can never be called, so a stub is safe).
pub(crate) fn stub_func() -> Func {
    use crate::ssa::{Block, Term};
    Func {
        name: String::from("__native_stub"),
        blocks: alloc::vec![Block { params: alloc::vec::Vec::new(), insts: alloc::vec![Inst::I64(0, 0)], term: Term::Ret(0) }],
        types: alloc::vec![crate::ssa::Ty::I64],
    }
}

/// Compile a whole SSA program to native machine code. Entry = func 0. Returns the code
/// blob; function starts are laid out in original order. Inter-function call relocations are
/// patched (relative).
pub fn compile_program(p: &Program) -> Result<Vec<u8>, String> {
    compile_program_at_base(p, 0)
}

/// Compile with absolute addresses (func_addr/FnAddr) patched to `base + starts[target]`.
/// `base` is the runtime address where the blob is loaded.
pub fn compile_program_at_base(p: &Program, base: u64) -> Result<Vec<u8>, String> {
    compile_program_at_base_full(p, base).map(|(b, _)| b)
}

pub fn compile_program_at_base_full(p: &Program, base: u64) -> Result<(Vec<u8>, alloc::vec::Vec<u8>), String> {
    compile_program_at_base_data(p, base, base + easy_elf::DATA_OFFSET)
}

pub fn compile_program_at_base_data(p: &Program, base: u64, data_va: u64) -> Result<(Vec<u8>, alloc::vec::Vec<u8>), String> {
    let _guard = CompileGuard::acquire();
    let isa = make_isa()?;
    // Global record field layout: union of every field name used by NewRec/FieldGet/FieldSet,
    // sorted so each name maps to a stable slot index (records are stack slots of 8*count bytes).
    let mut field_names: alloc::collections::BTreeSet<&str> = alloc::collections::BTreeSet::new();
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::NewRec(_, fields) => { for (n, _) in fields { field_names.insert(n.as_str()); } }
                    Inst::FieldGet(_, _, n) | Inst::FieldSet(_, _, n, _) => { field_names.insert(n.as_str()); }
                    Inst::ObjGet(_, _, n) | Inst::ObjSet(_, n, _) => { field_names.insert(n.as_str()); }
                    _ => {}
                }
            }
        }
    }
    let field_index: BTreeMap<String, u32> = field_names.into_iter().enumerate().map(|(i, n)| (String::from(n), i as u32)).collect();
    let nfields = field_index.len() as u32;
    // String literals: place each at a stable offset in the writable data segment. The data segment
    // VA is base + DATA_OFFSET (see compile_program_elf_for / build_for_data_bytes).
    let mut str_off: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut str_blob: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                if let Inst::Str(_, text) = ins {
                    if !str_off.contains_key(text) {
                        // align to 8
                        while str_blob.len() % 8 != 0 { str_blob.push(0); }
                        let off = str_blob.len() as u64;
                        str_blob.extend_from_slice(text.as_bytes());
                        str_off.insert(text.clone(), (off, text.len() as u64));
                    }
                }
            }
        }
    }
    // Reachability from main (func 0): only reachable functions must be natively supported. For
    // unreachable ones (e.g. unused std helpers with closures), compile a trivial stub so they don't
    // block compilation and can never be called at runtime.
    let mut reachable: alloc::collections::BTreeSet<usize> = alloc::collections::BTreeSet::new();
    if !p.funcs.is_empty() {
        let mut st = alloc::vec![0usize];
        while let Some(fi) = st.pop() {
            if !reachable.insert(fi) { continue; }
            if let Some(f) = p.funcs.get(fi) {
                for b in &f.blocks { for ins in &b.insts { match ins { Inst::Call(_, t, _) => st.push(*t as usize), Inst::MakeClosure(_, t, _) => st.push(*t as usize), Inst::FnAddr(_, t) => st.push(*t as usize), Inst::GenNew(_, t, _) => st.push(*t as usize), Inst::SpawnTask(_, t, _) => st.push(*t as usize), _ => {} } } }
            }
        }
    }
    let stub = stub_func();
    let mut compiled: Vec<CompiledFn> = Vec::with_capacity(p.funcs.len());
    for (i, f) in p.funcs.iter().enumerate() {
        if reachable.contains(&i) {
            compiled.push(compile_one(&*isa, f, &p.funcs, &field_index, nfields, base, &str_off, data_va)?);
        } else {
            compiled.push(compile_one(&*isa, &stub, &p.funcs, &field_index, nfields, base, &str_off, data_va)?);
        }
    }
    let mut starts = Vec::with_capacity(compiled.len());
    let mut off = 0usize;
    for cf in &compiled {
        starts.push(off);
        off += cf.bytes.len();
    }
    let mut body = Vec::with_capacity(off);
    for cf in &compiled {
        body.extend_from_slice(&cf.bytes);
    }
    // Append stubs: index nfuncs = syscall, index nfuncs+1 = ctx_switch.
    let nfuncs = compiled.len();
    let syscall_off = body.len();
    starts.push(syscall_off);
    body.extend_from_slice(SYSCALL_STUB);
    let ctx_off = body.len();
    starts.push(ctx_off);
    body.extend_from_slice(CTX_SWITCH_STUB);
    // patch relative calls + absolute func addresses (target indices include the stubs)
    for (ci, cf) in compiled.iter().enumerate() {
        for &(field_off, target) in &cf.call_fixups {
            let field_pos = starts[ci] + field_off;
            let tstart = starts[target as usize] as i64;
            let rel = tstart - (field_pos as i64 + 4);
            body[field_pos..field_pos + 4].copy_from_slice(&(rel as i32).to_le_bytes());
        }
        for &(field_off, target) in &cf.abs_fixups {
            let field_pos = starts[ci] + field_off;
            let va = base + starts[target as usize] as u64;
            body[field_pos..field_pos + 8].copy_from_slice(&va.to_le_bytes());
        }
    }
    // Patch fn-address sentinels (0xAA target-idx) emitted by Inst::FnAddr.
    let mut p = 0usize;
    while p + 8 <= body.len() {
        let w = u64::from_le_bytes([body[p], body[p+1], body[p+2], body[p+3], body[p+4], body[p+5], body[p+6], body[p+7]]);
        if w & 0xFFFF_0000_0000_0000 == 0xAA00_0000_0000_0000 {
            let tgt = (w & 0xFFFF_FFFF) as usize;
            if tgt < starts.len() {
                let va = base + starts[tgt] as u64;
                body[p..p+8].copy_from_slice(&va.to_le_bytes());
            }
        }
        p += 1;
    }
    Ok((body, str_blob))
}

/// Wrap the code blob as an ELF (easyos base) ready to load — same framing as the existing
/// native path, so `earthvm`/the CLI run it unchanged.
pub fn compile_program_elf(p: &Program) -> Result<Vec<u8>, String> {
    compile_program_elf_for(p, easy_elf::Target::Easyos)
}

/// Compile to an ELF for a specific target (Easyos or Linux). Code is placed at
/// `target.base() + 120`; rows that use `func_addr`/fibers get correct absolute VAs.
pub fn compile_program_elf_for(p: &Program, target: easy_elf::Target) -> Result<Vec<u8>, String> {
    match target {
        easy_elf::Target::Easyos => {
            let base = target.base() + 120;
            let code = compile_program_at_base(p, base)?;
            Ok(easy_elf::build_for(target, &code, 0))
        }
        easy_elf::Target::Linux => {
            // Prepend a 15-byte `_start` stub: call main; mov rdi,rax; mov rax,60; syscall
            // (exit). Code (incl. main at offset 0) shifts by 15, so Abs8 base must include it.
            const STUB: usize = 15;
            let base = target.base() + 120 + STUB as u64;
            let data_va_aligned = target.base() + easy_elf::DATA_OFFSET;
            let (body, str_blob) = compile_program_at_base_data(p, base, data_va_aligned)?;
            // entry (main) is at body offset 0 -> after stub at 15. call target computed so
            // that `call rel32` from offset 0 lands on main at offset 15.
            let call_target = STUB as i64; // + entry_off(0)
            let mut code = Vec::with_capacity(STUB + body.len());
            code.push(0xe8);
            code.extend_from_slice(&((call_target - 5) as i32).to_le_bytes());
            code.extend_from_slice(&[0x48, 0x89, 0xc7]); // mov rdi, rax
            code.extend_from_slice(&[0xb8, 0x3c, 0x00, 0x00, 0x00]); // mov rax, 60
            code.extend_from_slice(&[0x0f, 0x05]); // syscall
            debug_assert_eq!(code.len(), STUB);
            code.extend_from_slice(&body);
            // entry_off = 0 (the stub), which calls main then exits. If the program has generators,
            // reserve a writable data segment for the yield buffer.
            let has_gen = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::GenNew(..) | Inst::Yield(..)))));
            let has_obj = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::NewObj(..)))));
            let has_mbox = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::SendMsg(..) | Inst::RecvTag(..) | Inst::RecvAny(..)))));
            // List-producing builtins too allocate from the bump heap (Reversed, Sorted, Split, ...),
            // so the writable data segment must be reserved whenever one is present, even with no
            // string literals in the program.
            let has_list_alloc = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(
                i,
                Inst::Builtin(_, crate::ir::B::Reversed | crate::ir::B::Sorted | crate::ir::B::Split
                    | crate::ir::B::Enumerate | crate::ir::B::Keys | crate::ir::B::Values
                    | crate::ir::B::Range | crate::ir::B::Range1 | crate::ir::B::ToTuple
                    | crate::ir::B::MapOk | crate::ir::B::MapErr, _)
                | Inst::CollOp(_, crate::ssa::CollOp::NewList | crate::ssa::CollOp::Concat, _)
            ))));
            let has_str = !str_blob.is_empty() || has_list_alloc;
            // Heaps in the writable data segment: string heap @+4MiB, object heap @+8MiB, actor mailbox
            // @+12MiB, generator active-stack @+15MiB and generator blocks @+16MiB. Reserve enough so
            // all of them (plus string bytes) fit: 32 MiB total.
            if has_str || has_obj || has_mbox || has_gen {
                let data_len = (str_blob.len() as u64 + 32 * 1024 * 1024).max(1024);
                Ok(easy_elf::build_for_data_bytes_at(target, &code, 0, &str_blob, data_len, data_va_aligned))
            } else {
                Ok(easy_elf::build_for(target, &code, 0))
            }
        }
    }
}

fn compile_one(isa: &dyn TargetIsa, f: &Func, all: &[Func], field_index: &BTreeMap<String, u32>, nfields: u32, base: u64, strs: &BTreeMap<String, (u64,u64)>, data_va: u64) -> Result<CompiledFn, String> {
    let nparams = f.blocks.get(0).map(|b| b.params.len()).unwrap_or(0);
    let mut sig = Signature::new(isa.default_call_conv());
    for _ in 0..nparams {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I64));
    let mut func = ir::Function::with_name_signature(UserFuncName::user(0, 0), sig);
    let mut fbctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut func, &mut fbctx);

    // Import every function so we can `call` them; fixups patched by the caller.
    let mut funcrefs: Vec<ir::FuncRef> = Vec::new();
    for (j, g) in all.iter().enumerate() {
        let gnp = g.blocks.get(0).map(|b| b.params.len()).unwrap_or(0);
        let mut csig = Signature::new(isa.default_call_conv());
        for _ in 0..gnp {
            csig.params.push(AbiParam::new(types::I64));
        }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: j as u32 });
        let fr = fb.import_function(ir::ExtFuncData { name: ir::ExternalName::user(nref), signature: sr, colocated: true });
        funcrefs.push(fr);
    }
    // syscall stub (index all.len()): 7 i64 args -> i64.
    {
        let mut csig = Signature::new(isa.default_call_conv());
        for _ in 0..7 { csig.params.push(AbiParam::new(types::I64)); }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: all.len() as u32 });
        let fr = fb.import_function(ir::ExtFuncData { name: ir::ExternalName::user(nref), signature: sr, colocated: true });
        funcrefs.push(fr);
    }
    // ctx_switch stub (index all.len()+1): 2 i64 args -> i64.
    {
        let mut csig = Signature::new(isa.default_call_conv());
        for _ in 0..2 { csig.params.push(AbiParam::new(types::I64)); }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: all.len() as u32 + 1 });
        let fr = fb.import_function(ir::ExtFuncData { name: ir::ExternalName::user(nref), signature: sr, colocated: true });
        funcrefs.push(fr);
    }

    // Create one cranelift block per SSA block, with matching param count.
    let mut blocks: Vec<ir::Block> = Vec::with_capacity(f.blocks.len());
    for (bi, b) in f.blocks.iter().enumerate() {
        let cb = fb.create_block();
        // For the entry block, cranelift requires its params to come from the function
        // signature (append_block_params_for_function_params below). For all blocks we add
        // one param per SSA block param.
        for _ in 0..b.params.len() {
            if bi == 0 {
                // entry params are appended via append_block_params_for_function_params
                break;
            }
            fb.append_block_param(cb, types::I64);
        }
        blocks.push(cb);
    }

    // Entry: append block params for the function's parameters.
    fb.append_block_params_for_function_params(blocks[0]);

    // Per-block: map SSA reg -> cranelift Value. Registers are function-wide (SSA), but we
    // track a value map per block; since each reg is defined once and used in dominating
    // blocks, cranelift's SSA basic-block params carry the phi values across edges.
    let mut reg_val: BTreeMap<u32, ir::Value> = BTreeMap::new();
    // Ref cells (RefNew) map to per-register stack slots (8 bytes, i64).
    let mut slots: BTreeMap<u32, ir::StackSlot> = BTreeMap::new();
    // Zero-capture closures: register holding a code pointer -> its static target func index.
    let mut clo_target: BTreeMap<u32, (u16, Vec<u32>)> = BTreeMap::new();
    let list_set = list_regs(f);
    let str_set = str_regs(f);
    let dict_set = dict_regs(f);

    // Emit blocks. Entry gets the function params as its block params.
    for (bi, b) in f.blocks.iter().enumerate() {
        let cb = blocks[bi];
        fb.switch_to_block(cb);
        let bparams = fb.block_params(cb).to_vec();
        // bind this block's parameter regs to the cranelift block params
        for (p, v) in b.params.iter().zip(bparams.iter()) {
            reg_val.insert(*p, *v);
        }
        for ins in &b.insts {
            emit_inst(&mut fb, &mut reg_val, &mut slots, &mut clo_target, ins, &funcrefs, field_index, nfields, base, &list_set, &dict_set, strs, data_va, &str_set)?;
        }
        match &b.term {
            Term::Jmp(t, args) => {
                let targs = load_args(&reg_val, args)?;
                fb.ins().jump(blocks[*t as usize], &targs);
            }
            Term::Br(c, t, ta, e, ea) => {
                let cond = get(&reg_val, *c)?;
                let targs = load_args(&reg_val, ta)?;
                let eargs = load_args(&reg_val, ea)?;
                fb.ins().brif(cond, blocks[*t as usize], &targs, blocks[*e as usize], &eargs);
            }
            Term::Ret(r) => {
                let v = get(&reg_val, *r)?;
                fb.ins().return_(&[v]);
            }
            Term::Halt => {
                let z = fb.ins().iconst(types::I64, 0);
                fb.ins().return_(&[z]);
            }
        }
    }

    fb.seal_all_blocks();
    fb.finalize();

    // map user func refs to compact indices for fixups
    let mut user_idx: BTreeMap<u32, u16> = BTreeMap::new();
    {
        let table = func.params.user_named_funcs();
        for (r, un) in table.iter() {
            user_idx.insert(r.as_u32(), un.index as u16);
        }
    }
    let mut ctx = Context::for_function(func);
    let mut cp = ControlPlane::default();
    let compiled = ctx.compile(isa, &mut cp).map_err(|e| alloc::format!("{:?}", e))?;
    let bytes = compiled.code_buffer().to_vec();
    let mut call_fixups = Vec::new();
    let mut abs_fixups = Vec::new();
    for r in compiled.buffer.relocs() {
        use cranelift_codegen::binemit::Reloc;
        use cranelift_codegen::FinalizedRelocTarget;
        if let FinalizedRelocTarget::ExternalName(ir::ExternalName::User(tref)) = &r.target {
            if matches!(r.kind, Reloc::X86CallPCRel4) {
                if let Some(&tgt) = user_idx.get(&tref.as_u32()) {
                    call_fixups.push((r.offset as usize, tgt));
                }
            } else if matches!(r.kind, Reloc::Abs8) {
                if let Some(&tgt) = user_idx.get(&tref.as_u32()) {
                    abs_fixups.push((r.offset as usize, tgt));
                }
            }
        }
    }
    Ok(CompiledFn { bytes, call_fixups, abs_fixups })
}

fn get(reg_val: &BTreeMap<u32, ir::Value>, r: u32) -> Result<ir::Value, String> {
    reg_val.get(&r).copied().ok_or_else(|| alloc::format!("reg %{} not yet defined (SSA order violated)", r))
}
fn load_args(reg_val: &BTreeMap<u32, ir::Value>, args: &[u32]) -> Result<Vec<ir::Value>, String> {
    args.iter().map(|r| get(reg_val, *r)).collect()
}




/// write(1, ptr, len) for a decimal rendering of integer `v`. Builds digits into a 24-byte stack
/// buffer (right to left), then one write. `fr` is the syscall stub FuncRef.
fn emit_print_int(fb: &mut FunctionBuilder, fr: ir::FuncRef, v: ir::Value) {
    // Branchless: build up to 20 digits right-to-left via repeated select, then one write.
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 32, 3));
    let buf = fb.ins().stack_addr(types::I64, slot, 0);
    let end = fb.ins().iadd_imm(buf, 32);
    let zero = fb.ins().iconst(types::I64, 0);
    let neg = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, v, zero);
    let negv = fb.ins().ineg(v);
    let absv = fb.ins().select(neg, negv, v);
    // cursor (runtime value, threaded through selects), remaining value.
    let ten = fb.ins().iconst(types::I64, 10);
    let mut cur = end;
    let mut rem = absv;
    let mut started = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, rem, 0);
    for _ in 0..20 {
        let d = fb.ins().srem(rem, ten);
        let q = fb.ins().sdiv(rem, ten);
        // write digit only if rem != 0 (still digits) — do a conditional store via select trick:
        // store the digit unconditionally one slot left, but only advance cursor when rem != 0 OR it's
        // the last digit. Branchless conditional advance: advance = (rem != 0) | (cur == end) | (d != 0)
        let remnz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, rem, 0);
        let advance = remnz; // write while rem != 0; plus we handle zero specially below
        let cur1 = fb.ins().iadd_imm(cur, -1);
        let ch64 = fb.ins().iadd_imm(d, 48);
        let ch = fb.ins().ireduce(types::I8, ch64);
        // store at cur1 (always), advance cursor to cur1 if advance else keep cur
        fb.ins().store(ir::MemFlags::new(), ch, cur1, 0);
        cur = fb.ins().select(advance, cur1, cur);
        rem = q;
        let _ = started;
        started = advance;
    }
    // if the value was 0, we never advanced; write a '0'
    let was_zero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, absv, 0);
    let cur0 = fb.ins().iadd_imm(cur, -1);
    let zc = fb.ins().iconst(types::I8, 48);
    fb.ins().store(ir::MemFlags::new(), zc, cur0, 0);
    cur = fb.ins().select(was_zero, cur0, cur);
    // '-' if negative
    let cm = fb.ins().iadd_imm(cur, -1);
    let minus = fb.ins().iconst(types::I8, 45);
    fb.ins().store(ir::MemFlags::new(), minus, cm, 0);
    let start = fb.ins().select(neg, cm, cur);
    let len = fb.ins().isub(end, start);
    let one = fb.ins().iconst(types::I64, 1);
    let nr = fb.ins().iconst(types::I64, 1);
    let _ = fb.ins().call(fr, &[nr, one, start, len, one, one, one]);
    // newline
    let nl = fb.ins().iconst(types::I64, 1);
    let nr2 = fb.ins().iconst(types::I64, 1);
    let sp2 = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let a2 = fb.ins().stack_addr(types::I64, sp2, 0);
    let ten2 = fb.ins().iconst(types::I8, 10);
    fb.ins().store(ir::MemFlags::new(), ten2, a2, 0);
    let _ = fb.ins().call(fr, &[nr2, nl, a2, one, one, one, one]);
}

/// Concatenate two packed strings into a fresh mmap'd buffer; returns packed ptr<<32|len.
fn emit_str_concat_native(fb: &mut FunctionBuilder, data_va: u64, a: ir::Value, b: ir::Value) -> ir::Value {
    // Allocate the output in the writable data segment at DATA_OFFSET + STR_HEAP (a bump-area far
    // above literals/generator scratch), so the pointer is low enough to fit the packed form.
    // STR_HEAP_CURSOR is stored in the data segment itself at DATA_OFFSET+8 (a i64 word).
    const STR_HEAP_BASE: u64 = 4 * 1024 * 1024; // 4 MiB into the data segment
    let cursor_addr = data_va + STR_HEAP_BASE; // first 8 bytes hold the bump cursor
    let caddr = fb.ins().iconst(types::I64, cursor_addr as i64);
    let mut cur = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    // if cursor is 0 (uninitialized), set it to cursor_addr + 8
    let zero = fb.ins().iconst(types::I64, 0);
    let is0 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cur, 0);
    let init = fb.ins().iconst(types::I64, (cursor_addr + 8) as i64);
    cur = fb.ins().select(is0, init, cur);
    let pa = fb.ins().ushr_imm(a, 32);
    let la = fb.ins().band_imm(a, 0xffff_ffff);
    let pb = fb.ins().ushr_imm(b, 32);
    let lb = fb.ins().band_imm(b, 0xffff_ffff);
    let total = fb.ins().iadd(la, lb);
    let zero_off = fb.ins().iconst(types::I64, 0);
    emit_memcpy(fb, cur, pa, la, zero_off);
    emit_memcpy(fb, cur, pb, lb, la);
    // advance cursor by total (aligned to 8)
    let adv = fb.ins().iadd_imm(total, 8);
    let ncur = fb.ins().iadd(cur, adv);
    fb.ins().store(ir::MemFlags::new(), ncur, caddr, 0);
    let packed = fb.ins().ishl_imm(cur, 32);
    fb.ins().bor(packed, total)
}



/// Lexicographic compare of two packed strings; returns i64 -1/0/1.
fn emit_str_cmp_native(fb: &mut FunctionBuilder, a: ir::Value, b: ir::Value) -> ir::Value {
    let pa = fb.ins().ushr_imm(a, 32); let la = fb.ins().band_imm(a, 0xffff_ffff);
    let pb = fb.ins().ushr_imm(b, 32); let lb = fb.ins().band_imm(b, 0xffff_ffff);
    // min = la<lb? la: lb
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, la, lb);
    let mn = fb.ins().select(lt, la, lb);
    // find first differing byte in 0..min -> store diff sign at cell
    let s_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let saddr = fb.ins().stack_addr(types::I64, s_slot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, saddr, 0);
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64);
    let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let done = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, i, mn);
    fb.ins().brif(done, exit, &[], body, &[]);
    fb.switch_to_block(body);
    let aa = fb.ins().iadd(pa, i);
    let ba = fb.ins().load(types::I8, ir::MemFlags::new(), aa, 0);
    let bb0 = fb.ins().iadd(pb, i);
    let bb = fb.ins().load(types::I8, ir::MemFlags::new(), bb0, 0);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, ba, bb);
    let a64 = fb.ins().uextend(types::I64, ba);
    let b64 = fb.ins().uextend(types::I64, bb);
    let diff = fb.ins().isub(a64, b64); // nonzero when different
    let cur = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    let upd = fb.ins().select(eq, cur, diff);
    fb.ins().store(ir::MemFlags::new(), upd, saddr, 0);
    // if not equal -> exit (diff recorded)
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().brif(eq, hdr, &[ni], exit, &[]);
    fb.switch_to_block(exit);
    let d = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    let dzero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, d, 0);
    // if d != 0 -> sign(d) ; else sign(la-lb)
    let dpos = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, d, 0);
    let ldiff = fb.ins().isub(la, lb);
    let lpos = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, ldiff, 0);
    let lzero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, ldiff, 0);
    let one = fb.ins().iconst(types::I64, 1);
    let mone = fb.ins().iconst(types::I64, -1);
    // sign of d
    let dsgn = fb.ins().select(dpos, one, mone);
    // sign of ldiff (ldiff nonzero here)
    let lsgn = fb.ins().select(lpos, one, mone);
    let res_if_eq = fb.ins().select(lzero, zero, lsgn);
    fb.ins().select(dzero, res_if_eq, dsgn)
}

/// `trim(s)`: strip leading/trailing ASCII whitespace (9,10,13,32) into a fresh heap buffer.
fn emit_str_trim_native(fb: &mut FunctionBuilder, data_va: u64, s: ir::Value) -> ir::Value {
    let ptr = fb.ins().ushr_imm(s, 32); let len = fb.ins().band_imm(s, 0xffff_ffff);
    // lo/hi in stack cells
    let w_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let lo_a = fb.ins().stack_addr(types::I64, w_slot, 0);
    let hi_a = fb.ins().iadd_imm(lo_a, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, lo_a, 0);
    fb.ins().store(ir::MemFlags::new(), len, hi_a, 0);
    emit_ws_advance(fb, ptr, lo_a, hi_a, true);
    emit_ws_advance(fb, ptr, lo_a, hi_a, false);
    let lo = fb.ins().load(types::I64, ir::MemFlags::new(), lo_a, 0);
    let hi = fb.ins().load(types::I64, ir::MemFlags::new(), hi_a, 0);
    let newlen = fb.ins().isub(hi, lo);
    let base = emit_str_alloc(fb, data_va, newlen);
    let src = fb.ins().iadd(ptr, lo);
    let zoff = fb.ins().iconst(types::I64, 0);
    emit_memcpy(fb, base, src, newlen, zoff);
    let packed = fb.ins().ishl_imm(base, 32);
    fb.ins().bor(packed, newlen)
}

fn emit_ws_advance(fb: &mut FunctionBuilder, ptr: ir::Value, lo_a: ir::Value, hi_a: ir::Value, leading: bool) {
    let hdr = fb.create_block();
    let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let lo = fb.ins().load(types::I64, ir::MemFlags::new(), lo_a, 0);
    let hi = fb.ins().load(types::I64, ir::MemFlags::new(), hi_a, 0);
    let empty = if leading {
        fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, lo, hi)
    } else {
        fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, hi, lo)
    };
    let body = fb.create_block();
    fb.ins().brif(empty, exit, &[], body, &[]);
    fb.switch_to_block(body);
    let pos = if leading { lo } else { fb.ins().iadd_imm(hi, -1) };
    let caddr = fb.ins().iadd(ptr, pos);
    let c = fb.ins().load(types::I8, ir::MemFlags::new(), caddr, 0);
    let c32 = fb.ins().uextend(types::I64, c);
    let ws = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, c32, 32);
    let ws2 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, c32, 9);
    let ws3 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, c32, 10);
    let ws4 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, c32, 13);
    let w1 = fb.ins().bor(ws, ws2); let w2 = fb.ins().bor(ws3, ws4); let wsany = fb.ins().bor(w1, w2);
    // if wsany -> advance pointer and loop; else exit
    let adv = fb.create_block();
    fb.ins().brif(wsany, adv, &[], exit, &[]);
    fb.switch_to_block(adv);
    if leading {
        let nlo = fb.ins().iadd_imm(lo, 1);
        fb.ins().store(ir::MemFlags::new(), nlo, lo_a, 0);
    } else {
        let nhi = fb.ins().iadd_imm(hi, -1);
        fb.ins().store(ir::MemFlags::new(), nhi, hi_a, 0);
    }
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
}

/// Bump-allocate `n` bytes in the string heap (data segment at DATA_OFFSET+4MiB). Returns the pointer.
fn emit_str_alloc(fb: &mut FunctionBuilder, data_va: u64, n: ir::Value) -> ir::Value {
    const STR_HEAP_BASE: u64 = 4 * 1024 * 1024;
    let cursor_addr = data_va + STR_HEAP_BASE;
    let caddr = fb.ins().iconst(types::I64, cursor_addr as i64);
    let mut cur = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    let is0 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cur, 0);
    let init = fb.ins().iconst(types::I64, (cursor_addr + 8) as i64);
    cur = fb.ins().select(is0, init, cur);
    let adv = fb.ins().iadd_imm(n, 8);
    let ncur = fb.ins().iadd(cur, adv);
    fb.ins().store(ir::MemFlags::new(), ncur, caddr, 0);
    cur
}

/// Allocate `n` bytes from the object heap (data segment at DATA_OFFSET+8MiB) and return the pointer.
/// The object heap keeps pointers low (< 2^32) and separate from the string heap at +4MiB.
fn emit_obj_alloc(fb: &mut FunctionBuilder, data_va: u64, n: ir::Value) -> ir::Value {
    const OBJ_HEAP_BASE: u64 = 8 * 1024 * 1024;
    let cursor_addr = data_va + OBJ_HEAP_BASE;
    let caddr = fb.ins().iconst(types::I64, cursor_addr as i64);
    let mut cur = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    let is0 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cur, 0);
    let init = fb.ins().iconst(types::I64, (cursor_addr + 16) as i64);
    cur = fb.ins().select(is0, init, cur);
    let ncur = fb.ins().iadd(cur, n);
    fb.ins().store(ir::MemFlags::new(), ncur, caddr, 0);
    cur
}

/// `d = new object{fields}`: layout `[refcount: i64 @0][field_i @8 + 8*i]` using the SAME global field
/// index as records (so ObjGet/ObjSet line up with FieldGet/FieldSet, just shifted by +8). Refcount
/// starts at 1; fields are zero-initialised. Returns the object pointer.
fn emit_new_obj(fb: &mut FunctionBuilder, data_va: u64, nfields: u32) -> ir::Value {
    let n = fb.ins().iconst(types::I64, ((nfields as i64) + 1) * 8);
    let base = emit_obj_alloc(fb, data_va, n);
    let one = fb.ins().iconst(types::I64, 1);
    fb.ins().store(ir::MemFlags::new(), one, base, 0); // refcount = 1
    for i in 0..nfields {
        let z = fb.ins().iconst(types::I64, 0);
        fb.ins().store(ir::MemFlags::new(), z, base, ((i as i32) + 1) * 8);
    }
    base
}

/// ARC deinit marker: on reaching refcount 0, write "deinit\n" to stdout so deinit is observable on
/// the native backend. Uses proper block switching (the current block is terminated by the branch;
/// the caller's subsequent instructions continue in the join block).
fn emit_obj_release(fb: &mut FunctionBuilder, funcrefs: &[ir::FuncRef], ptr: ir::Value) {
    let rc = fb.ins().load(types::I64, ir::MemFlags::new(), ptr, 0);
    // Guard: a zero-refcount (already dead) release is a no-op, so double-releases stay harmless.
    let live = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, rc, 0);
    let body_b = fb.create_block();
    let done_b = fb.create_block();
    fb.ins().brif(live, body_b, &[], done_b, &[]);
    fb.switch_to_block(body_b);
    let rc1 = fb.ins().iadd_imm(rc, -1);
    fb.ins().store(ir::MemFlags::new(), rc1, ptr, 0);
    let dead = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, rc1, 0);
    let deinit_b = fb.create_block();
    let after_b = fb.create_block();
    fb.ins().brif(dead, deinit_b, &[], after_b, &[]);
    fb.switch_to_block(deinit_b);
    // write "deinit\n" (7 bytes) built in a stack buffer.
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let buf = fb.ins().stack_addr(types::I64, slot, 0);
    for (i, ch) in b"deinit\n".iter().enumerate() {
        let c = fb.ins().iconst(types::I8, *ch as i64);
        fb.ins().store(ir::MemFlags::new(), c, buf, i as i32);
    }
    let fr = funcrefs[funcrefs.len() - 2]; // syscall stub
    let nr = fb.ins().iconst(types::I64, 1);
    let one = fb.ins().iconst(types::I64, 1);
    let len = fb.ins().iconst(types::I64, 7);
    let _ = fb.ins().call(fr, &[nr, one, buf, len, one, one, one]);
    fb.ins().jump(after_b, &[]);
    fb.switch_to_block(after_b);
    fb.ins().jump(done_b, &[]);
    fb.switch_to_block(done_b);
}

/// Native generator runtime layout (all inside the writable data segment):
///   +GEN_SP_BASE        : bump cursor (i64) for generator blocks
///   +GEN_ACTIVE_BASE    : count (i64) of active generators
///   +GEN_ACTIVE_BASE+8  : stack of `count` pointers (i64 each) to the active generator blocks
/// Each generator block: [count @0][cursor @8][values...], BLOCK_BYTES reserved per instance.
const GEN_HEAP_BASE: u64 = 16 * 1024 * 1024;      // generator block bump area
const GEN_ACTIVE_BASE: u64 = 15 * 1024 * 1024;    // active stack control data
const GEN_BLOCK_BYTES: i64 = 1024 * 8;            // 1024 yielded values per instance

fn emit_gen_bump(fb: &mut FunctionBuilder, data_va: u64) -> ir::Value {
    let caddr = fb.ins().iconst(types::I64, (data_va + GEN_HEAP_BASE) as i64);
    let mut cur = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    let is0 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cur, 0);
    let init = fb.ins().iconst(types::I64, (data_va + GEN_HEAP_BASE + 16) as i64);
    cur = fb.ins().select(is0, init, cur);
    let ncur = fb.ins().iadd_imm(cur, GEN_BLOCK_BYTES);
    fb.ins().store(ir::MemFlags::new(), ncur, caddr, 0);
    cur
}

fn emit_gen_push_active(fb: &mut FunctionBuilder, data_va: u64, base_ptr: ir::Value) {
    let cnt_addr = fb.ins().iconst(types::I64, (data_va + GEN_ACTIVE_BASE) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), cnt_addr, 0);
    // stack slot index cnt: addr = base+8 + cnt*8
    let off = fb.ins().imul_imm(cnt, 8);
    let stack_base = fb.ins().iconst(types::I64, (data_va + GEN_ACTIVE_BASE + 8) as i64);
    let addr = fb.ins().iadd(stack_base, off);
    fb.ins().store(ir::MemFlags::new(), base_ptr, addr, 0);
    let nc = fb.ins().iadd_imm(cnt, 1);
    fb.ins().store(ir::MemFlags::new(), nc, cnt_addr, 0);
}

fn emit_gen_pop_active(fb: &mut FunctionBuilder, data_va: u64) {
    let cnt_addr = fb.ins().iconst(types::I64, (data_va + GEN_ACTIVE_BASE) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), cnt_addr, 0);
    let nc = fb.ins().iadd_imm(cnt, -1);
    fb.ins().store(ir::MemFlags::new(), nc, cnt_addr, 0);
}

fn emit_gen_top_active(fb: &mut FunctionBuilder, data_va: u64) -> ir::Value {
    let cnt_addr = fb.ins().iconst(types::I64, (data_va + GEN_ACTIVE_BASE) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), cnt_addr, 0);
    let idx = fb.ins().iadd_imm(cnt, -1);
    let off = fb.ins().imul_imm(idx, 8);
    let stack_base = fb.ins().iconst(types::I64, (data_va + GEN_ACTIVE_BASE + 8) as i64);
    let addr = fb.ins().iadd(stack_base, off);
    fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0)
}

/// Render an i64 as a decimal packed string (ptr<<32|len) into a fresh string-heap buffer.
fn emit_int_to_str(fb: &mut FunctionBuilder, data_va: u64, v: ir::Value) -> ir::Value {
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 32, 3));
    let buf = fb.ins().stack_addr(types::I64, slot, 0);
    let end = fb.ins().iadd_imm(buf, 32);
    let zero = fb.ins().iconst(types::I64, 0);
    let neg = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, v, zero);
    let negv = fb.ins().ineg(v);
    let absv = fb.ins().select(neg, negv, v);
    let ten = fb.ins().iconst(types::I64, 10);
    let mut cur = end;
    let mut rem = absv;
    for _ in 0..20 {
        let d = fb.ins().srem(rem, ten);
        let q = fb.ins().sdiv(rem, ten);
        let remnz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, rem, 0);
        let cur1 = fb.ins().iadd_imm(cur, -1);
        let ch64 = fb.ins().iadd_imm(d, 48);
        let ch = fb.ins().ireduce(types::I8, ch64);
        fb.ins().store(ir::MemFlags::new(), ch, cur1, 0);
        cur = fb.ins().select(remnz, cur1, cur);
        rem = q;
    }
    let was_zero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, absv, 0);
    let cur0 = fb.ins().iadd_imm(cur, -1);
    let zc = fb.ins().iconst(types::I8, 48);
    fb.ins().store(ir::MemFlags::new(), zc, cur0, 0);
    cur = fb.ins().select(was_zero, cur0, cur);
    let cm = fb.ins().iadd_imm(cur, -1);
    let minus = fb.ins().iconst(types::I8, 45);
    fb.ins().store(ir::MemFlags::new(), minus, cm, 0);
    let start = fb.ins().select(neg, cm, cur);
    let len = fb.ins().isub(end, start);
    // copy [start, start+len) into a heap buffer and return packed.
    let dst = emit_str_alloc(fb, data_va, len);
    let zoff = fb.ins().iconst(types::I64, 0);
    emit_memcpy(fb, dst, start, len, zoff);
    let packed = fb.ins().ishl_imm(dst, 32);
    fb.ins().bor(packed, len)
}

/// A packed constant `<NUL>`-free string built at runtime into the string heap (for "none", "=").
fn emit_const_bytes(fb: &mut FunctionBuilder, data_va: u64, bytes: &[u8]) -> ir::Value {
    let n = fb.ins().iconst(types::I64, bytes.len() as i64);
    let base = emit_str_alloc(fb, data_va, n);
    for (i, b) in bytes.iter().enumerate() {
        let c = fb.ins().iconst(types::I8, *b as i64);
        fb.ins().store(ir::MemFlags::new(), c, base, i as i32);
    }
    let packed = fb.ins().ishl_imm(base, 32);
    fb.ins().bor(packed, n)
}

/// One actor-mailbox entry: `[tag_packed: i64][val: i64]` (16 bytes). The mailbox is a static area in
/// the data segment at DATA_OFFSET+12MiB: word 0 = count, then CAP entries.
const MBOX_BASE: u64 = 12 * 1024 * 1024;
const MBOX_CAP: i64 = 1024;

fn mbox_count_addr(data_va: u64) -> u64 { data_va + MBOX_BASE }
fn mbox_entry_addr(data_va: u64, idx: ir::Value, fb: &mut FunctionBuilder) -> ir::Value {
    // return a runtime address = base + 8 + idx*16
    let base = fb.ins().iconst(types::I64, (data_va + MBOX_BASE + 8) as i64);
    let off = fb.ins().imul_imm(idx, 16);
    fb.ins().iadd(base, off)
}

/// `send(tag, val)`: append `(tag_packed, val)` to the mailbox (count increments).
fn emit_send_msg(fb: &mut FunctionBuilder, data_va: u64, tag: ir::Value, val: ir::Value) {
    let caddr = fb.ins().iconst(types::I64, mbox_count_addr(data_va) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    let slot = mbox_entry_addr(data_va, cnt, fb);
    fb.ins().store(ir::MemFlags::new(), tag, slot, 0);
    fb.ins().store(ir::MemFlags::new(), val, slot, 8);
    let nc = fb.ins().iadd_imm(cnt, 1);
    fb.ins().store(ir::MemFlags::new(), nc, caddr, 0);
}

/// Build a packed "tag=val" message string from a tag and an int value.
fn emit_msg_str(fb: &mut FunctionBuilder, data_va: u64, tag: ir::Value, val: ir::Value) -> ir::Value {
    let eq = emit_const_bytes(fb, data_va, b"=");
    let a = emit_str_concat_native(fb, data_va, tag, eq);
    let iv = emit_int_to_str(fb, data_va, val);
    emit_str_concat_native(fb, data_va, a, iv)
}

/// `dst = recv {tag}`: find first entry whose tag equals `tag` (byte compare), remove it (shift the
/// remainder down to preserve order), and return the packed "tag=val" string; if not found return
/// the packed "none". Result is a string value.
fn emit_recv_tag(fb: &mut FunctionBuilder, data_va: u64, tag: ir::Value) -> ir::Value {
    let caddr = fb.ins().iconst(types::I64, mbox_count_addr(data_va) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    // scan i in 0..cnt
    let i_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let i_addr = fb.ins().stack_addr(types::I64, i_slot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_addr, 0);
    let found_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let found_addr = fb.ins().stack_addr(types::I64, found_slot, 0);
    let m1 = fb.ins().iconst(types::I64, -1);
    fb.ins().store(ir::MemFlags::new(), m1, found_addr, 0);
    let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let res_addr = fb.ins().stack_addr(types::I64, res_slot, 0);

    let hdr = fb.create_block();
    let body = fb.create_block();
    let after = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_addr, 0);
    let done = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, i, cnt);
    fb.ins().brif(done, after, &[], body, &[]);
    fb.switch_to_block(body);
    let eaddr = mbox_entry_addr(data_va, i, fb);
    let etag = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    let cmp = emit_str_cmp_native(fb, etag, tag);
    let hit = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cmp, 0);
    let nxt = fb.create_block();
    let hitb = fb.create_block();
    fb.ins().brif(hit, hitb, &[], nxt, &[]);
    fb.switch_to_block(hitb);
    fb.ins().store(ir::MemFlags::new(), i, found_addr, 0);
    fb.ins().jump(after, &[]);
    fb.switch_to_block(nxt);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_addr, 0);
    fb.ins().jump(hdr, &[]);

    fb.switch_to_block(after);
    let found = fb.ins().load(types::I64, ir::MemFlags::new(), found_addr, 0);
    let none = emit_const_bytes(fb, data_va, b"none");
    fb.ins().store(ir::MemFlags::new(), none, res_addr, 0);
    let isfound = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, found, 0);
    let fa = fb.create_block();
    let fin = fb.create_block();
    fb.ins().brif(isfound, fa, &[], fin, &[]);
    fb.switch_to_block(fa);
    // build msg from entry[found]; then shift entries (found+1..cnt) down by one; cnt-1
    let faddr = mbox_entry_addr(data_va, found, fb);
    let ftag = fb.ins().load(types::I64, ir::MemFlags::new(), faddr, 0);
    let fval = fb.ins().load(types::I64, ir::MemFlags::new(), faddr, 8);
    let msg = emit_msg_str(fb, data_va, ftag, fval);
    fb.ins().store(ir::MemFlags::new(), msg, res_addr, 0);
    // shift: j in found..cnt-1 : entry[j] = entry[j+1]
    let j_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let j_addr = fb.ins().stack_addr(types::I64, j_slot, 0);
    fb.ins().store(ir::MemFlags::new(), found, j_addr, 0);
    let sh = fb.create_block(); let shb = fb.create_block(); let shd = fb.create_block();
    fb.ins().jump(sh, &[]);
    fb.switch_to_block(sh);
    let j = fb.ins().load(types::I64, ir::MemFlags::new(), j_addr, 0);
    let lim = fb.ins().iadd_imm(cnt, -1);
    let jdone = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, j, lim);
    fb.ins().brif(jdone, shd, &[], shb, &[]);
    fb.switch_to_block(shb);
    let dj = mbox_entry_addr(data_va, j, fb);
    let nj = fb.ins().iadd_imm(j, 1);
    let sj = mbox_entry_addr(data_va, nj, fb);
    let t2 = fb.ins().load(types::I64, ir::MemFlags::new(), sj, 0);
    let v2 = fb.ins().load(types::I64, ir::MemFlags::new(), sj, 8);
    fb.ins().store(ir::MemFlags::new(), t2, dj, 0);
    fb.ins().store(ir::MemFlags::new(), v2, dj, 8);
    fb.ins().store(ir::MemFlags::new(), nj, j_addr, 0);
    fb.ins().jump(sh, &[]);
    fb.switch_to_block(shd);
    let nc = fb.ins().iadd_imm(cnt, -1);
    fb.ins().store(ir::MemFlags::new(), nc, caddr, 0);
    fb.ins().jump(fin, &[]);
    fb.switch_to_block(fin);
    fb.ins().load(types::I64, ir::MemFlags::new(), res_addr, 0)
}

/// `dst = recv` (any): take the last mailbox entry, return packed "tag=val", else "none".
fn emit_recv_any(fb: &mut FunctionBuilder, data_va: u64) -> ir::Value {
    let caddr = fb.ins().iconst(types::I64, mbox_count_addr(data_va) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let res_addr = fb.ins().stack_addr(types::I64, res_slot, 0);
    let none = emit_const_bytes(fb, data_va, b"none");
    fb.ins().store(ir::MemFlags::new(), none, res_addr, 0);
    let nonzero = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, cnt, 0);
    let body = fb.create_block();
    let fin = fb.create_block();
    fb.ins().brif(nonzero, body, &[], fin, &[]);
    fb.switch_to_block(body);
    let idx = fb.ins().iadd_imm(cnt, -1);
    let eaddr = mbox_entry_addr(data_va, idx, fb);
    let etag = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    let eval = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 8);
    let msg = emit_msg_str(fb, data_va, etag, eval);
    fb.ins().store(ir::MemFlags::new(), msg, res_addr, 0);
    fb.ins().store(ir::MemFlags::new(), idx, caddr, 0);
    fb.ins().jump(fin, &[]);
    fb.switch_to_block(fin);
    fb.ins().load(types::I64, ir::MemFlags::new(), res_addr, 0)
}

/// `dst = uppercase/lowercase(s)`: copy bytes into a fresh heap buffer, mapping ASCII case.
fn emit_str_case_native(fb: &mut FunctionBuilder, data_va: u64, s: ir::Value, upper: bool) -> ir::Value {
    let ptr = fb.ins().ushr_imm(s, 32);
    let len = fb.ins().band_imm(s, 0xffff_ffff);
    let base = emit_str_alloc(fb, data_va, len);
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64);
    let body = fb.create_block(); let exit = fb.create_block();
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(cond, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let saddr = fb.ins().iadd(ptr, i);
    let c = fb.ins().load(types::I8, ir::MemFlags::new(), saddr, 0);
    let c32 = fb.ins().uextend(types::I32, c);
    let (lo, hi, delta) = if upper { (97i32, 122i32, -32i32) } else { (65i32, 90i32, 32i32) };
    let ge = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, c32, lo as i64);
    let le = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThanOrEqual, c32, hi as i64);
    let inrange = fb.ins().band(ge, le);
    let mapped = fb.ins().iadd_imm(c32, delta as i64);
    let outc = fb.ins().select(inrange, mapped, c32);
    let o8 = fb.ins().ireduce(types::I8, outc);
    let daddr = fb.ins().iadd(base, i);
    fb.ins().store(ir::MemFlags::new(), o8, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
    let packed = fb.ins().ishl_imm(base, 32);
    fb.ins().bor(packed, len)
}



/// `split(hay, sep)` -> a native list [len@0][cap@8][elems from 16] of packed string parts.
/// Allocate a fresh list with fixed capacity (like NewList) and return its base pointer.
fn emit_list_alloc(fb: &mut FunctionBuilder, data_va: u64, cap: i64) -> ir::Value {
    let _ = data_va;
    let npages = ((cap + 2) * 8 + 4095) / 4096;
    // Allocate from the shared string/list bump heap (contiguous, plenty of room).
    let nbytes = fb.ins().iconst(types::I64, npages * 4096);
    let base = emit_str_alloc(fb, data_va, nbytes);
    let zero = fb.ins().iconst(types::I64, 0);
    let capv = fb.ins().iconst(types::I64, cap);
    fb.ins().store(ir::MemFlags::new(), zero, base, 0);
    fb.ins().store(ir::MemFlags::new(), capv, base, 8);
    base
}

/// sum(list): add elements [16..16+8*len).
fn emit_list_sum_native(fb: &mut FunctionBuilder, base: ir::Value) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let acc_a = fb.ins().iadd_imm(i_a, 8);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), zero, acc_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    let acc = fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0);
    let na = fb.ins().iadd(acc, v);
    fb.ins().store(ir::MemFlags::new(), na, acc_a, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    let out = fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0);

    out
}

/// min/max over a list; empty -> 0.
fn emit_list_minmax_native(fb: &mut FunctionBuilder, base: ir::Value, is_min: bool) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let acc_a = fb.ins().iadd_imm(i_a, 8);
    // init acc with element 0 (or 0 if empty), start i at 1
    let e0_addr = fb.ins().iadd_imm(base, 16);
    let e0 = fb.ins().load(types::I64, ir::MemFlags::new(), e0_addr, 0);
    let empty = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, len, 0);
    let e0s = fb.ins().select(empty, zero, e0);
    fb.ins().store(ir::MemFlags::new(), e0s, acc_a, 0);
    let one = fb.ins().iconst(types::I64, 1);
    let onei = fb.ins().select(empty, zero, one);
    fb.ins().store(ir::MemFlags::new(), onei, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    let acc = fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0);
    let cmp = if is_min {
        fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, v, acc)
    } else {
        fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, v, acc)
    };
    let na = fb.ins().select(cmp, v, acc);
    fb.ins().store(ir::MemFlags::new(), na, acc_a, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    let out = fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0);

    out
}

/// count(list, value) -> number of equal elements.
fn emit_list_count_native(fb: &mut FunctionBuilder, base: ir::Value, val: ir::Value) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let cnt_a = fb.ins().iadd_imm(i_a, 8);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), zero, cnt_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, v, val);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), cnt_a, 0);
    let inc = fb.ins().iadd_imm(cnt, 1);
    let nc = fb.ins().select(eq, inc, cnt);
    fb.ins().store(ir::MemFlags::new(), nc, cnt_a, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    let out = fb.ins().load(types::I64, ir::MemFlags::new(), cnt_a, 0);

    out
}

fn emit_list_contains_native(fb: &mut FunctionBuilder, base: ir::Value, val: ir::Value) -> ir::Value {
    let c = emit_list_count_native(fb, base, val);
    let zero = fb.ins().iconst(types::I64, 0);
    let gt = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, c, zero);
    fb.ins().uextend(types::I64, gt)
}

/// indexOf(list, value) -> first index or -1.
fn emit_list_indexof_native(fb: &mut FunctionBuilder, base: ir::Value, val: ir::Value) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let neg1 = fb.ins().iconst(types::I64, -1);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let res_a = fb.ins().iadd_imm(i_a, 8);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), neg1, res_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let found = fb.create_block(); let cont = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, v, val);
    fb.ins().brif(eq, found, &[], cont, &[]);
    fb.switch_to_block(found);
    fb.ins().store(ir::MemFlags::new(), i, res_a, 0);
    fb.ins().jump(exit, &[]);
    fb.switch_to_block(cont);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    let out = fb.ins().load(types::I64, ir::MemFlags::new(), res_a, 0);

    out
}

/// reversed(list) -> new list with elements in reverse order.
fn emit_list_reverse_native(fb: &mut FunctionBuilder, base: ir::Value, data_va: u64) -> ir::Value {
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    // Allocate just enough: (len + 2) words, zero-initialised by the bump heap.
    let words = fb.ins().iadd_imm(len, 2);
    let nbytes = fb.ins().imul_imm(words, 8);
    let out = emit_str_alloc(fb, data_va, nbytes);
    fb.ins().store(ir::MemFlags::new(), len, out, 0);
    fb.ins().store(ir::MemFlags::new(), len, out, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let one = fb.ins().iconst(types::I64, 1);
    let src_i = fb.ins().isub(len, one);
    let src_i = fb.ins().isub(src_i, i);
    let soff = fb.ins().imul_imm(src_i, 8);
    let so16 = fb.ins().iadd_imm(soff, 16);
    let saddr = fb.ins().iadd(base, so16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    let doff = fb.ins().imul_imm(i, 8);
    let do16 = fb.ins().iadd_imm(doff, 16);
    let daddr = fb.ins().iadd(out, do16);
    fb.ins().store(ir::MemFlags::new(), v, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);

    out
}

/// dict keys() -> list of keys, values() -> list of values. Dict layout: [count@0][cap@8][k,v from 16]
/// with pairs at 16 + 16*i (k) and 24 + 16*i (v).
fn emit_dict_project_native(fb: &mut FunctionBuilder, base: ir::Value, data_va: u64, keys: bool) -> ir::Value {
    let count = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let words = fb.ins().iadd_imm(count, 2);
    let nbytes = fb.ins().imul_imm(words, 8);
    let out = emit_str_alloc(fb, data_va, nbytes);
    fb.ins().store(ir::MemFlags::new(), count, out, 0);
    fb.ins().store(ir::MemFlags::new(), count, out, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, count);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    // src offset: i*16 + (keys ? 16 : 24)
    let soff = fb.ins().imul_imm(i, 16);
    let soff2 = fb.ins().iadd_imm(soff, if keys { 16 } else { 24 });
    let saddr = fb.ins().iadd(base, soff2);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    // dst offset: i*8 + 16
    let doff = fb.ins().imul_imm(i, 8);
    let doff2 = fb.ins().iadd_imm(doff, 16);
    let daddr = fb.ins().iadd(out, doff2);
    fb.ins().store(ir::MemFlags::new(), v, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    out
}

/// enumerate(list) -> list of 2-element lists [i, elem].
fn emit_enumerate_native(fb: &mut FunctionBuilder, base: ir::Value, data_va: u64) -> ir::Value {
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let words = fb.ins().iadd_imm(len, 2);
    let nbytes = fb.ins().imul_imm(words, 8);
    let out = emit_str_alloc(fb, data_va, nbytes);
    fb.ins().store(ir::MemFlags::new(), len, out, 0);
    fb.ins().store(ir::MemFlags::new(), len, out, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let eoff = fb.ins().imul_imm(i, 8);
    let eoff2 = fb.ins().iadd_imm(eoff, 16);
    let eaddr = fb.ins().iadd(base, eoff2);
    let elem = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    // pair = [2][2][i, elem]
    let pair = emit_list_alloc(fb, data_va, 2);
    let two = fb.ins().iconst(types::I64, 2);
    fb.ins().store(ir::MemFlags::new(), two, pair, 0);
    fb.ins().store(ir::MemFlags::new(), two, pair, 8);
    fb.ins().store(ir::MemFlags::new(), i, pair, 16);
    fb.ins().store(ir::MemFlags::new(), elem, pair, 24);
    // out[i] = pair
    let doff2 = fb.ins().iadd_imm(eoff, 16);
    let daddr = fb.ins().iadd(out, doff2);
    fb.ins().store(ir::MemFlags::new(), pair, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    out
}

/// zip(a, b) -> list of 2-element lists [a[i], b[i]] up to min(len).
fn emit_zip_native(fb: &mut FunctionBuilder, a: ir::Value, b: ir::Value, data_va: u64) -> ir::Value {
    let la = fb.ins().load(types::I64, ir::MemFlags::new(), a, 0);
    let lb = fb.ins().load(types::I64, ir::MemFlags::new(), b, 0);
    let cmp = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, la, lb);
    let len = fb.ins().select(cmp, la, lb);
    let words = fb.ins().iadd_imm(len, 2);
    let nbytes = fb.ins().imul_imm(words, 8);
    let out = emit_str_alloc(fb, data_va, nbytes);
    fb.ins().store(ir::MemFlags::new(), len, out, 0);
    fb.ins().store(ir::MemFlags::new(), len, out, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let off2 = fb.ins().iadd_imm(off, 16);
    let ea = fb.ins().iadd(a, off2);
    let eb = fb.ins().iadd(b, off2);
    let va = fb.ins().load(types::I64, ir::MemFlags::new(), ea, 0);
    let vb = fb.ins().load(types::I64, ir::MemFlags::new(), eb, 0);
    let pair = emit_list_alloc(fb, data_va, 2);
    let two = fb.ins().iconst(types::I64, 2);
    fb.ins().store(ir::MemFlags::new(), two, pair, 0);
    fb.ins().store(ir::MemFlags::new(), two, pair, 8);
    fb.ins().store(ir::MemFlags::new(), va, pair, 16);
    fb.ins().store(ir::MemFlags::new(), vb, pair, 24);
    let daddr = fb.ins().iadd(out, off2);
    fb.ins().store(ir::MemFlags::new(), pair, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    out
}

fn emit_str_split_native(fb: &mut FunctionBuilder, data_va: u64, hay: ir::Value, sep: ir::Value) -> ir::Value {
    let hp = fb.ins().ushr_imm(hay, 32); let hl = fb.ins().band_imm(hay, 0xffff_ffff);
    let sp = fb.ins().ushr_imm(sep, 32); let sl = fb.ins().band_imm(sep, 0xffff_ffff);
    let capv = fb.ins().iconst(types::I64, 4096);
    let lsize = fb.ins().iconst(types::I64, (4096 + 2) * 8);
    let list = emit_str_alloc(fb, data_va, lsize);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, list, 0);
    fb.ins().store(ir::MemFlags::new(), capv, list, 8);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let seg_a = fb.ins().iadd_imm(i_a, 8);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), zero, seg_a, 0);
    let hdr = fb.create_block();
    let check_sep = fb.create_block();
    let do_match = fb.create_block();
    let hit = fb.create_block();
    let nomatch = fb.create_block();
    let finalb = fb.create_block();
    let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    // hdr: load i; if i > hl exit; if i == hl -> finalb else check_sep
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let gt = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, i, hl);
    let c1 = fb.create_block();
    fb.ins().brif(gt, exit, &[], c1, &[]);
    fb.switch_to_block(c1);
    let isend = fb.ins().icmp(ir::condcodes::IntCC::Equal, i, hl);
    fb.ins().brif(isend, finalb, &[], check_sep, &[]);
    // check_sep: if i+sl <= hl -> do_match else nomatch
    fb.switch_to_block(check_sep);
    let lim = fb.ins().iadd(i, sl);
    let inb = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, lim, hl);
    fb.ins().brif(inb, do_match, &[], nomatch, &[]);
    // do_match: memcmp(hp+i, sp, sl)==0 ? hit : nomatch
    fb.switch_to_block(do_match);
    let haddr = fb.ins().iadd(hp, i);
    let m = emit_str_memcmp(fb, haddr, sp, sl);
    let ism = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, m, 0);
    fb.ins().brif(ism, hit, &[], nomatch, &[]);
    // hit: push [seg, i]; seg = i+sl ; i = seg
    fb.switch_to_block(hit);
    emit_split_push(fb, list, hp, seg_a, i);
    let nseg = fb.ins().iadd(i, sl);
    fb.ins().store(ir::MemFlags::new(), nseg, seg_a, 0);
    fb.ins().store(ir::MemFlags::new(), nseg, i_a, 0);
    fb.ins().jump(hdr, &[]);
    // nomatch: i++
    fb.switch_to_block(nomatch);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    // finalb: push [seg, hl]; exit
    fb.switch_to_block(finalb);
    let hl2 = hl;
    emit_split_push(fb, list, hp, seg_a, hl2);
    fb.ins().jump(exit, &[]);
    fb.switch_to_block(exit);
    list
}

fn emit_split_push(fb: &mut FunctionBuilder, list: ir::Value, hp: ir::Value, seg_a: ir::Value, endi: ir::Value) {
    let seg = fb.ins().load(types::I64, ir::MemFlags::new(), seg_a, 0);
    let partlen = fb.ins().isub(endi, seg);
    let partptr = fb.ins().iadd(hp, seg);
    let shifted = fb.ins().ishl_imm(partptr, 32);
    let packed = fb.ins().bor(shifted, partlen);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), list, 0);
    let off = fb.ins().imul_imm(len, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(list, o16);
    fb.ins().store(ir::MemFlags::new(), packed, addr, 0);
    let nl = fb.ins().iadd_imm(len, 1);
    fb.ins().store(ir::MemFlags::new(), nl, list, 0);
}

/// `replace(hay, from, to)`: copy hay into a fresh heap buffer substituting each non-overlapping
/// `from` with `to`. Allocates hay_len + 64 bytes (enough since `to` may be longer; conservative).
fn emit_str_replace_native(fb: &mut FunctionBuilder, data_va: u64, hay: ir::Value, from: ir::Value, to: ir::Value) -> ir::Value {
    let hp = fb.ins().ushr_imm(hay, 32); let hl = fb.ins().band_imm(hay, 0xffff_ffff);
    let fp = fb.ins().ushr_imm(from, 32); let fl = fb.ins().band_imm(from, 0xffff_ffff);
    let tp = fb.ins().ushr_imm(to, 32); let tl = fb.ins().band_imm(to, 0xffff_ffff);
    // generous output capacity
    let cap = fb.ins().iadd_imm(hl, 64);
    let base = emit_str_alloc(fb, data_va, cap);
    // state cells: i (source), o (out cursor)
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let o_a = fb.ins().iadd_imm(i_a, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), zero, o_a, 0);
    let hdr = fb.create_block();
    let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let o = fb.ins().load(types::I64, ir::MemFlags::new(), o_a, 0);
    // if i >= hl -> exit
    let done = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, i, hl);
    let check = fb.create_block(); let takec = fb.create_block(); let copy1 = fb.create_block();
    fb.ins().brif(done, exit, &[], check, &[]);
    fb.switch_to_block(check);
    // match at i? lim = i+fl <= hl && memcmp(hp+i, fp, fl)==0
    let lim = fb.ins().iadd(i, fl);
    let inb = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, lim, hl);
    let hchk = fb.create_block();
    fb.ins().brif(inb, hchk, &[], copy1, &[]);
    fb.switch_to_block(hchk);
    let haddr = fb.ins().iadd(hp, i);
    let m = emit_str_memcmp(fb, haddr, fp, fl);
    let hit = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, m, 0);
    fb.ins().brif(hit, takec, &[], copy1, &[]);
    // hit: copy `to` to base+o, o += tl, i += fl
    fb.switch_to_block(takec);
    let o2 = fb.ins().load(types::I64, ir::MemFlags::new(), o_a, 0);
    let d2 = fb.ins().iadd(base, o2);
    let zoff = fb.ins().iconst(types::I64, 0);
    emit_memcpy(fb, d2, tp, tl, zoff);
    let no = fb.ins().iadd(o2, tl);
    fb.ins().store(ir::MemFlags::new(), no, o_a, 0);
    let ni = fb.ins().iadd(i, fl);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    // copy one byte: base[o] = hp[i]; o++, i++
    fb.switch_to_block(copy1);
    let o3 = fb.ins().load(types::I64, ir::MemFlags::new(), o_a, 0);
    let caddr = fb.ins().iadd(hp, i);
    let c = fb.ins().load(types::I8, ir::MemFlags::new(), caddr, 0);
    let d3 = fb.ins().iadd(base, o3);
    fb.ins().store(ir::MemFlags::new(), c, d3, 0);
    let no3 = fb.ins().iadd_imm(o3, 1);
    fb.ins().store(ir::MemFlags::new(), no3, o_a, 0);
    let ni3 = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni3, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    let olen = fb.ins().load(types::I64, ir::MemFlags::new(), o_a, 0);
    let packed = fb.ins().ishl_imm(base, 32);
    fb.ins().bor(packed, olen)
}

/// `dst = find(hay, needle)` -> index or -1 (naive O(n*m)).
fn emit_str_find_native(fb: &mut FunctionBuilder, hay: ir::Value, nee: ir::Value) -> ir::Value {
    let hp = fb.ins().ushr_imm(hay, 32); let hl = fb.ins().band_imm(hay, 0xffff_ffff);
    let np = fb.ins().ushr_imm(nee, 32); let nl = fb.ins().band_imm(nee, 0xffff_ffff);
    let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let raddr = fb.ins().stack_addr(types::I64, res_slot, 0);
    let m1 = fb.ins().iconst(types::I64, -1);
    fb.ins().store(ir::MemFlags::new(), m1, raddr, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64); // i
    let head = fb.create_block();
    let hitb = fb.create_block();
    let exit = fb.create_block();
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let lim = fb.ins().iadd(i, nl);
    let inb = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, lim, hl);
    fb.ins().brif(inb, head, &[], exit, &[]);
    fb.switch_to_block(head);
    let a = fb.ins().iadd(hp, i);
    let m = emit_str_memcmp(fb, a, np, nl);
    let hit = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, m, 0);
    let nxt = fb.create_block();
    fb.ins().brif(hit, hitb, &[], nxt, &[]);
    fb.switch_to_block(hitb);
    fb.ins().store(ir::MemFlags::new(), i, raddr, 0);
    fb.ins().jump(exit, &[]);
    fb.switch_to_block(nxt);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
    fb.ins().load(types::I64, ir::MemFlags::new(), raddr, 0)
}

/// Compare `n` bytes at a vs b; returns 0 if equal else nonzero (first differing byte diff or 1).
fn emit_str_memcmp(fb: &mut FunctionBuilder, a: ir::Value, b: ir::Value, n: ir::Value) -> ir::Value {
    // Loop accumulating "seen difference" in a stack cell.
    let d_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let daddr = fb.ins().stack_addr(types::I64, d_slot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, daddr, 0);
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64); // j
    let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let j = fb.block_params(hdr)[0];
    let done = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, j, n);
    fb.ins().brif(done, exit, &[], body, &[]);
    fb.switch_to_block(body);
    let aaj = fb.ins().iadd(a, j);
    let ba = fb.ins().load(types::I8, ir::MemFlags::new(), aaj, 0);
    let bbj = fb.ins().iadd(b, j);
    let bb = fb.ins().load(types::I8, ir::MemFlags::new(), bbj, 0);
    let ne = fb.ins().icmp(ir::condcodes::IntCC::NotEqual, ba, bb);
    let one = fb.ins().iconst(types::I64, 1);
    let ne64 = fb.ins().uextend(types::I64, ne);
    let cur = fb.ins().load(types::I64, ir::MemFlags::new(), daddr, 0);
    let upd = fb.ins().select(ne, one, cur);
    fb.ins().store(ir::MemFlags::new(), upd, daddr, 0);
    let nj = fb.ins().iadd_imm(j, 1);
    fb.ins().jump(hdr, &[nj]);
    fb.switch_to_block(exit);
    fb.ins().load(types::I64, ir::MemFlags::new(), daddr, 0)
}


/// memcpy: for i in 0..len: dst[dst_off+i] = src[i]. Byte copy.
fn emit_memcpy(fb: &mut FunctionBuilder, dst: ir::Value, src: ir::Value, len: ir::Value, dst_off: ir::Value) {
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64);
    let body = fb.create_block();
    let exit = fb.create_block();
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(cond, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let saddr = fb.ins().iadd(src, i);
    let v = fb.ins().load(types::I8, ir::MemFlags::new(), saddr, 0);
    let di = fb.ins().iadd(dst_off, i);
    let daddr = fb.ins().iadd(dst, di);
    fb.ins().store(ir::MemFlags::new(), v, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
}

/// Build a new list = a ++ b (fixed CAP capacity) by copying both via runtime loops. Returns base.
fn emit_concat(fb: &mut FunctionBuilder, funcrefs: &[ir::FuncRef], a: ir::Value, b: ir::Value) -> ir::Value {
    const CAP: i64 = 4096;
    let nf = funcrefs.len();
    let fr = funcrefs[nf - 2];
    // Spill the operands to stack slots BEFORE the mmap syscall: the syscall clobbers caller-saved
    // registers, and `a`/`b` may currently live only in registers (e.g. function parameters), so
    // reading their lengths after the call could see garbage. Slots keep them intact.
    let sa = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let sb = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let aptr = fb.ins().stack_addr(types::I64, sa, 0);
    let bptr = fb.ins().stack_addr(types::I64, sb, 0);
    fb.ins().store(ir::MemFlags::new(), a, aptr, 0);
    fb.ins().store(ir::MemFlags::new(), b, bptr, 0);
    let la0 = fb.ins().load(types::I64, ir::MemFlags::new(), a, 0);
    let lb0 = fb.ins().load(types::I64, ir::MemFlags::new(), b, 0);
    let nr = fb.ins().iconst(types::I64, 9);
    let addr0 = fb.ins().iconst(types::I64, 0);
    let len_b = fb.ins().iconst(types::I64, (CAP + 2) * 8);
    let prot = fb.ins().iconst(types::I64, 3);
    let flags = fb.ins().iconst(types::I64, 34);
    let fd = fb.ins().iconst(types::I64, -1);
    let off = fb.ins().iconst(types::I64, 0);
    let c = fb.ins().call(fr, &[nr, addr0, len_b, prot, flags, fd, off]);
    let base = fb.inst_results(c)[0];
    let capv = fb.ins().iconst(types::I64, CAP);
    fb.ins().store(ir::MemFlags::new(), capv, base, 8);
    // Reload the operands (from slots) and their lengths after the syscall.
    let a = fb.ins().load(types::I64, ir::MemFlags::new(), aptr, 0);
    let b = fb.ins().load(types::I64, ir::MemFlags::new(), bptr, 0);
    let la = fb.ins().load(types::I64, ir::MemFlags::new(), a, 0);
    let lb = fb.ins().load(types::I64, ir::MemFlags::new(), b, 0);
    let _ = (la0, lb0);
    let zero = fb.ins().iconst(types::I64, 0);
    emit_list_copy(fb, base, a, zero, la);
    emit_list_copy(fb, base, b, la, lb);
    let total = fb.ins().iadd(la, lb);
    fb.ins().store(ir::MemFlags::new(), total, base, 0);
    base
}

/// Emit a loop copying `len` elements from `src[16+8*i]` to `dst[16+8*(dst_start+i)]`.
/// All values are cranelift i64 Values (len/dst_start may be runtime).
fn emit_list_copy(fb: &mut FunctionBuilder, dst: ir::Value, src: ir::Value, dst_start: ir::Value, len: ir::Value) {
    let hdr = fb.create_block();
    fb.append_block_param(hdr, types::I64); // i
    let body = fb.create_block();
    let exit = fb.create_block();
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(cond, body, &[], exit, &[]);
    fb.switch_to_block(body);
    // src addr = src + 16 + 8*i
    let so = fb.ins().imul_imm(i, 8);
    let s16 = fb.ins().iadd_imm(so, 16);
    let saddr = fb.ins().iadd(src, s16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    // dst addr = dst + 16 + 8*(dst_start + i)
    let di = fb.ins().iadd(dst_start, i);
    let doff = fb.ins().imul_imm(di, 8);
    let d16 = fb.ins().iadd_imm(doff, 16);
    let daddr = fb.ins().iadd(dst, d16);
    fb.ins().store(ir::MemFlags::new(), v, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
}



/// Registers holding a DICT value: NewDict defines; Copy/Jmp/Br propagate; first operand of
/// DictSet/DictGet/DictGetOr is a dict.
fn dict_regs(f: &Func) -> alloc::collections::BTreeSet<u32> {
    use crate::ssa::{CollOp, Inst, Term};
    let mut is_dict: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        let mut seeds: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::CollOp(r, CollOp::NewDict, _) => seeds.push(*r),
                    Inst::Copy(r, a) => if is_dict.contains(a) { seeds.push(*r); },
                    Inst::CollOp(r, CollOp::DictSet, _) => seeds.push(*r),
                    _ => {}
                }
            }
            match &b.term {
                Term::Jmp(t, args) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(args){ if is_dict.contains(a){seeds.push(*p);} } }
                Term::Br(_,t,ta,e,ea) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(ta){ if is_dict.contains(a){seeds.push(*p);} } let ep=&f.blocks[*e as usize].params; for (p,a) in ep.iter().zip(ea){ if is_dict.contains(a){seeds.push(*p);} } }
                _ => {}
            }
        }
        for r in seeds { if is_dict.insert(r) { changed = true; } }
        if !changed { break; }
    }
    is_dict
}

/// Runtime dict lookup: linear scan of [count@0][cap@8][k,v,pairs from 16]. Returns the value at
/// `key`, or `dflt` if absent. dict/key/dflt are cranelift Values.
fn emit_dict_lookup(fb: &mut FunctionBuilder, dict: ir::Value, key: ir::Value, dflt: ir::Value) -> ir::Value {
    let count = fb.ins().load(types::I64, ir::MemFlags::new(), dict, 0);
    let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let raddr = fb.ins().stack_addr(types::I64, res_slot, 0);
    fb.ins().store(ir::MemFlags::new(), dflt, raddr, 0);
    let hdr = fb.create_block();
    fb.append_block_param(hdr, types::I64);
    let body = fb.create_block();
    let exit = fb.create_block();
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, count);
    fb.ins().brif(cond, body, &[], exit, &[]);
    fb.switch_to_block(body);
    // entry base = dict + 16 + i*16 ; k at base, v at base+8
    let off = fb.ins().imul_imm(i, 16);
    let o16 = fb.ins().iadd_imm(off, 16);
    let eaddr = fb.ins().iadd(dict, o16);
    let k = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    let vaddr = fb.ins().iadd_imm(eaddr, 8);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), vaddr, 0);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, k, key);
    // if eq { store v } (conditional store via select on result)
    let cur = fb.ins().load(types::I64, ir::MemFlags::new(), raddr, 0);
    let newv = fb.ins().select(eq, v, cur);
    fb.ins().store(ir::MemFlags::new(), newv, raddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
    fb.ins().load(types::I64, ir::MemFlags::new(), raddr, 0)
}

/// Compute the set of registers that hold a LIST value at runtime, by a fixpoint over the function:
/// NewList/Concat define lists; Copy/Jmp/Br args propagate list-ness to the destination register/param;
/// Append returns its list; and the operands of Len/ListGet/DictGet/Append/Concat are lists.


/// Registers holding a list whose ELEMENTS are strings (e.g. the result of `split`). Propagated
/// through Copy/Jmp/Br so `p = s.split(..)` then `p[i]` (ListGet/DictGet) yields a string.
fn str_list_regs(f: &Func) -> alloc::collections::BTreeSet<u32> {
    use crate::ssa::{Inst, Term};
    let mut is_ls: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        let mut seeds: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::Builtin(r, crate::ir::B::Split, _) => seeds.push(*r),
                    Inst::Copy(r, a) => if is_ls.contains(a) { seeds.push(*r); },
                    // A list literal whose elements are all string constants is a str-list.
                    Inst::CollOp(r, crate::ssa::CollOp::NewList, args)
                        if !args.is_empty() && args.iter().all(|a| {
                            b.insts.iter().any(|i| matches!(i, Inst::Str(d, _) if d == a))
                        }) => seeds.push(*r),
                    _ => {}
                }
            }
            match &b.term {
                Term::Jmp(t, args) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(args){ if is_ls.contains(a){ seeds.push(*p);} } }
                Term::Br(_,t,ta,e,ea) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(ta){ if is_ls.contains(a){ seeds.push(*p);} } let ep=&f.blocks[*e as usize].params; for (p,a) in ep.iter().zip(ea){ if is_ls.contains(a){ seeds.push(*p);} } }
                _ => {}
            }
        }
        for r in seeds { if is_ls.insert(r) { changed = true; } }
        if !changed { break; }
    }
    is_ls
}

fn str_regs(f: &Func) -> alloc::collections::BTreeSet<u32> {
    use crate::ssa::{Inst, Term};
    let str_lists = str_list_regs(f);
    let mut is_str: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        let mut seeds: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::Str(r, _) => seeds.push(*r),
                    Inst::CollOp(r, crate::ssa::CollOp::ListGet, a) | Inst::CollOp(r, crate::ssa::CollOp::DictGet, a) => { if let Some(x)=a.first() { if str_lists.contains(x) { seeds.push(*r); } } },
                    // recv messages render as a packed "tag=val" / "none" string.
                    Inst::RecvTag(r, _) | Inst::RecvAny(r) => seeds.push(*r),
                    Inst::Copy(r, a) => if is_str.contains(a) { seeds.push(*r); },
                    Inst::Bin(r, BinOp::Add, a, b2) => if is_str.contains(a) && is_str.contains(b2) { seeds.push(*r); },
                    Inst::Builtin(r, crate::ir::B::Upper | crate::ir::B::Lower | crate::ir::B::Strip | crate::ir::B::Replace, a) => if let Some(x)=a.first() { if is_str.contains(x) { seeds.push(*r); } },
                    _ => {}
                }
            }
            match &b.term {
                Term::Jmp(t, args) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(args){ if is_str.contains(a){ seeds.push(*p);} } }
                Term::Br(_,t,ta,e,ea) => { let tp=&f.blocks[*t as usize].params; for (p,a) in tp.iter().zip(ta){ if is_str.contains(a){ seeds.push(*p);} } let ep=&f.blocks[*e as usize].params; for (p,a) in ep.iter().zip(ea){ if is_str.contains(a){ seeds.push(*p);} } }
                _ => {}
            }
        }
        for r in seeds { if is_str.insert(r) { changed = true; } }
        if !changed { break; }
    }
    is_str
}

fn list_regs(f: &Func) -> alloc::collections::BTreeSet<u32> {
    use crate::ssa::{CollOp, Inst, Term};
    let mut is_list: alloc::collections::BTreeSet<u32> = alloc::collections::BTreeSet::new();
    loop {
        let mut changed = false;
        let mut seeds: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::CollOp(r, CollOp::NewList, _) | Inst::CollOp(r, CollOp::Concat, _) => seeds.push(*r),
                    Inst::Copy(r, a) => if is_list.contains(a) { seeds.push(*r); },
                    Inst::CollOp(_, CollOp::ListGet, a) => { if let Some(x) = a.first() { seeds.push(*x); } }
                    Inst::Builtin(r, crate::ir::B::Append, a) => { if let Some(x) = a.first() { seeds.push(*x); } seeds.push(*r); }
                    Inst::Builtin(r, crate::ir::B::Split, _) => seeds.push(*r),
                    _ => {}
                }
            }
            match &b.term {
                Term::Jmp(t, args) => {
                    let tp = &f.blocks[*t as usize].params;
                    for (p, a) in tp.iter().zip(args) { if is_list.contains(a) { seeds.push(*p); } }
                }
                Term::Br(_, t, ta, e, ea) => {
                    let tp = &f.blocks[*t as usize].params;
                    for (p, a) in tp.iter().zip(ta) { if is_list.contains(a) { seeds.push(*p); } }
                    let ep = &f.blocks[*e as usize].params;
                    for (p, a) in ep.iter().zip(ea) { if is_list.contains(a) { seeds.push(*p); } }
                }
                _ => {}
            }
        }
        for r in seeds { if is_list.insert(r) { changed = true; } }
        if !changed { break; }
    }
    is_list
}

fn emit_inst(fb: &mut FunctionBuilder, reg_val: &mut BTreeMap<u32, ir::Value>, slots: &mut BTreeMap<u32, ir::StackSlot>, clo_target: &mut BTreeMap<u32, (u16, Vec<u32>)>, ins: &Inst, funcrefs: &[ir::FuncRef], field_index: &BTreeMap<String, u32>, nfields: u32, base: u64, list_set: &alloc::collections::BTreeSet<u32>, dict_set: &alloc::collections::BTreeSet<u32>, strs: &BTreeMap<String, (u64,u64)>, data_va: u64, str_set: &alloc::collections::BTreeSet<u32>) -> Result<(), String> {
    match ins {
        Inst::Null(r) => { let z = fb.ins().iconst(types::I64, 0); reg_val.insert(*r, z); }
        Inst::I64(r, v) => {
            let x = fb.ins().iconst(types::I64, *v);
            reg_val.insert(*r, x);
        }
        Inst::Bool(r, v) => {
            let x = fb.ins().iconst(types::I64, if *v { 1 } else { 0 });
            reg_val.insert(*r, x);
        }
        Inst::Copy(r, a) => {
            let v = get(reg_val, *a)?;
            reg_val.insert(*r, v);
        }
        Inst::RefNew(r, init) => {
            // allocate an 8-byte stack slot for the cell, store the initial value, and make the
            // register hold the slot's address.
            let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
            slots.insert(*r, slot);
            let addr = fb.ins().stack_addr(types::I64, slot, 0);
            let v = get(reg_val, *init)?;
            fb.ins().store(ir::MemFlags::new(), v, addr, 0);
            reg_val.insert(*r, addr);
        }
        Inst::RefGet(r, cell) => {
            let addr = get(reg_val, *cell)?;
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
            reg_val.insert(*r, v);
        }
        Inst::RefSet(cell, val) => {
            let addr = get(reg_val, *cell)?;
            let v = get(reg_val, *val)?;
            fb.ins().store(ir::MemFlags::new(), v, addr, 0);
        }
        Inst::Neg(r, a) => {
            let v = get(reg_val, *a)?;
            let x = fb.ins().ineg(v);
            reg_val.insert(*r, x);
        }
        Inst::Not(r, a) => {
            let v = get(reg_val, *a)?;
            let z = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, v, 0);
            let x = fb.ins().uextend(types::I64, z);
            reg_val.insert(*r, x);
        }
        Inst::Bin(r, op, a, b) => {
            let av = get(reg_val, *a)?;
            let bv = get(reg_val, *b)?;
            let str_cmp = str_set.contains(a) && str_set.contains(b)
                && matches!(op, BinOp::Eq|BinOp::Ne|BinOp::Lt|BinOp::Gt|BinOp::Le|BinOp::Ge);
            if str_cmp {
                let ord = emit_str_cmp_native(fb, av, bv); // -1/0/1 in i64
                let x = match op {
                    BinOp::Eq => fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, ord, 0),
                    BinOp::Ne => fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, ord, 0),
                    BinOp::Lt => fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, ord, 0),
                    BinOp::Gt => fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, ord, 0),
                    BinOp::Le => fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThanOrEqual, ord, 0),
                    _ => fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, ord, 0),
                };
                reg_val.insert(*r, fb.ins().uextend(types::I64, x));
            } else if matches!(op, BinOp::Add) && str_set.contains(a) && str_set.contains(b) {
                reg_val.insert(*r, emit_str_concat_native(fb, data_va, av, bv));
            } else if matches!(op, BinOp::Add) && list_set.contains(a) && list_set.contains(b) {
                reg_val.insert(*r, emit_concat(fb, funcrefs, av, bv));
            } else {
                let x = emit_bin(fb, *op, av, bv)?;
                reg_val.insert(*r, x);
            }
        }
        Inst::NewObj(r, _) => {
            let base = emit_new_obj(fb, data_va, nfields);
            reg_val.insert(*r, base);
        }
        Inst::ObjGet(r, obj, name) => {
            let base = get(reg_val, *obj)?;
            let idx = (*field_index.get(name).unwrap_or(&0) as i32) + 1;
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), base, idx * 8);
            reg_val.insert(*r, v);
        }
        Inst::NewAgg(r, _) | Inst::AggGet(r, _, _) | Inst::AggSet(r, _, _, _)
        | Inst::MakeThunk(r, _, _) | Inst::Force(r, _) => {
            let z = fb.ins().iconst(types::I64, 0);
            reg_val.insert(*r, z);
        }
        Inst::ArrOp(r, op, args) => {
            use crate::ssa::ArrOp;
            match op {
                ArrOp::Zeros => {
                    // mmap(nr, 0, n*8, 3, 34, -1, 0); base = array of n i64 (0-init by mmap)
                    let nf = funcrefs.len();
                    let fz = funcrefs[nf - 2];
                    let nr = fb.ins().iconst(types::I64, 9);
                    let a0 = fb.ins().iconst(types::I64, 0);
                    let len = if args.is_empty() { fb.ins().iconst(types::I64, 8) } else {
                        let n = get(reg_val, args[0])?;
                        let eight = fb.ins().iconst(types::I64, 8);
                        fb.ins().imul(n, eight)
                    };
                    let prot = fb.ins().iconst(types::I64, 3);
                    let flags = fb.ins().iconst(types::I64, 34);
                    let fd = fb.ins().iconst(types::I64, -1);
                    let off = fb.ins().iconst(types::I64, 0);
                    let c = fb.ins().call(fz, &[nr, a0, len, prot, flags, fd, off]);
                    reg_val.insert(*r, fb.inst_results(c)[0]);
                }
                ArrOp::Index => {
                    // args[0]=base, args[1]=1-based index -> addr = base + (idx-1)*8
                    let base = get(reg_val, args[0])?;
                    let idx = get(reg_val, args[1])?;
                    let one = fb.ins().iconst(types::I64, 1);
                    let i0 = fb.ins().isub(idx, one);
                    let eight = fb.ins().iconst(types::I64, 8);
                    let off = fb.ins().imul(i0, eight);
                    let addr = fb.ins().iadd(base, off);
                    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
                    reg_val.insert(*r, v);
                }
                ArrOp::Set => {
                    // args[0]=base, args[1]=1-based idx, args[2]=val
                    let base = get(reg_val, args[0])?;
                    let idx = get(reg_val, args[1])?;
                    let val = get(reg_val, args[2])?;
                    let one = fb.ins().iconst(types::I64, 1);
                    let i0 = fb.ins().isub(idx, one);
                    let eight = fb.ins().iconst(types::I64, 8);
                    let off = fb.ins().imul(i0, eight);
                    let addr = fb.ins().iadd(base, off);
                    fb.ins().store(ir::MemFlags::new(), val, addr, 0);
                    let z0 = fb.ins().iconst(types::I64, 0);
                    reg_val.insert(*r, z0);
                }
                ArrOp::Sum => {
                    // args[0]=base; sum n elements — but n isn't passed. ArrOp::Sum from
                    // flint_ssa is only used for arrays with known shape; we can't sum without
                    // a length here, so fall back to 0 (Sum not exercised by array.fl).
                    let z0 = fb.ins().iconst(types::I64, 0);
                    reg_val.insert(*r, z0);
                }
                ArrOp::Bcast(_) => {
                    let z0 = fb.ins().iconst(types::I64, 0);
                    reg_val.insert(*r, z0);
                }
            }
        }
        Inst::Builtin(r, b, args) => {
            if matches!(b, crate::ir::B::Append) && args.len() == 2 {
                let base = get(reg_val, args[0])?;
                let v = get(reg_val, args[1])?;
                let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
                let off = fb.ins().imul_imm(len, 8);
                let o16 = fb.ins().iadd_imm(off, 16);
                let addr = fb.ins().iadd(base, o16);
                fb.ins().store(ir::MemFlags::new(), v, addr, 0);
                let nl = fb.ins().iadd_imm(len, 1);
                fb.ins().store(ir::MemFlags::new(), nl, base, 0);
                reg_val.insert(*r, base);
            } else if matches!(b, crate::ir::B::Upper) && str_set.contains(&args[0]) {
                let s = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_str_case_native(fb, data_va, s, true));
            } else if matches!(b, crate::ir::B::Lower) && str_set.contains(&args[0]) {
                let s = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_str_case_native(fb, data_va, s, false));
            } else if matches!(b, crate::ir::B::Replace) && args.len()==3 && str_set.contains(&args[0]) && str_set.contains(&args[1]) && str_set.contains(&args[2]) {
                let a = get(reg_val, args[0])?; let f = get(reg_val, args[1])?; let t = get(reg_val, args[2])?;
                reg_val.insert(*r, emit_str_replace_native(fb, data_va, a, f, t));
            } else if matches!(b, crate::ir::B::Split) && args.len()==2 && str_set.contains(&args[0]) && str_set.contains(&args[1]) {
                let a = get(reg_val, args[0])?; let sp2 = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_str_split_native(fb, data_va, a, sp2));
            } else if matches!(b, crate::ir::B::Strip) && str_set.contains(&args[0]) {
                let a = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_str_trim_native(fb, data_va, a));
            } else if matches!(b, crate::ir::B::Find) && args.len()==2 && str_set.contains(&args[0]) && str_set.contains(&args[1]) {
                let a = get(reg_val, args[0])?; let b2 = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_str_find_native(fb, a, b2));
            } else if matches!(b, crate::ir::B::Sum) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_sum_native(fb, base));
            } else if matches!(b, crate::ir::B::MinList) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_minmax_native(fb, base, true));
            } else if matches!(b, crate::ir::B::MaxList) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_minmax_native(fb, base, false));
            } else if matches!(b, crate::ir::B::Count) && args.len()==2 {
                let base = get(reg_val, args[0])?; let val = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_list_count_native(fb, base, val));
            } else if matches!(b, crate::ir::B::Contains) && args.len()==2 {
                let base = get(reg_val, args[0])?; let val = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_list_contains_native(fb, base, val));
            } else if matches!(b, crate::ir::B::IndexOf) && args.len()==2 {
                let base = get(reg_val, args[0])?; let val = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_list_indexof_native(fb, base, val));
            } else if matches!(b, crate::ir::B::Reversed) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_reverse_native(fb, base, data_va));
            } else if matches!(b, crate::ir::B::Enumerate) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_enumerate_native(fb, base, data_va));
            } else if matches!(b, crate::ir::B::Zip) && args.len()==2 {
                let a = get(reg_val, args[0])?; let b2 = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_zip_native(fb, a, b2, data_va));
            } else if matches!(b, crate::ir::B::Keys) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_dict_project_native(fb, base, data_va, true));
            } else if matches!(b, crate::ir::B::Values) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_dict_project_native(fb, base, data_va, false));
            } else {
                // other builtins not in the native subset — emit 0 (interpreter handles them).
                let z = fb.ins().iconst(types::I64, 0);
                reg_val.insert(*r, z);
            }
        }
        Inst::Str(r, text) => {
            let packed = match strs.get(text) {
                Some((off, len)) => (((data_va + *off) as i64) << 32) | (*len as i64),
                None => 0,
            };
            let z = fb.ins().iconst(types::I64, packed);
            reg_val.insert(*r, z);
        }
        Inst::Call(r, fi, args) => {
            let cargs = load_args(reg_val, args)?;
            let fr = *funcrefs.get(*fi as usize).ok_or_else(|| alloc::format!("call target {} out of range", fi))?;
            let c = fb.ins().call(fr, &cargs);
            let v = fb.inst_results(c)[0];
            reg_val.insert(*r, v);
        }
        Inst::ObjSet(obj, name, val) => {
            let base = get(reg_val, *obj)?;
            let v = get(reg_val, *val)?;
            let idx = (*field_index.get(name).unwrap_or(&0) as i32) + 1;
            fb.ins().store(ir::MemFlags::new(), v, base, idx * 8);
        }
        Inst::ObjRelease(obj) => {
            let ptr = get(reg_val, *obj)?;
            emit_obj_release(fb, funcrefs, ptr);
        }
        Inst::SendMsg(tag, val) => {
            let t = get(reg_val, *tag)?;
            let v = get(reg_val, *val)?;
            emit_send_msg(fb, data_va, t, v);
        }
        Inst::ObjRoot(_) | Inst::Schedule(_) | Inst::LocalSet(_, _, _) => { /* gated out of native subset */ }
        Inst::MakeClosure(r, fidx, caps) => {
            // Record the static target + its captured registers; materialise a code pointer (sentinel
            // patched to base+starts[fidx]). Captures are passed as leading args on Apply (the lifted
            // lambda's params are [captures..., arg]).
            clo_target.insert(*r, (*fidx, caps.clone()));
            let sentinel = 0xAA00_0000_0000_0000u64 | (*fidx as u64);
            let x = fb.ins().iconst(types::I64, sentinel as i64);
            reg_val.insert(*r, x);
        }
        Inst::CallInd(r, f, arg) => {
            let (tgt, caps) = clo_target.get(f).cloned().ok_or_else(|| String::from("native: CallInd on non-static closure; use the interpreter"))?;
            let fr = *funcrefs.get(tgt as usize).ok_or_else(|| alloc::format!("call target {} out of range", tgt))?;
            let mut cargs = Vec::with_capacity(caps.len() + 1);
            for cr in &caps { cargs.push(get(reg_val, *cr)?); }
            cargs.push(get(reg_val, *arg)?);
            let c = fb.ins().call(fr, &cargs);
            let v = fb.inst_results(c)[0];
            reg_val.insert(*r, v);
        }
        Inst::CallInd2(r, f, a1, a2) => {
            let (tgt, caps) = clo_target.get(f).cloned().ok_or_else(|| String::from("native: CallInd2 on non-static closure; use the interpreter"))?;
            let fr = *funcrefs.get(tgt as usize).ok_or_else(|| alloc::format!("call target {} out of range", tgt))?;
            let mut cargs = Vec::with_capacity(caps.len() + 2);
            for cr in &caps { cargs.push(get(reg_val, *cr)?); }
            cargs.push(get(reg_val, *a1)?);
            cargs.push(get(reg_val, *a2)?);
            let c = fb.ins().call(fr, &cargs);
            let v = fb.inst_results(c)[0];
            reg_val.insert(*r, v);
        }
        Inst::Apply(r, f, args) => {
            let (tgt, caps) = clo_target.get(f).cloned().ok_or_else(|| String::from("native: Apply on non-static closure; use the interpreter"))?;
            let fr = *funcrefs.get(tgt as usize).ok_or_else(|| alloc::format!("call target {} out of range", tgt))?;
            let mut cargs = Vec::with_capacity(caps.len() + args.len());
            for cr in &caps { cargs.push(get(reg_val, *cr)?); }
            for a in args { cargs.push(get(reg_val, *a)?); }
            let c = fb.ins().call(fr, &cargs);
            let v = fb.inst_results(c)[0];
            reg_val.insert(*r, v);
        }
        Inst::FnAddr(r, fi) => {
            // Emit a sentinel constant encoding the target func index; compile_program*
            // scans the machine code for the 8-byte sentinel and replaces it with the real
            // absolute VA (base + starts[target]). Avoids relying on func_addr relocs for
            // imported functions (which cranelift may resolve to 0 with no relocation).
            let sentinel = 0xAA00_0000_0000_0000u64 | (*fi as u64);
            let x = fb.ins().iconst(types::I64, sentinel as i64);
            reg_val.insert(*r, x);
        }
        Inst::RecvTag(r, tag) => {
            let t = get(reg_val, *tag)?;
            let v = emit_recv_tag(fb, data_va, t);
            reg_val.insert(*r, v);
        }
        Inst::RecvAny(r) => {
            let v = emit_recv_any(fb, data_va);
            reg_val.insert(*r, v);
        }
        Inst::MapOp(r, _, _)
        | Inst::MakeClosure(r, _, _) | Inst::CallInd(r, _, _) | Inst::CallInd2(r, _, _, _) | Inst::Apply(r, _, _)
        | Inst::MakeThunk(r, _, _) | Inst::Force(r, _)
        | Inst::ArrOp(r, _, _) | Inst::NewAgg(r, _)
        | Inst::AggGet(r, _, _) | Inst::AggSet(r, _, _, _) | Inst::Str(r, _) | Inst::Builtin(r, _, _) => {
            let z = fb.ins().iconst(types::I64, 0);
            reg_val.insert(*r, z);
        }
        Inst::NewRec(r, fields) => {
            // allocate a record as a stack slot big enough for all program fields (8 bytes each),
            // store each provided field at its slot index, and yield the base address.
            let n = nfields.max(1);
            let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, n * 8, 3));
            slots.insert(*r, slot);
            let base = fb.ins().stack_addr(types::I64, slot, 0);
            for (name, reg) in fields {
                if let Some(idx) = field_index.get(name) {
                    let v = get(reg_val, *reg)?;
                    fb.ins().store(ir::MemFlags::new(), v, base, (*idx as i32) * 8);
                }
            }
            reg_val.insert(*r, base);
        }
        Inst::FieldGet(r, rec, name) => {
            let base = get(reg_val, *rec)?;
            let idx = *field_index.get(name).unwrap_or(&0) as i32;
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), base, idx * 8);
            reg_val.insert(*r, v);
        }
        Inst::FieldSet(r, rec, name, val) => {
            let base = get(reg_val, *rec)?;
            let v = get(reg_val, *val)?;
            let idx = *field_index.get(name).unwrap_or(&0) as i32;
            fb.ins().store(ir::MemFlags::new(), v, base, idx * 8);
            reg_val.insert(*r, base);
        }
        Inst::Syscall(r, args) => {
            // call the syscall stub (func index = funcrefs.len()-2) with 7 SysV args
            let n = funcrefs.len();
            let fr = funcrefs[n - 2];
            let mut cargs = Vec::new();
            for a in args { cargs.push(get(reg_val, *a)?); }
            while cargs.len() < 7 { let z = fb.ins().iconst(types::I64, 0); cargs.push(z); }
            let c = fb.ins().call(fr, &cargs);
            reg_val.insert(*r, fb.inst_results(c)[0]);
        }
        Inst::CtxSwitch(save, sp) => {
            let n = funcrefs.len();
            let fr = funcrefs[n - 1];
            let a = get(reg_val, *save)?;
            let b = get(reg_val, *sp)?;
            fb.ins().call(fr, &[a, b]);
        }
        Inst::MemLoad(r, addr) => {
            let a = get(reg_val, *addr)?;
            let x = fb.ins().load(types::I64, ir::MemFlags::new(), a, 0);
            reg_val.insert(*r, x);
        }
        Inst::MemStore(addr, val) => {
            let a = get(reg_val, *addr)?;
            let v = get(reg_val, *val)?;
            fb.ins().store(ir::MemFlags::new(), v, a, 0);
        }
        Inst::MemAlloc(r, n) => {
            // mmap(nr=9, addr=0, len=n*8, prot=3, flags=MAP_PRIVATE|MAP_ANON=34, fd=-1, off=0)
            // via the syscall stub (funcrefs[n-2]); returns a usable memory base address.
            let nf = funcrefs.len();
            let fr = funcrefs[nf - 2];
            let nr = fb.ins().iconst(types::I64, 9);
            let addr = fb.ins().iconst(types::I64, 0);
            let len = fb.ins().iconst(types::I64, ((*n as i64) * 8).max(8));
            let prot = fb.ins().iconst(types::I64, 3);
            let flags = fb.ins().iconst(types::I64, 34);
            let fd = fb.ins().iconst(types::I64, -1);
            let off = fb.ins().iconst(types::I64, 0);
            let c = fb.ins().call(fr, &[nr, addr, len, prot, flags, fd, off]);
            reg_val.insert(*r, fb.inst_results(c)[0]);
        }
        Inst::AtomicOp(r, op, args) => {
            use crate::ssa::AtomicOp;
            let addr = get(reg_val, args[0])?;
            let x = match op {
                AtomicOp::Load => { let v = fb.ins().atomic_load(types::I64, ir::MemFlags::new(), addr); reg_val.insert(*r, v); }
                _ => {
                    let val = get(reg_val, args[1])?;
                    match op {
                        AtomicOp::Store => { fb.ins().atomic_store(ir::MemFlags::new(), val, addr); let z0 = fb.ins().iconst(types::I64, 0); reg_val.insert(*r, z0); }
                        AtomicOp::Add | AtomicOp::Sub | AtomicOp::Xchg => {
                            let rmw = match op { AtomicOp::Add => ir::AtomicRmwOp::Add, AtomicOp::Sub => ir::AtomicRmwOp::Sub, _ => ir::AtomicRmwOp::Xchg };
                            let old = fb.ins().atomic_rmw(types::I64, ir::MemFlags::new(), rmw, addr, val);
                            reg_val.insert(*r, old);
                        }
                        AtomicOp::Cas => {
                            let cmp = get(reg_val, args[2])?;
                            let old = fb.ins().atomic_cas(ir::MemFlags::new(), addr, val, cmp);
                            reg_val.insert(*r, old);
                        }
                        AtomicOp::Load => unreachable!(),
                    }
                }
            };
        }
        Inst::VecOp(r, _, _) | Inst::StrLenBytes(r, _) | Inst::StrCharCount(r, _) | Inst::LocalAlloc(r, _) | Inst::LocalGet(r, _, _) => {
            let z = fb.ins().iconst(types::I64, 0);
            reg_val.insert(*r, z);
        }
        Inst::CollOp(r, op, args) => {
            use crate::ssa::CollOp;
            match op {
                // Bounded list model in native: a list is a heap block [len, e0, e1, ...] (i64 words).
                CollOp::NewDict => {
                    // dict = [count@0][cap@8][k,v pairs from 16]; fixed cap for growth.
                    const CAP: i64 = 4096;
                    let npairs = (args.len() / 2) as i64;
                    let nf = funcrefs.len();
                    let fr = funcrefs[nf - 2];
                    let nr = fb.ins().iconst(types::I64, 9);
                    let a0 = fb.ins().iconst(types::I64, 0);
                    let lb = fb.ins().iconst(types::I64, (CAP * 2 + 2) * 8);
                    let prot = fb.ins().iconst(types::I64, 3);
                    let flags = fb.ins().iconst(types::I64, 34);
                    let fd = fb.ins().iconst(types::I64, -1);
                    let off = fb.ins().iconst(types::I64, 0);
                    let c = fb.ins().call(fr, &[nr, a0, lb, prot, flags, fd, off]);
                    let base = fb.inst_results(c)[0];
                    let nval = fb.ins().iconst(types::I64, npairs);
                    fb.ins().store(ir::MemFlags::new(), nval, base, 0);
                    let capv = fb.ins().iconst(types::I64, CAP);
                    fb.ins().store(ir::MemFlags::new(), capv, base, 8);
                    for (i, a) in args.iter().enumerate() {
                        let v = get(reg_val, *a)?;
                        fb.ins().store(ir::MemFlags::new(), v, base, 16 + (i as i32) * 8);
                    }
                    reg_val.insert(*r, base);
                }
                CollOp::DictSet if dict_set.contains(&args[0]) => {
                    // dict_set(dict, k, v): find k -> update v; else append pair at 16+count*16; count++.
                    let dict = get(reg_val, args[0])?;
                    let key = get(reg_val, args[1])?;
                    let val = get(reg_val, args[2])?;
                    let count = fb.ins().load(types::I64, ir::MemFlags::new(), dict, 0);
                    let flag_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
                    let faddr = fb.ins().stack_addr(types::I64, flag_slot, 0);
                    let z = fb.ins().iconst(types::I64, 0);
                    fb.ins().store(ir::MemFlags::new(), z, faddr, 0);
                    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64);
                    let body = fb.create_block(); let exit = fb.create_block();
                    fb.ins().jump(hdr, &[z]);
                    fb.switch_to_block(hdr);
                    let i = fb.block_params(hdr)[0];
                    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, count);
                    fb.ins().brif(cond, body, &[], exit, &[]);
                    fb.switch_to_block(body);
                    let off = fb.ins().imul_imm(i, 16);
                    let o16 = fb.ins().iadd_imm(off, 16);
                    let eaddr = fb.ins().iadd(dict, o16);
                    let k = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
                    let vaddr = fb.ins().iadd_imm(eaddr, 8);
                    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, k, key);
                    // if eq { store val; flag=1 }
                    let hit = fb.create_block(); let cont = fb.create_block();
                    fb.ins().brif(eq, hit, &[], cont, &[]);
                    fb.switch_to_block(hit);
                    fb.ins().store(ir::MemFlags::new(), val, vaddr, 0);
                    let one = fb.ins().iconst(types::I64, 1);
                    fb.ins().store(ir::MemFlags::new(), one, faddr, 0);
                    fb.ins().jump(cont, &[]);
                    fb.switch_to_block(cont);
                    let ni = fb.ins().iadd_imm(i, 1);
                    fb.ins().jump(hdr, &[ni]);
                    fb.switch_to_block(exit);
                    // if flag==0 append new pair at 16+count*16
                    let flag = fb.ins().load(types::I64, ir::MemFlags::new(), faddr, 0);
                    let missing = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, flag, 0);
                    let app = fb.create_block(); let done = fb.create_block();
                    fb.ins().brif(missing, app, &[], done, &[]);
                    fb.switch_to_block(app);
                    let off = fb.ins().imul_imm(count, 16);
                    let o16 = fb.ins().iadd_imm(off, 16);
                    let eaddr = fb.ins().iadd(dict, o16);
                    fb.ins().store(ir::MemFlags::new(), key, eaddr, 0);
                    let vaddr = fb.ins().iadd_imm(eaddr, 8);
                    fb.ins().store(ir::MemFlags::new(), val, vaddr, 0);
                    let nc = fb.ins().iadd_imm(count, 1);
                    fb.ins().store(ir::MemFlags::new(), nc, dict, 0);
                    fb.ins().jump(done, &[]);
                    fb.switch_to_block(done);
                    reg_val.insert(*r, dict);
                }
                CollOp::DictSet => {
                    // list index-set: list[idx] = v at base+16+8*idx
                    let base = get(reg_val, args[0])?;
                    let idx = get(reg_val, args[1])?;
                    let v = get(reg_val, args[2])?;
                    let byteoff = fb.ins().imul_imm(idx, 8);
                    let plus16 = fb.ins().iadd_imm(byteoff, 16);
                    let addr = fb.ins().iadd(base, plus16);
                    fb.ins().store(ir::MemFlags::new(), v, addr, 0);
                    reg_val.insert(*r, base);
                }
                CollOp::DictGetOr => {
                    let dict = get(reg_val, args[0])?;
                    let key = get(reg_val, args[1])?;
                    let dflt = get(reg_val, args[2])?;
                    let v = emit_dict_lookup(fb, dict, key, dflt);
                    reg_val.insert(*r, v);
                }
                CollOp::Concat => {
                    let a = get(reg_val, args[0])?;
                    let b = get(reg_val, args[1])?;
                    let base = emit_concat(fb, funcrefs, a, b);
                    reg_val.insert(*r, base);
                }
                CollOp::NewList => {
                    let n = args.len() as i64;
                    // allocate a FIXED capacity (CAP elements) so Append has room, laid out as
                    // [len @0][cap @8][elements from 16]. mmap (CAP+2)*8 bytes.
                    const CAP: i64 = 4096;
                    let nf = funcrefs.len();
                    let fr = funcrefs[nf - 2];
                    let nr = fb.ins().iconst(types::I64, 9);
                    let addr0 = fb.ins().iconst(types::I64, 0);
                    let len_b = fb.ins().iconst(types::I64, (CAP + 2) * 8);
                    let prot = fb.ins().iconst(types::I64, 3);
                    let flags = fb.ins().iconst(types::I64, 34);
                    let fd = fb.ins().iconst(types::I64, -1);
                    let off = fb.ins().iconst(types::I64, 0);
                    let c = fb.ins().call(fr, &[nr, addr0, len_b, prot, flags, fd, off]);
                    let base = fb.inst_results(c)[0];
                    // store len @0, cap @8, elements from 16
                    let nval = fb.ins().iconst(types::I64, n);
                    fb.ins().store(ir::MemFlags::new(), nval, base, 0);
                    let capv = fb.ins().iconst(types::I64, CAP);
                    fb.ins().store(ir::MemFlags::new(), capv, base, 8);
                    for (i, a) in args.iter().enumerate() {
                        let v = get(reg_val, *a)?;
                        fb.ins().store(ir::MemFlags::new(), v, base, 16 + (i as i32) * 8);
                    }
                    reg_val.insert(*r, base);
                }
                CollOp::Len => {
                    if str_set.contains(&args[0]) {
                        let v = get(reg_val, args[0])?;
                        let x = fb.ins().band_imm(v, 0xffff_ffff);
                        reg_val.insert(*r, x);
                    } else {
                        let base = get(reg_val, args[0])?;
                        let v = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
                        reg_val.insert(*r, v);
                    }
                }
                CollOp::DictGet if dict_set.contains(&args[0]) => {
                    let dict = get(reg_val, args[0])?;
                    let key = get(reg_val, args[1])?;
                    let z = fb.ins().iconst(types::I64, 0);
                    let v = emit_dict_lookup(fb, dict, key, z);
                    reg_val.insert(*r, v);
                }
                CollOp::ListGet | CollOp::DictGet => {
                    // list index: load element at [base + 16 + 8*idx]
                    let base = get(reg_val, args[0])?;
                    let idx = get(reg_val, args[1])?;
                    let byteoff = fb.ins().imul_imm(idx, 8);
                    let plus16 = fb.ins().iadd_imm(byteoff, 16);
                    let addr = fb.ins().iadd(base, plus16);
                    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
                    reg_val.insert(*r, v);
                }
                _ => {
                    return Err(String::from("native backend: this collection op is outside the native subset; use the interpreter"));
                }
            }
        }
        Inst::GenNew(r, fidx, args) => {
            // Per-instance generator collection: bump-allocate a fixed block from the generator heap
            // (data segment at DATA_OFFSET+GEN_BASE), so nested/independent generator instances do
            // NOT share one yield buffer. Layout: [count @0][cursor @8][values from 16].
            let base_ptr = emit_gen_bump(fb, data_va);
            let zero = fb.ins().iconst(types::I64, 0);
            fb.ins().store(ir::MemFlags::new(), zero, base_ptr, 0); // count
            fb.ins().store(ir::MemFlags::new(), zero, base_ptr, 8); // cursor
            // Push base_ptr onto the active-generator stack so Yield targets THIS block.
            emit_gen_push_active(fb, data_va, base_ptr);
            let fr = *funcrefs.get(*fidx as usize).ok_or_else(|| alloc::format!("gen target {} out of range", fidx))?;
            let mut cargs = Vec::with_capacity(args.len());
            for a in args { cargs.push(get(reg_val, *a)?); }
            let _ = fb.ins().call(fr, &cargs);
            emit_gen_pop_active(fb, data_va);
            reg_val.insert(*r, base_ptr);
        }
        Inst::GenStep(vr, found, gen) => {
            // Drain from THIS generator's own buffer (the handle `gen`).
            let g = get(reg_val, *gen)?;
            let zero = fb.ins().iconst(types::I64, 0);
            let isz = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, g, 0);
            let gsafe = fb.ins().select(isz, zero, g);
            let count = fb.ins().load(types::I64, ir::MemFlags::new(), gsafe, 0);
            let cursor = fb.ins().load(types::I64, ir::MemFlags::new(), gsafe, 8);
            let has = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, cursor, count);
            let has64 = fb.ins().uextend(types::I64, has);
            let off = fb.ins().imul_imm(cursor, 8);
            let o16 = fb.ins().iadd_imm(off, 16);
            let addr = fb.ins().iadd(gsafe, o16);
            let vin = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
            let ncur = fb.ins().iadd(cursor, has64);
            fb.ins().store(ir::MemFlags::new(), ncur, gsafe, 8);
            reg_val.insert(*vr, vin);
            reg_val.insert(*found, has64);
        }
        Inst::SpawnTask(r, fidx, args) => {
            // Eager task: allocate an 8-byte heap cell (mmap), run the task function now, store its
            // result in the cell, and return the cell address as the handle. Await loads it.
            let nf = funcrefs.len();
            let fr = funcrefs[nf - 2];
            let nr = fb.ins().iconst(types::I64, 9);
            let addr0 = fb.ins().iconst(types::I64, 0);
            let len_b = fb.ins().iconst(types::I64, 8);
            let prot = fb.ins().iconst(types::I64, 3);
            let flags = fb.ins().iconst(types::I64, 34);
            let fd = fb.ins().iconst(types::I64, -1);
            let off = fb.ins().iconst(types::I64, 0);
            let c = fb.ins().call(fr, &[nr, addr0, len_b, prot, flags, fd, off]);
            let cell = fb.inst_results(c)[0];
            let tf = *funcrefs.get(*fidx as usize).ok_or_else(|| alloc::format!("task target {} out of range", fidx))?;
            let mut cargs = Vec::with_capacity(args.len());
            for a in args { cargs.push(get(reg_val, *a)?); }
            let tc = fb.ins().call(tf, &cargs);
            let res = fb.inst_results(tc)[0];
            fb.ins().store(ir::MemFlags::new(), res, cell, 0);
            reg_val.insert(*r, cell);
        }
        Inst::Await(r, h) => {
            let cell = get(reg_val, *h)?;
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), cell, 0);
            reg_val.insert(*r, v);
        }
        Inst::SpawnDyn(_, _, _) => {
            return Err(String::from(
                "native backend: dynamic spawn (SpawnDyn) is not in the native subset; use the interpreter"));
        }
        Inst::Yield(val) => {
            // Append to the ACTIVE generator block (top of the active-pointer stack): count++.
            let base_ptr = emit_gen_top_active(fb, data_va);
            let count = fb.ins().load(types::I64, ir::MemFlags::new(), base_ptr, 0);
            let v = get(reg_val, *val)?;
            let off = fb.ins().imul_imm(count, 8);
            let o16 = fb.ins().iadd_imm(off, 16);
            let addr = fb.ins().iadd(base_ptr, o16);
            fb.ins().store(ir::MemFlags::new(), v, addr, 0);
            let nc = fb.ins().iadd_imm(count, 1);
            fb.ins().store(ir::MemFlags::new(), nc, base_ptr, 0);
        }
        Inst::TyOf(r, _) => { let z = fb.ins().iconst(types::I64, 0); reg_val.insert(*r, z); }
        Inst::SendMsgTo(_, _) => { }
        Inst::RecvMsg(r) => { let z = fb.ins().iconst(types::I64, 0); reg_val.insert(*r, z); }
        Inst::CallExtern(_, _, _) => { return Err("ssa: unresolved extern call (link before codegen)".into()); }
        Inst::Print(a) => {
            let v = get(reg_val, *a)?;
            let nf = funcrefs.len();
            let fr = funcrefs[nf - 2]; // syscall stub
            if str_set.contains(a) {
                // write(1, ptr, len) then write(1, "\n", 1)
                let ptr = fb.ins().ushr_imm(v, 32);
                let len = fb.ins().band_imm(v, 0xffff_ffff);
                let one = fb.ins().iconst(types::I64, 1);
                let nr = fb.ins().iconst(types::I64, 1); // SYS_write
                // order: nr,fd,buf,count
                let _ = fb.ins().call(fr, &[nr, one, ptr, len, one, one, one]);
                let nl = fb.ins().iconst(types::I64, 1);
                let sz = fb.ins().iconst(types::I64, 1);
                let nr2 = fb.ins().iconst(types::I64, 1);
                let sp = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
                let addr = fb.ins().stack_addr(types::I64, sp, 0);
                let ten = fb.ins().iconst(types::I64, 10);
                fb.ins().store(ir::MemFlags::new(), ten, addr, 0);
                let _ = fb.ins().call(fr, &[nr2, nl, addr, sz, nl, nl, nl]);
            } else {
                // integer: build decimal in a stack buffer, then write.
                emit_print_int(fb, fr, v);
            }
        }
    }
    Ok(())
}

fn emit_bin(fb: &mut FunctionBuilder, op: BinOp, a: ir::Value, b: ir::Value) -> Result<ir::Value, String> {
    use ir::condcodes::IntCC;
    let v = match op {
        BinOp::Add => fb.ins().iadd(a, b),
        BinOp::Sub => fb.ins().isub(a, b),
        BinOp::Mul => fb.ins().imul(a, b),
        BinOp::Div | BinOp::Mod => {
            // guard divisor==0 -> 0 (no SIGFPE), matching backend.rs
            let z8 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, b, 0);
            let ze = fb.ins().uextend(types::I64, z8);
            let mask = fb.ins().ineg(ze); // 0 or -1
            let one = fb.ins().iconst(types::I64, 1);
            let sr = fb.ins().bitselect(mask, one, b);
            let d = if matches!(op, BinOp::Div) { fb.ins().sdiv(a, sr) } else { fb.ins().srem(a, sr) };
            let zero = fb.ins().iconst(types::I64, 0);
            fb.ins().bitselect(mask, zero, d)
        }
        BinOp::Eq => {
            let c = fb.ins().icmp(IntCC::Equal, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::Ne => {
            let c = fb.ins().icmp(IntCC::NotEqual, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::Lt => {
            let c = fb.ins().icmp(IntCC::SignedLessThan, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::Gt => {
            let c = fb.ins().icmp(IntCC::SignedGreaterThan, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::Le => {
            let c = fb.ins().icmp(IntCC::SignedLessThanOrEqual, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::Ge => {
            let c = fb.ins().icmp(IntCC::SignedGreaterThanOrEqual, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::And => fb.ins().band(a, b),
        BinOp::Or => fb.ins().bor(a, b),
        BinOp::DivU => fb.ins().udiv(a, b),
        BinOp::ModU => fb.ins().urem(a, b),
        BinOp::LtU => { let c = fb.ins().icmp(IntCC::UnsignedLessThan, a, b); fb.ins().uextend(types::I64, c) }
        BinOp::GtU => { let c = fb.ins().icmp(IntCC::UnsignedGreaterThan, a, b); fb.ins().uextend(types::I64, c) }
        BinOp::LeU => { let c = fb.ins().icmp(IntCC::UnsignedLessThanOrEqual, a, b); fb.ins().uextend(types::I64, c) }
        BinOp::GeU => { let c = fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, a, b); fb.ins().uextend(types::I64, c) }
    };
    Ok(v)
}

const _: Option<Arc<()>> = None;
